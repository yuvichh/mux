//! Drives `mux serve`, and reads what it shows with mux itself.
#![cfg(feature = "web")]

#[cfg(feature = "cloud")]
#[allow(dead_code, reason = "shared with the tests of the cloud crate")]
#[path = "../../cloud/src/tests/bucket.rs"]
mod bucket;
#[allow(dead_code, reason = "only the child guard is needed here")]
mod kills;

use kills::KillOnDrop;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::UNIX_EPOCH;

fn mux(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mux"));
    command.current_dir(root).args(args).stdin(Stdio::null());
    for name in ["MUX_SERVE_LOGIN", "MUX_WEBDAV_ENDPOINT", "MUX_WEBDAV_TOKEN"] {
        command.env_remove(name);
    }
    command.env("MUX_LOGINS", root.join("no-logins"));
    command.env("MUX_STAGING", root.join("staging"));
    command
}

/// Serves at a free port, and gives the line that says where.
fn serve(root: &Path, args: &[&str], login: Option<&str>) -> (KillOnDrop, Value) {
    let mut command = mux(root, &["serve", "--address", "0", "--json"]);
    if let Some(login) = login {
        command.env("MUX_SERVE_LOGIN", login);
    }
    command.args(args);
    started(&mut command)
}

fn started(command: &mut Command) -> (KillOnDrop, Value) {
    let child = command.stdout(Stdio::piped()).spawn();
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

#[test]
fn a_place_that_is_not_to_be_changed_so_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("site")).unwrap();
    fs::write(root.join("site/file"), b"x").unwrap();
    for (args, why) in [
        (&["site/file"][..], "Name the folder it is in"),
        (&["site", "--exclude", "*.key"], "Remove the filter flags"),
        (&["site", "--copy-links"], "cannot be used with"),
        (
            &["site", "--address", ":0"],
            "MUX_SERVE_LOGIN=name:password",
        ),
        (&["https://example.com/file"], "Nothing can be written to"),
    ] {
        let args = [&["serve", "--write", "--address", "0"][..], args].concat();
        let args = if args.contains(&":0") {
            [&args[..2], &args[4..]].concat()
        } else {
            args
        };
        let out = mux(root, &args).output().unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {said}");
        assert!(said.contains(why), "{args:?}: {said}");
    }
    // With a password others may reach it, and need it to change anything.
    let args = ["site", "--write", "--address", ":0"];
    let mut command = mux(root, &["serve", "--json"]);
    command.args(args).env("MUX_SERVE_LOGIN", "ann:secret");
    let (_server, event) = started(&mut command);
    assert_eq!(event["open"], true, "{event}");
    let port = url(&event).trim_end_matches('/').rsplit(':').next();
    let event = serde_json::json!({ "url": format!("http://127.0.0.1:{}/", port.unwrap()) });
    assert_eq!(ask(&event, "DELETE /file", "", b"").0, 401);
    let login = "Authorization: Basic YW5uOnNlY3JldA==\r\n";
    assert_eq!(ask(&event, "DELETE /file", login, b"").0, 204);
    assert!(!root.join("site/file").exists());
    // Without --write nothing is changed.
    fs::write(root.join("site/file"), b"x").unwrap();
    let (_server, event) = serve(root, &["site"], None);
    assert_eq!(event["write"], false);
    assert_eq!(ask(&event, "DELETE /file", "", b"").0, 405);
    assert!(root.join("site/file").exists());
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

/// Sends one request, and gives the status and what came with it.
fn ask(event: &Value, line: &str, headers: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let (head, body) = answer(event, line, headers, body);
    (head[9..12].parse().unwrap(), body)
}

