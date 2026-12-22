//! Drives `mux serve`, and reads what it shows with mux itself.
#![cfg(feature = "web")]

#[allow(dead_code, reason = "only the child guard is needed here")]
mod kills;

use kills::KillOnDrop;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn mux(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mux"));
    command.current_dir(root).args(args).stdin(Stdio::null());
    for name in ["MUX_SERVE_LOGIN", "MUX_WEBDAV_ENDPOINT", "MUX_WEBDAV_TOKEN"] {
        command.env_remove(name);
    }
    command
}

/// Serves at a free port, and gives the line that says where.
fn serve(root: &Path, args: &[&str], login: Option<&str>) -> (KillOnDrop, Value) {
    let mut command = mux(root, &["serve", "--address", "0", "--json"]);
    if let Some(login) = login {
        command.env("MUX_SERVE_LOGIN", login);
    }
    let child = command.args(args).stdout(Stdio::piped()).spawn();
    let mut child = KillOnDrop(child.unwrap());
    let mut line = String::new();
    let stdout = child.0.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(event["event"], "serving", "{event}");
    (child, event)
}

fn url(event: &Value) -> &str {
    event["url"].as_str().unwrap()
}

fn succeeded(out: &Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_folder_is_fetched_from_as_it_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("site/sub")).unwrap();
    fs::write(root.join("site/sub/a b.txt"), b"first").unwrap();
    fs::write(root.join("site/secret.key"), b"hidden").unwrap();
    let (_server, event) = serve(root, &["site", "--exclude", "*.key"], None);
    assert_eq!(event["place"], "site");
    assert_eq!(
        (&event["login"], &event["open"]),
        (&false.into(), &false.into())
    );
    let cat = |path: &str| {
        let address = format!("{}{path}", url(&event));
        mux(root, &["cat", &address]).output().unwrap()
    };
    assert_eq!(cat("sub/a%20b.txt").stdout, b"first");
    // What the filters leave out is not there for anyone.
    assert_eq!(cat("secret.key").status.code(), Some(3));
    // A file of the same size in its place is sent as it is now.
    fs::write(root.join("site/sub/new"), b"other").unwrap();
    fs::rename(root.join("site/sub/new"), root.join("site/sub/a b.txt")).unwrap();
    assert_eq!(cat("sub/a%20b.txt").stdout, b"other");
    fs::remove_file(root.join("site/sub/a b.txt")).unwrap();
    assert_eq!(cat("sub/a%20b.txt").status.code(), Some(3));
}

#[cfg(feature = "cloud")]
#[test]
fn a_tree_comes_back_through_webdav_as_it_was_served() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("site/empty")).unwrap();
    fs::create_dir_all(root.join("site/é & b/deep")).unwrap();
    fs::write(root.join("site/é & b/100% #1"), b"odd").unwrap();
    fs::write(root.join("site/é & b/deep/x"), b"deep").unwrap();
    let large: Vec<u8> = (0..3_000_000_u32).flat_map(u32::to_le_bytes).collect();
    fs::write(root.join("site/large.bin"), &large).unwrap();
    fs::write(root.join("site/none"), b"").unwrap();
    let (_server, event) = serve(root, &["site"], Some("ann:se cret"));
    assert_eq!(event["login"], true);
    let through = |args: &[&str], password: &str| {
        let mut command = mux(root, args);
        command.env("MUX_WEBDAV_ENDPOINT", url(&event));
        command.env("MUX_WEBDAV_USERNAME", "ann");
        command.env("MUX_WEBDAV_PASSWORD", password);
        command.output().unwrap()
    };
    let refused = through(&["ls", "webdav://"], "wrong");
    assert!(!refused.status.success());
    succeeded(&through(&["cp", "webdav://", "copy"], "se cret"));
    let same = mux(root, &["check", "site", "copy"]).output().unwrap();
    succeeded(&same);
    // The times came along too, so that a sync has nothing to do.
    let again = through(&["sync", "webdav://", "copy", "--json"], "se cret");
    succeeded(&again);
    let last = String::from_utf8(again.stdout).unwrap();
    let last: Value = serde_json::from_str(last.lines().last().unwrap()).unwrap();
    assert_eq!(
        (&last["event"], &last["fetched"]),
        (&"synced".into(), &0.into())
    );
}

#[test]
fn a_command_that_cannot_serve_says_so_and_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("file"), b"x").unwrap();
    let run = |args: &[&str], login: &str| {
        let mut command = mux(root, args);
        let out = command.env("MUX_SERVE_LOGIN", login).output().unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    let (code, said) = run(&["serve", "none"], "");
    assert_eq!(code, Some(3), "{said}");
    let (code, said) = run(&["serve", "file"], "no-colon");
    assert_eq!(code, Some(2), "{said}");
    assert!(
        said.contains("ann:secret") && !said.contains("no-colon"),
        "{said}"
    );
    let (_server, event) = serve(root, &["file"], None);
    let port = url(&event)
        .trim_end_matches('/')
        .rsplit(':')
        .next()
        .unwrap();
    let (code, said) = run(&["serve", "file", "--address", port], "");
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("Name another port"), "{said}");
}

#[cfg(unix)]
#[test]
fn ctrl_c_ends_it_and_is_no_failure() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("file"), b"x").unwrap();
    let (mut server, _) = serve(tmp.path(), &["file"], None);
    let id = server.0.id().to_string();
    let sent = Command::new("kill").args(["-INT", &id]).status().unwrap();
    assert!(sent.success());
    assert!(server.0.wait().unwrap().success());
}
