//! Drive the long-running command by its JSON pass boundaries.
#[allow(dead_code, reason = "only the child guard is needed here")]
mod kills;

use kills::KillOnDrop;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

fn watch(root: &Path, flags: &[&str]) -> (KillOnDrop, Receiver<Value>) {
    let mut child = KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_mux"))
            .current_dir(root)
            .args(["sync", "src", "dst", "--watch", "--json"])
            .args(flags)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if matches!(event["event"].as_str(), Some("synced" | "error"))
                && tx.send(event).is_err()
            {
                break;
            }
        }
    });
    (child, rx)
}

fn synced(rx: &Receiver<Value>) -> Value {
    let event = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("no sync result");
    assert_eq!(event["event"], "synced", "{event}");
    event
}

#[test]
fn watch_follows_nested_bursts_same_size_edits_and_deletes_before_periodic_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/sub")).unwrap();
    let file = root.join("src/sub/page");
    fs::write(&file, b"one").unwrap();
    let (_child, rx) = watch(
        root,
        &["--delete", "--exclude", "*.tmp", "--rescan", "3600"],
    );
    synced(&rx);
    let old = file.metadata().unwrap().modified().unwrap();
    fs::write(&file, b"two").unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(old)
        .unwrap();
    fs::write(root.join("src/skip.tmp"), b"skip").unwrap();
    for i in 0..12 {
        fs::write(root.join(format!("src/sub/{i}")), b"new").unwrap();
    }
    let pass = synced(&rx);
    assert_eq!(pass["replace"], 1, "{pass}");
    assert_eq!(pass["add"], 12, "{pass}");
    assert_eq!(fs::read(root.join("dst/sub/page")).unwrap(), b"two");
    assert!(!root.join("dst/skip.tmp").exists());
    fs::remove_file(file).unwrap();
    assert_eq!(synced(&rx)["remove"], 1);
    assert!(!root.join("dst/sub/page").exists());
}

#[test]
fn watch_follows_a_file_replaced_by_rename_and_stops_if_it_disappears() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("src"), b"initial").unwrap();
    let (mut child, rx) = watch(root, &["--rescan", "3600", "--delete", "--force"]);
    synced(&rx);
    for bytes in [b"first".as_slice(), b"second"] {
        fs::write(root.join("edit"), bytes).unwrap();
        fs::rename(root.join("edit"), root.join("src")).unwrap();
        assert_eq!(synced(&rx)["replace"], 1);
        assert_eq!(fs::read(root.join("dst")).unwrap(), bytes);
    }
    fs::remove_file(root.join("src")).unwrap();
    let error = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(error["event"], "error", "{error}");
    assert!(!child.0.wait().unwrap().success());
    assert_eq!(fs::read(root.join("dst")).unwrap(), b"second");
}

#[test]
fn watch_periodic_scan_repairs_a_change_with_no_source_event() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/keep"), b"unchanged").unwrap();
    let (_child, rx) = watch(root, &["--rescan", "1"]);
    synced(&rx);
    fs::remove_file(root.join("dst/keep")).unwrap();
    assert_eq!(synced(&rx)["add"], 1);
    assert_eq!(fs::read(root.join("dst/keep")).unwrap(), b"unchanged");
}

#[test]
fn watch_keeps_the_mass_deletion_guard_on_later_passes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/only"), b"keep").unwrap();
    let (mut child, rx) = watch(root, &["--delete"]);
    synced(&rx);
    fs::remove_file(root.join("src/only")).unwrap();
    let error = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(error["event"], "error", "{error}");
    assert!(error["message"].as_str().unwrap().contains("--force"));
    assert!(!child.0.wait().unwrap().success());
    assert_eq!(fs::read(root.join("dst/only")).unwrap(), b"keep");
}

#[test]
fn watch_rejects_overlapping_roots_and_nonlocal_sources_before_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    for (src, dst) in [
        ("src", "src/new/nested"),
        ("src", "."),
        ("https://example.org/file", "dst"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_mux"))
            .current_dir(root)
            .args(["sync", "--watch", "--json", src, dst])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let event: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(event["kind"], "usage");
    }
    assert!(!root.join("src/new").exists());
}