/// Sends one request, and gives the head of the answer and the rest of it.
fn answer(event: &Value, line: &str, headers: &str, body: &[u8]) -> (String, Vec<u8>) {
    let host = url(event).trim_start_matches("http://");
    let host = host.trim_end_matches('/');
    let mut stream = TcpStream::connect(host).unwrap();
    let length = body.len();
    let head = format!(
        "{line} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: \
         {length}\r\n{headers}\r\n"
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut said = Vec::new();
    stream.read_to_end(&mut said).unwrap();
    let end = said.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let body = said.split_off(end + 4);
    (String::from_utf8(said).unwrap().to_lowercase(), body)
}

/// Changes a place through a server with all that a client can do, and
/// looks at the place itself then. `reach` lets mux reach it.
fn is_changed_through_a_server(root: &Path, place: &str, reach: &dyn Fn(&mut Command)) {
    let run = |args: &[&str]| {
        let mut command = mux(root, args);
        reach(&mut command);
        let out = command.output().unwrap();
        succeeded(&out);
        String::from_utf8(out.stdout).unwrap()
    };
    let large: Vec<u8> = (0..700_000_u32).flat_map(u32::to_le_bytes).collect();
    fs::create_dir_all(root.join("before")).unwrap();
    fs::write(root.join("before/old.txt"), b"old").unwrap();
    run(&["sync", "before", place]);

    let mut command = mux(
        root,
        &["serve", place, "--write", "--address", "0", "--json"],
    );
    reach(&mut command);
    let (_server, event) = started(&mut command);
    assert_eq!(event["write"], true, "{event}");
    let ask = |line: &str, headers: &str, body: &[u8]| ask(&event, line, headers, body);
    let get = |path: &str| ask(&format!("GET {path}"), "", b"");

    assert_eq!(ask("MKCOL /new", "", b"").0, 201);
    let time = "X-OC-Mtime: 1600000000\r\n";
    assert_eq!(ask("PUT /new/a%20b.txt", time, b"first").0, 201);
    assert_eq!(get("/new/a%20b.txt"), (200, b"first".to_vec()));
    assert_eq!(ask("PUT /new/a%20b.txt", time, b"other").0, 204);
    assert_eq!(get("/new/a%20b.txt"), (200, b"other".to_vec()));
    assert_eq!(ask("PUT /new/large.bin", time, &large).0, 201);
    let is_large = |(status, body): (u16, Vec<u8>)| status == 200 && body == large;
    assert!(is_large(get("/new/large.bin")));
    let (head, _) = answer(&event, "PUT /none", time, b"");
    assert!(head.starts_with("http/1.1 201"), "{head}");
    let keeps_the_time = head.contains("x-oc-mtime: accepted");
    let cannot = place.contains("s3:") || place.starts_with("webdav:");
    assert_eq!(keeps_the_time, !cannot, "{head}");
    assert_eq!(ask("PUT /nowhere/x", "", b"x").0, 409);

    // What a bucket does not say is not made up.
    let by_name = b"<propfind xmlns='DAV:'><prop><quota-used-bytes/></prop></propfind>";
    let (_, said) = ask("PROPFIND /", "Depth: 0\r\n", by_name);
    let said = String::from_utf8(said).unwrap();
    for number in ["<D:quota-available-bytes>", "<D:quota-used-bytes>"] {
        assert_eq!(said.contains(number), !place.contains("s3:"), "{said}");
    }

    let to = |path: &str| format!("Destination: {}{path}\r\n", url(&event));
    assert_eq!(ask("COPY /new", &to("copied"), b"").0, 201);
    assert!(is_large(get("/copied/large.bin")));
    assert_eq!(ask("MOVE /copied", &to("moved"), b"").0, 201);
    assert_eq!(get("/copied/a%20b.txt").0, 404);
    assert_eq!(get("/moved/a%20b.txt"), (200, b"other".to_vec()));
    assert_eq!(ask("MOVE /moved/a%20b.txt", &to("old.txt"), b"").0, 204);
    assert_eq!(get("/old.txt"), (200, b"other".to_vec()));
    // A folder with nothing in it but folders goes along too.
    for folder in ["/empty", "/empty/in%20it"] {
        assert_eq!(ask(&format!("MKCOL {folder}"), "", b"").0, 201);
    }
    assert_eq!(ask("MOVE /empty", &to("still%20empty"), b"").0, 201);
    assert_eq!(ask("MKCOL /gone", "", b"").0, 201);
    assert_eq!(ask("MKCOL /gone/in%20it", "", b"").0, 201);
    assert_eq!(ask("PUT /gone/file", "", b"x").0, 201);
    assert_eq!(ask("DELETE /gone", "", b"").0, 204);
    assert_eq!(ask("DELETE /moved", "", b"").0, 204);
    assert_eq!(ask("DELETE /none", "", b"").0, 204);
    assert_eq!(ask("DELETE /none", "", b"").0, 404);

    let there = [
        "file\t2800000\tnew/large.bin",
        "file\t5\tnew/a b.txt",
        "file\t5\told.txt",
        "folder\t0\tnew",
        "folder\t0\tstill empty",
        "folder\t0\tstill empty/in it",
    ];
    let listed = run(&["ls", place]);
    let mut listed: Vec<&str> = listed.lines().collect();
    listed.sort_unstable();
    assert_eq!(listed, there);
    run(&["cp", place, "after"]);
    let after = root.join("after");
    assert!(fs::read(after.join("new/large.bin")).unwrap() == large);
    assert_eq!(fs::read(after.join("old.txt")).unwrap(), b"other");
    // A bucket says when a file came there, and not the time it was given.
    let time = fs::metadata(after.join("new/a b.txt")).unwrap();
    let time = time.modified().unwrap().duration_since(UNIX_EPOCH);
    assert_eq!(time.unwrap().as_secs() == 1_600_000_000, keeps_the_time);
}

#[test]
fn a_folder_is_changed_through_a_server() {
    let tmp = tempfile::tempdir().unwrap();
    is_changed_through_a_server(tmp.path(), "place", &|_| ());
    let names = fs::read_dir(tmp.path().join("place")).unwrap();
    let mut names: Vec<_> = names.map(|name| name.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["new", "old.txt", "still empty"]);
}

#[test]
fn an_encrypted_folder_is_changed_through_a_server() {
    let tmp = tempfile::tempdir().unwrap();
    is_changed_through_a_server(tmp.path(), "crypt:place//", &|command| {
        command.env("MUX_CRYPT_PASSWORD", "potato");
    });
}

/// The machine is this one: in place of `ssh`, a program runs the system's
/// own SFTP server.
#[cfg(all(unix, feature = "ssh"))]
#[test]
fn a_folder_on_another_machine_is_changed_through_a_server() {
    use std::os::unix::fs::PermissionsExt;
    let servers = [
        "/usr/libexec/sftp-server",
        "/usr/lib/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
    ];
    let Some(server) = servers.iter().find(|path| Path::new(path).exists()) else {
        eprintln!("no sftp-server on this system: nothing was run");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let ssh = root.join("ssh");
    let noted = root.join("ran");
    let script = format!(
        "#!/bin/sh\necho x >> '{}'\nexec {server}\n",
        noted.display()
    );
    fs::write(&ssh, script).unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    let reach = |command: &mut Command| {
        command.env("MUX_SSH", &ssh);
        command.env("MUX_CRYPT_PASSWORD", "potato");
    };
    let place = format!("server:{}", root.join("place").display());
    is_changed_through_a_server(&root, &place, &reach);
    // Each command but the server reaches the machine once. The server does
    // so once to list the place, and once more for all that is changed.
    let ran = fs::read_to_string(&noted).unwrap().lines().count();
    assert!(ran < 12, "{ran}");
    let other = tempfile::tempdir().unwrap();
    let place = format!("crypt:{place}-sealed//");
    is_changed_through_a_server(other.path(), &place, &reach);
}

#[cfg(feature = "cloud")]
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_is_changed_through_a_server() {
    let bucket = bucket::Bucket::start("box", 1000).await;
    let endpoint = bucket.endpoint();
    let reach = |command: &mut Command| {
        command.env("AWS_ENDPOINT_URL", &endpoint);
        command.env("AWS_ACCESS_KEY_ID", "key");
        command.env("AWS_SECRET_ACCESS_KEY", "secret");
        command.env("AWS_REGION", "us-east-1");
        command.env("MUX_CRYPT_PASSWORD", "potato");
    };
    let tmp = tempfile::tempdir().unwrap();
    is_changed_through_a_server(tmp.path(), "s3://box/place", &reach);
    let tmp = tempfile::tempdir().unwrap();
    is_changed_through_a_server(tmp.path(), "crypt:s3://box/sealed//", &reach);
}

/// One server writes to another, as mux writes to any that speaks WebDAV.
#[cfg(feature = "cloud")]
#[test]
fn a_webdav_place_is_changed_through_a_server() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("far")).unwrap();
    let (_server, event) = serve(root, &["far", "--write"], Some("ann:secret"));
    is_changed_through_a_server(root, "webdav://place", &|command| {
        command.env("MUX_WEBDAV_ENDPOINT", url(&event));
        command.env("MUX_WEBDAV_USERNAME", "ann");
        command.env("MUX_WEBDAV_PASSWORD", "secret");
    });
    assert!(root.join("far/place/new/large.bin").exists());
}

