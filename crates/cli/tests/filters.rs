//! Run the real commands against disposable folders.
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mux"))
        .args(args)
        .current_dir(root)
        .env("MUX_STAGING", root.join("staging"))
        .env("MUX_KEY", root.join("reader.key"))
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) -> Vec<Value> {
    let output = run(root, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn write(root: &Path, path: &str, data: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, data).unwrap();
}

#[test]
fn filters_use_the_first_match_across_flags_and_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for path in [
        "keep.log",
        "x/no.log",
        "x/sub/keep.log",
        "cache/x",
        "x/cache/y",
        "x/t.txt",
        "t.txt",
    ] {
        write(root, &format!("src/{path}"), "abc");
    }
    write(
        root,
        "rules",
        "# comment\r\n\r\n*.log\r\ncache/\r\n/t.txt\r\n",
    );
    let args = [
        "cp",
        "src",
        "out",
        "--include=keep.log",
        "--exclude-from",
        "rules",
        "--include",
        "no.log",
        "--json",
    ];
    let preview = ok(root, &[&args[..], &["--dry-run"]].concat());
    let paths: Vec<_> = preview
        .iter()
        .filter(|e| e["event"] == "excluded")
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["cache", "t.txt", "x/cache", "x/no.log"]);
    assert_eq!(preview.last().unwrap()["files"], 3);
    assert!(!root.join("out").exists());
    ok(root, &args);
    for path in ["keep.log", "x/sub/keep.log", "x/t.txt"] {
        assert_eq!(fs::read(root.join("out").join(path)).unwrap(), b"abc");
    }
    for path in paths {
        assert!(!root.join("out").join(path).exists());
    }
}

#[test]
fn filters_keep_protected_ancestors_even_when_deleting_without_trash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "src/new", "abc");
    write(root, "src/cache/no", "skip");
    write(root, "out/old/sub/keep.tmp", "mine");
    write(root, "out/old/sub/unwanted", "stale");
    write(root, "out/cache/only-here", "mine");
    let args = [
        "sync",
        "src",
        "out",
        "--exclude",
        "**/*.tmp",
        "--exclude",
        "cache/",
        "--delete",
        "--no-trash",
        "--force",
        "--json",
    ];
    let preview = ok(root, &[&args[..], &["--dry-run"]].concat());
    assert!(
        preview
            .iter()
            .any(|e| e["event"] == "excluded" && e["path"] == "old/sub/keep.tmp")
    );
    assert!(
        !preview
            .iter()
            .any(|e| e["step"] == "remove" && e["path"] == "old")
    );
    assert!(root.join("out/old/sub/unwanted").exists());
    ok(root, &args);
    assert_eq!(
        fs::read(root.join("out/old/sub/keep.tmp")).unwrap(),
        b"mine"
    );
    assert_eq!(fs::read(root.join("out/cache/only-here")).unwrap(), b"mine");
    assert!(!root.join("out/old/sub/unwanted").exists());
    assert!(!root.join("out/cache/no").exists());
    ok(root, &[&args[..], &["--delete-excluded"]].concat());
    assert!(!root.join("out/old").exists());
    assert!(!root.join("out/cache").exists());
}

#[test]
fn filters_never_replace_a_directory_holding_a_protected_child() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "src/sub", "replace");
    write(root, "out/sub/important.tmp", "protected");
    write(root, "out/sibling", "unchanged");
    let result = run(
        root,
        &[
            "sync",
            "src",
            "out",
            "--delete",
            "--force",
            "--exclude",
            "*.tmp",
        ],
    );
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("excluded"));
    assert_eq!(
        fs::read(root.join("out/sub/important.tmp")).unwrap(),
        b"protected"
    );
    assert!(root.join("out/sibling").exists());
}

#[test]
fn filters_preserve_two_way_history_for_a_later_unfiltered_sync() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "a/cache/foo", "old");
    fs::create_dir(root.join("b")).unwrap();
    let args = ["sync", "a", "b", "--two-way", "--json"];
    ok(root, &args);
    write(root, "a/cache/foo", "new");
    write(root, "b/bar", "copy");
    ok(root, &[&args[..], &["--exclude", "cache/"]].concat());
    assert_eq!(fs::read(root.join("b/cache/foo")).unwrap(), b"old");
    assert_eq!(fs::read(root.join("a/bar")).unwrap(), b"copy");
    ok(root, &args);
    assert_eq!(fs::read(root.join("b/cache/foo")).unwrap(), b"new");
}

#[test]
fn filters_reject_invalid_input_before_any_action() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "src/a", "data");
    write(root, "bad", "*.log\n/\n");
    for flags in [
        ["--exclude-from", "bad"],
        ["--exclude-from", "absent"],
        ["--include", "//"],
    ] {
        let args = [&["cp", "src", "out", "--json"][..], &flags].concat();
        let out = run(root, &args);
        assert_eq!(out.status.code(), Some(2));
        let message: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(message["event"], "error");
        assert!(!root.join("out").exists());
    }
    let out = run(root, &["sync", "src", "out", "--delete-excluded"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(!root.join("out").exists());
    let out = run(root, &["cp", "src", "out", "--exclude", "a", "--dry-run"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("excluded  src  a"));
    assert!(!root.join("out").exists());
}

#[test]
fn filters_block_two_way_name_collisions_before_either_direction() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "a/cache/item", "protected");
    write(root, "a/unrelated", "not yet copied");
    write(root, "b/cache", "a file");
    let out = run(
        root,
        &["sync", "a", "b", "--two-way", "--exclude", "cache/"],
    );
    assert!(!out.status.success());
    assert_eq!(fs::read(root.join("a/cache/item")).unwrap(), b"protected");
    assert!(!root.join("b/unrelated").exists());
}

#[cfg(unix)]
#[test]
fn filters_prune_directories_before_their_names_are_read() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "src/keep", "yes");
    fs::create_dir(root.join("src/cache")).unwrap();
    let invalid = root.join("src/cache").join(OsStr::from_bytes(b"bad\xff"));
    // Some file systems refuse such names even before mux sees them.
    if fs::write(&invalid, "unreadable name").is_err() {
        return;
    }
    let unfiltered = run(root, &["cp", "src", "out", "--dry-run"]);
    assert!(!unfiltered.status.success());
    ok(root, &["cp", "src", "out", "--exclude", "cache/", "--json"]);
    assert!(!root.join("out/cache").exists());
    assert_eq!(fs::read(root.join("out/keep")).unwrap(), b"yes");
}

#[test]
fn filters_do_not_let_delete_excluded_bypass_the_mass_deletion_guard() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "src/one", "new");
    write(root, "out/cache/only", "mine");
    let args = [
        "sync",
        "src",
        "out",
        "--delete",
        "--delete-excluded",
        "--exclude",
        "cache/",
        "--json",
    ];
    let preview = ok(root, &[&args[..], &["--dry-run"]].concat());
    assert!(
        preview.last().unwrap()["stopped"]
            .as_str()
            .unwrap()
            .contains("--force")
    );
    let result = run(root, &args);
    assert!(!result.status.success());
    assert!(!root.join("out/one").exists());
    assert_eq!(fs::read(root.join("out/cache/only")).unwrap(), b"mine");
    assert!(!root.join("out/.mux-trash").exists());
}