/// Another machine that speaks WebDAV moves what was moved here, if it was
/// not mux that sent it there: then it has the time that the file has here.
#[cfg(feature = "cloud")]
#[test]
fn what_was_moved_in_the_source_is_moved_through_webdav() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for site in ["here", "far"] {
        fs::create_dir_all(root.join(site).join("old")).unwrap();
        for (name, bytes) in [("one", "the first"), ("two", "the other")] {
            let path = root.join(site).join("old").join(name);
            fs::write(&path, bytes).unwrap();
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
                .unwrap();
        }
    }
    fs::create_dir_all(root.join("here/new/in")).unwrap();
    fs::rename(root.join("here/old/one"), root.join("here/new/in/one")).unwrap();
    let (_server, event) = serve(root, &["far", "--write"], None);
    let mut sync = mux(root, &["sync", "here", "webdav://", "--delete"]);
    let done = sync.env("MUX_WEBDAV_ENDPOINT", url(&event)).output();
    let done = done.unwrap();
    succeeded(&done);
    let told = String::from_utf8_lossy(&done.stdout).into_owned();
    assert!(told.contains("move\tnew/in/one\tfrom old/one\n"), "{told}");
    assert_eq!(fs::read(root.join("far/new/in/one")).unwrap(), b"the first");
    assert_eq!(fs::read(root.join("far/old/two")).unwrap(), b"the other");
    assert!(!root.join("far/old/one").exists());
    assert!(!root.join("far/.mux-trash").exists());
}
