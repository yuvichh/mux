//! Drives the real binary: one process seeds, another downloads.

mod kills;

use kills::{KillOnDrop, Moments};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_mux");

fn mux(key: &Path) -> Command {
    let mut command = Command::new(BIN);
    command.env("MUX_KEY", key).stdin(Stdio::null());
    command
}

#[test]
fn pipes_preserve_binary_data_and_never_reuse_a_previous_input_by_size() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let run = |args: &[&str], data: &[u8]| {
        let mut child = mux(&root.join("no-key"))
            .current_dir(root)
            .arg("cp")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        std::thread::scope(|s| {
            s.spawn(move || {
                let _ = input.write_all(data);
            });
            child.wait_with_output().unwrap()
        })
    };
    let binary = payload();
    for data in [binary.as_slice(), &vec![42; binary.len()], &[]] {
        let saved = run(&["-", "file", "--json"], data);
        assert!(saved.status.success(), "{saved:?}");
        let rows: Vec<serde_json::Value> = std::str::from_utf8(&saved.stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows[0]["source"], "-");
        assert_eq!(rows.last().unwrap()["event"], "done");
        let output = run(&["file", "-"], &[]);
        assert!(output.status.success());
        assert!(
            output.stdout == data,
            "wrong output for {} bytes",
            data.len()
        );
    }
    assert!(run(&["-", "./-"], b"literal").status.success());
    assert_eq!(run(&["./-", "-"], &[]).stdout, b"literal");
    let encoded = run(&["-", "-", "--json"], &binary);
    assert!(encoded.status.success());
    let mut bytes = Vec::new();
    for row in std::str::from_utf8(&encoded.stdout).unwrap().lines() {
        let item: serde_json::Value = serde_json::from_str(row).unwrap();
        assert_eq!(item["event"], "data");
        bytes.extend(STANDARD.decode(item["base64"].as_str().unwrap()).unwrap());
    }
    assert!(bytes == binary, "incorrect decoded pipe data");
    assert!(!root.join("no-key").exists());
    for args in [
        &["file", "./-", "-"][..],
        &["-", "-", "out"],
        &[".", "-"],
        &["-", "out", "--dry-run"],
    ] {
        let bad = run(args, &[]);
        assert_eq!(bad.status.code(), Some(2), "{bad:?}");
        assert_eq!(bad.stdout.len(), 0);
    }
    assert!(!root.join("out").exists());
}

#[test]
fn pipes_get_a_verified_ticket_without_progress_on_stdout() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bytes = payload();
    std::fs::write(root.join("file"), &bytes).unwrap();
    let (sender, ticket) = ticket_from(
        mux(&root.join("sender"))
            .current_dir(root)
            .args(["seed", "file", "--once"]),
    );
    let mut closed = get(&root.join("reader"), &ticket, Path::new("-"))
        .current_dir(root)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(closed.stdout.take());
    assert!(!closed.wait().unwrap().success());
    // A failed flush must not consume the one-time sender's acknowledgement.
    let result = get(&root.join("reader"), &ticket, Path::new("-"))
        .current_dir(root)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(ended(sender).success());
    assert!(
        result.stdout == bytes,
        "wrong peer output: {} bytes",
        result.stdout.len()
    );
    assert!(!root.join("-").exists());
}

#[test]
fn pipes_report_a_closed_stdout_without_panicking() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("file"), payload()).unwrap();
    let mut child = mux(&tmp.path().join("no-key"))
        .current_dir(tmp.path())
        .args(["cp", "file", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let result = child.wait_with_output().unwrap();
    let message = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{message}");
    assert!(
        message.contains("standard output") && !message.contains("panicked"),
        "{message}"
    );
}

#[test]
fn id_is_stable_across_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let key = tmp.path().join("node.key");
    let id = || {
        let output = mux(&key).arg("id").output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let first = id();
    assert_eq!(first.trim().len(), 64);
    assert_eq!(first, id());
}

#[test]
fn protocols_lists_what_this_build_can_use_and_needs_no_key() {
    let tmp = tempfile::tempdir().unwrap();
    let key = tmp.path().join("node.key");
    let output = mux(&key).arg("protocols").output().unwrap();
    assert!(output.status.success());

    let table = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Vec<&str>> = table
        .lines()
        .map(|line| line.split_whitespace().take(3).collect())
        .collect();
    let mut expected = vec![["SCHEME", "READ", "WRITE"], ["file", "yes", "yes"]];
    if cfg!(feature = "web") {
        expected.extend([["http", "yes", "yes"], ["https", "yes", "yes"]]);
        expected.push(["hf", "yes", "no"]);
        expected.push(["oci", "yes", "no"]);
    }
    expected.extend([["mux", "yes", "no"], ["peer", "no", "yes"]]);
    if cfg!(feature = "ssh") {
        expected.push(["ssh", "yes", "yes"]);
    }
    if cfg!(feature = "cloud") {
        // Both buckets and drives accept copies.
        expected.extend(["s3", "gs", "az"].map(|scheme| [scheme, "yes", "yes"]));
        let drives = ["gdrive", "dropbox", "onedrive", "webdav"];
        expected.extend(drives.map(|scheme| [scheme, "yes", "yes"]));
    }
    expected.push(["crypt", "yes", "yes"]);
    assert_eq!(rows, expected);
    // Listing protocols is no reason to give this machine a key.
    assert!(!key.exists());
}

#[test]
fn json_protocols_and_identity_are_machine_readable() {
    let tmp = tempfile::tempdir().unwrap();
    let key = tmp.path().join("identity");
    let lines = |args: [&str; 2]| {
        let out = mux(&key).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        std::str::from_utf8(&out.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    let protocols = lines(["--json", "protocols"]);
    assert_eq!(protocols, lines(["protocols", "--json"]));
    assert!(!key.exists());
    let expected = mux::protocols();
    assert_eq!(protocols.len(), expected.len());
    for (row, protocol) in protocols.iter().zip(expected) {
        assert_eq!(
            row,
            &serde_json::json!({
                "v": 1, "event": "protocol", "scheme": protocol.scheme,
                "reads": protocol.reads, "writes": protocol.writes, "about": protocol.about,
            })
        );
    }

    let identity = lines(["id", "--json"]);
    assert!(key.is_file());
    assert_eq!(identity, lines(["--json", "id"]));
    let out = mux(&key).arg("id").output().unwrap();
    assert!(out.status.success());
    let text = std::str::from_utf8(&out.stdout).unwrap().trim();
    assert_eq!(
        identity,
        [serde_json::json!({"v": 1, "event": "id", "node": text})]
    );
}

#[test]
fn json_id_reports_an_unreadable_key_without_an_id_event() {
    let tmp = tempfile::tempdir().unwrap();
    let out = mux(tmp.path()).args(["id", "--json"]).output().unwrap();
    assert!(!out.status.success());
    let error: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["v"], 1);
    assert_eq!(error["event"], "error");
    assert_eq!(error["code"], out.status.code().unwrap());
    assert!(error["message"].as_str().unwrap().contains("node key"));
}

/// Deterministic test data that does not compress or repeat.
fn payload() -> Vec<u8> {
    (0..3_000_000u32)
        .map(|i| (i ^ (i >> 9)).to_le_bytes()[0])
        .collect()
}

#[test]
fn inspection_streams_binary_and_base64_chunks_without_a_key() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let tmp = tempfile::tempdir().unwrap();
    let key = tmp.path().join("no-key");
    let bytes = payload();
    std::fs::write(tmp.path().join("sample.bin"), &bytes).unwrap();
    let run = |args: &[&str]| {
        mux(&key)
            .current_dir(tmp.path())
            .args(args)
            .output()
            .unwrap()
    };
    let raw = run(&["cat", "sample.bin"]);
    assert!(raw.status.success());
    assert_eq!(raw.stdout, bytes);
    let data = run(&["cat", "sample.bin", "--json"]);
    assert!(data.status.success());
    let mut decoded = Vec::new();
    let mut pieces = 0;
    for line in std::str::from_utf8(&data.stdout).unwrap().lines() {
        let chunk: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(chunk["v"], 1);
        assert_eq!(chunk["event"], "data");
        let part = STANDARD.decode(chunk["base64"].as_str().unwrap()).unwrap();
        assert!(part.len() <= mux::artifact::DEFAULT_CHUNK_SIZE as usize);
        decoded.extend(part);
        pieces += 1;
    }
    assert!(pieces > 1);
    assert_eq!(decoded, bytes);
    std::fs::write(tmp.path().join("empty"), []).unwrap();
    let empty = run(&["cat", "empty"]);
    assert!(empty.status.success() && empty.stdout.is_empty());
    let refused = run(&["--json", "cat", "."]);
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(failure(&refused.stdout)["event"], "error");
    assert!(!key.exists());
}

#[test]
fn inspection_checks_the_whole_tree_and_refuses_a_partial_listing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();
    for name in ["a", "b"] {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(dir.join("nested/file"), b"abc").unwrap();
    }
    let hash = run(&["hash", "a", "--json"]);
    assert!(hash.status.success());
    let value: serde_json::Value = serde_json::from_slice(&hash.stdout).unwrap();
    assert_eq!(value["event"], "hash");
    assert_eq!(value["path"], "nested/file");
    assert_eq!(
        value["digest"],
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let check = ["check", "a", "b", "--json"];
    assert!(run(&check).status.success());
    std::fs::write(root.join("b/not-ready.mux-part"), b"unfinished").unwrap();
    let incomplete = run(&check);
    assert!(!incomplete.status.success());
    assert_eq!(failure(&incomplete.stdout)["event"], "error");
    std::fs::remove_file(root.join("b/not-ready.mux-part")).unwrap();
    std::fs::create_dir(root.join("a/conflict")).unwrap();
    std::fs::write(root.join("b/conflict"), []).unwrap();
    std::fs::write(root.join("a/only-here"), []).unwrap();
    std::fs::write(root.join("b/only-there"), []).unwrap();
    let different = run(&check);
    assert_eq!(different.status.code(), Some(1));
    let rows: Vec<serde_json::Value> = std::str::from_utf8(&different.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let paths: Vec<_> = rows
        .iter()
        .filter(|row| row["equal"] == false)
        .map(|row| row["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["conflict", "only-here", "only-there"]);
    assert_eq!(rows.last().unwrap()["event"], "error");
    assert!(!key.exists());
}

#[cfg(unix)]
#[test]
fn inspection_does_not_panic_when_a_pipe_closes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("sample"), payload()).unwrap();
    for args in [
        &["ls", "sample"][..],
        &["hash", "sample"],
        &["cat", "sample"],
        &["check", "sample", "sample"],
        &["id"],
        &["protocols"],
    ] {
        for json in [false, true] {
            let mut command = mux(&root.join("node.key"));
            if json {
                command.arg("--json");
            }
            // Close the reader before starting mux so even a single line fails.
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let out = command
                .current_dir(root)
                .args(args)
                .stdout(writer)
                .output()
                .unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{args:?} json={json} {err}");
            assert!(err.contains("Check the pipe"), "{args:?} json={json} {err}");
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn mount_refuses_recursion_and_single_files_without_a_driver() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    std::fs::create_dir_all(root.join("source/view")).unwrap();
    std::fs::write(root.join("source/file"), b"original").unwrap();
    for (source, advice) in [
        ("source", "outside the source"),
        ("source/file", "Mount a folder"),
    ] {
        let out = mux(&key)
            .current_dir(root)
            .args(["mount", source, "source/view", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let error: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(error["event"], "error");
        assert!(
            error["message"].as_str().unwrap().contains(advice),
            "{error}"
        );
    }
    assert_eq!(
        std::fs::read(root.join("source/file")).unwrap(),
        b"original"
    );
    assert!(!key.exists());
}

/// Seeds `source` from a new process and returns it with its ticket.
fn seed(key: &Path, source: &Path) -> (KillOnDrop, String) {
    ticket_from(mux(key).args(["seed", "--chunk-size", "64K"]).arg(source))
}

/// Starts an offer on loopback and reads the ticket printed by the command.
fn ticket_from(command: &mut Command) -> (KillOnDrop, String) {
    let mut seeder = KillOnDrop(
        command
            .args(["--no-relay", "--listen", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut ticket = String::new();
    BufReader::new(seeder.0.stdout.take().unwrap())
        .read_line(&mut ticket)
        .unwrap();
    let ticket = ticket.trim().to_owned();
    assert!(
        ticket.starts_with("mux://"),
        "unexpected output: {ticket:?}"
    );
    (seeder, ticket)
}

/// A `get` command for `ticket` that writes into `out`.
fn get(key: &Path, ticket: &str, out: &Path) -> Command {
    let mut command = mux(key);
    command
        .args([
            "get",
            ticket,
            "--no-relay",
            "--listen",
            "127.0.0.1:0",
            "--out",
        ])
        .arg(out)
        .stderr(Stdio::null());
    command
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod native_acl {
    use std::path::Path;
    #[cfg(target_os = "macos")]
    pub(super) fn set(path: &Path, id: u32) {
        let entries = id
            .checked_sub(1)
            .map(|_| {
                exacl::AclEntry::allow_group(
                    if id == 1 { "staff" } else { "everyone" },
                    exacl::Perm::READ,
                    None,
                )
            })
            .into_iter()
            .collect::<Vec<_>>();
        exacl::setfacl(&[path], &entries, None).unwrap();
    }
    #[cfg(target_os = "macos")]
    pub(super) fn read(path: &Path) -> Vec<exacl::AclEntry> {
        exacl::getfacl(path, None).unwrap()
    }
    #[cfg(target_os = "linux")]
    pub(super) fn set(path: &Path, id: u32) {
        let mut data = 2u32.to_le_bytes().to_vec();
        for (tag, perm, who) in [
            (1u16, 7u16, u32::MAX),
            (2, 4, 1000 + id),
            (4, 5, u32::MAX),
            (16, 5, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            data.extend(tag.to_le_bytes());
            data.extend(perm.to_le_bytes());
            data.extend(who.to_le_bytes());
        }
        let name = if path.is_dir() {
            "system.posix_acl_default"
        } else {
            "system.posix_acl_access"
        };
        if id == 0 {
            xattr::remove(path, name).unwrap();
        } else {
            xattr::set(path, name, &data).unwrap();
        }
    }
    #[cfg(target_os = "linux")]
    pub(super) fn read(path: &Path) -> Option<Vec<u8>> {
        xattr::get(
            path,
            if path.is_dir() {
                "system.posix_acl_default"
            } else {
                "system.posix_acl_access"
            },
        )
        .unwrap()
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn acls_skipped_without_receiver_opt_in_are_counted() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("data"), b"hello").unwrap();
    native_acl::set(&root.join("data"), 1);
    let (sender, ticket) = ticket_from(mux(&root.join("sender")).current_dir(root).args([
        "seed",
        "data",
        "--preserve",
        "acls",
        "--once",
    ]));
    let out = get(&root.join("reader"), &ticket, &root.join("out"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(ended(sender).success());
    let summary: serde_json::Value = serde_json::from_str(
        std::str::from_utf8(&out.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(summary["skipped_acls"], 1);
    assert_ne!(
        native_acl::read(&root.join("data")),
        native_acl::read(&root.join("out/data"))
    );
}

#[test]
#[cfg(target_os = "linux")]
fn acls_on_a_filesystem_without_acl_support_are_counted() {
    let Some(other) = std::env::var_os("MUX_TEST_NO_ACL_TMP") else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let out = tempfile::tempdir_in(other).unwrap();
    std::fs::write(root.join("data"), b"hello").unwrap();
    native_acl::set(&root.join("data"), 1);
    let copy = mux(&root.join("key"))
        .current_dir(root)
        .args(["cp", "--preserve", "acls", "--json", "data"])
        .arg(out.path())
        .output()
        .unwrap();
    assert!(copy.status.success(), "{copy:?}");
    let summary: serde_json::Value = serde_json::from_str(
        std::str::from_utf8(&copy.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(summary["skipped_acls"], 1);
    let probe = mux(&root.join("key"))
        .arg("probe")
        .arg(out.path())
        .output()
        .unwrap();
    assert!(probe.status.success(), "{probe:?}");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn acls_survive_copies_peer_transfers_and_metadata_only_sync() {
    use native_acl::{read, set};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let run = |args: &[&str]| {
        mux(&root.join("key"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap()
    };
    std::fs::create_dir_all(root.join("src/sub")).unwrap();
    std::fs::write(root.join("src/sub/file"), b"same").unwrap();
    std::fs::write(root.join("src/empty"), []).unwrap();
    for name in ["src/sub/file", "src/sub"] {
        set(&root.join(name), 1);
    }
    let old = read(&root.join("src/sub/file"));
    let copy = run(&["cp", "src", "dst", "--preserve", "all"]);
    assert!(copy.status.success(), "{copy:?}");
    let verify = |dir: &str| {
        for path in ["sub", "sub/file"] {
            assert_eq!(
                read(&root.join("src").join(path)),
                read(&root.join(dir).join(path)),
                "{dir}/{path}"
            );
        }
    };
    verify("dst");
    let probe = run(&["probe", "dst", "--json"]);
    let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(info["acls"], 2);
    let (sender, ticket) = ticket_from(mux(&root.join("sender")).current_dir(root).args([
        "seed",
        "src",
        "--preserve",
        "acls",
        "--once",
    ]));
    let out = get(&root.join("reader"), &ticket, &root.join("out"))
        .args(["--preserve", "acls", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(ended(sender).success());
    verify("out/src");
    let sync = || {
        run(&[
            "sync",
            "src",
            "dst",
            "--preserve",
            "acls",
            "--backup-dir",
            "saved",
            "--checksum",
        ])
    };
    set(&root.join("src/sub/file"), 2);
    let changed = sync();
    assert!(changed.status.success(), "{changed:?}");
    verify("dst");
    assert_eq!(read(&root.join("saved/sub/file")), old);
    for name in ["src/sub/file", "src/sub"] {
        set(&root.join(name), 0);
    }
    let removed = sync();
    assert!(removed.status.success(), "{removed:?}");
    verify("dst");
    let again = sync();
    assert!(
        again.status.success() && again.stdout.is_empty(),
        "{again:?}"
    );
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn owner_copy_sync_and_ticket_keep_file_and_directory_groups() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src/sub")).unwrap();
    std::fs::write(root.join("src/sub/file"), b"hello").unwrap();
    std::os::unix::fs::symlink("sub/file", root.join("src/link")).unwrap();
    let ids = |path: &str| {
        let meta = root.join(path).metadata().unwrap();
        (meta.uid(), meta.gid())
    };
    let run = |args: &[&str]| {
        mux(&root.join("key"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap()
    };
    let copy = run(&["cp", "src", "dst", "--preserve", "owner", "--json"]);
    assert!(copy.status.success(), "{copy:?}");
    assert_eq!(ids("src/sub/file"), ids("dst/sub/file"));
    let sync = || run(&["sync", "src", "dst", "--preserve", "owner"]);
    let (uid, gid) = ids("src/sub/file");
    if uid == 0 {
        for path in ["src/sub/file", "src/sub"] {
            std::os::unix::fs::chown(root.join(path), Some(12345), Some(12346)).unwrap();
        }
        let changed = sync();
        assert!(changed.status.success(), "{changed:?}");
        assert_eq!(ids("dst/sub/file"), (12345, 12346));
        assert_eq!(ids("dst/sub"), (12345, 12346));
        assert_eq!(ids("dst"), (uid, gid));
    }
    let again = sync();
    assert!(
        again.status.success() && again.stdout.is_empty(),
        "{again:?}"
    );
    let (sender, ticket) = ticket_from(mux(&root.join("sender")).current_dir(root).args([
        "seed",
        "src",
        "--preserve",
        "owner",
        "--once",
    ]));
    let reader = root.join("reader");
    let probe = with_ticket(&reader, ["--json", "probe"], &ticket)
        .output()
        .unwrap();
    let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(info["owners"], 3);
    let received = get(&reader, &ticket, &root.join("out"))
        .args(["--preserve", "owner", "--json"])
        .output()
        .unwrap();
    assert!(received.status.success(), "{received:?}");
    assert!(ended(sender).success());
    assert_eq!(ids("out/src/sub"), ids("src/sub"));
    assert_eq!(ids("out/src/sub/file"), ids("src/sub/file"));
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn owner_peer_needs_receiver_opt_in_and_reports_unavailable_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("data"), b"example").unwrap();
    let reader = root.join("reader");
    let (sender, ticket) = ticket_from(mux(&root.join("sender")).current_dir(root).args([
        "seed",
        "data",
        "--preserve",
        "owner",
        "--once",
    ]));
    let result = get(&reader, &ticket, &root.join("out"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(ended(sender).success());
    let summary: serde_json::Value = serde_json::from_str(
        std::str::from_utf8(&result.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(summary["skipped_owners"], 1);
    let (_sender, ordinary) = ticket_from(
        mux(&root.join("sender"))
            .current_dir(root)
            .args(["seed", "data"]),
    );
    let result = get(&reader, &ordinary, &root.join("another"))
        .args(["--preserve", "owner", "--json"])
        .output()
        .unwrap();
    assert!(!result.status.success(), "{result:?}");
    assert!(!root.join("another/data").exists());
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn owner_download_never_writes_through_a_linked_part_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("data"), b"new contents").unwrap();
    std::fs::write(root.join("other"), b"untouched").unwrap();
    let (_sender, ticket) = ticket_from(mux(&root.join("sender")).current_dir(root).args([
        "seed",
        "data",
        "--preserve",
        "owner",
    ]));
    for dir in ["soft", "hard"] {
        let out = root.join(dir);
        std::fs::create_dir(&out).unwrap();
        let part = out.join("data.mux-part");
        if dir == "soft" {
            std::os::unix::fs::symlink(root.join("other"), &part).unwrap();
        } else {
            std::fs::hard_link(root.join("other"), &part).unwrap();
        }
        let result = get(&root.join("reader"), &ticket, &out)
            .args(["--preserve", "owner"])
            .output()
            .unwrap();
        assert_eq!(std::fs::read(root.join("other")).unwrap(), b"untouched");
        assert!(!result.status.success(), "{result:?}");
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn owner_permission_denied_reports_the_skipped_entry() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    if root.metadata().unwrap().uid() == 0 {
        return;
    }
    let copy = |json: bool, name: &str| {
        let mut cmd = mux(&root.join("key"));
        if json {
            cmd.arg("--json");
        }
        cmd.current_dir(root)
            .args(["cp", "--preserve", "owner", "/etc/hosts", name])
            .output()
            .unwrap()
    };
    let result = copy(true, "one");
    assert!(result.status.success(), "{result:?}");
    let line: serde_json::Value = serde_json::from_str(
        std::str::from_utf8(&result.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(line["skipped_owners"], 1, "{result:?}");
    assert_eq!(
        std::fs::read(root.join("one")).unwrap(),
        std::fs::read("/etc/hosts").unwrap()
    );
    let text = copy(false, "two");
    assert!(
        text.status.success() && String::from_utf8_lossy(&text.stderr).contains("ownership"),
        "{text:?}"
    );
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn xattrs_copy_and_sync_detect_metadata_only_edits_and_keep_old_attributes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let run = |args: &[&str]| {
        mux(&root.join("key"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap()
    };
    let get = |path: &str| xattr::get(root.join(path), "user.mux").unwrap();
    std::fs::create_dir_all(root.join("a/sub")).unwrap();
    std::fs::write(root.join("a/sub/data"), b"contents").unwrap();
    for path in ["a", "a/sub", "a/sub/data"] {
        xattr::set(root.join(path), "user.mux", &[0, 255, 0]).unwrap();
    }
    assert!(run(&["cp", "a", "ordinary"]).status.success());
    assert_eq!(get("ordinary/sub/data"), None);
    let cp = run(&["cp", "a", "b", "--preserve", "xattrs"]);
    assert!(cp.status.success(), "{cp:?}");
    for path in ["b", "b/sub", "b/sub/data"] {
        assert_eq!(get(path), Some(vec![0, 255, 0]));
    }
    let sync = || {
        run(&[
            "sync",
            "--preserve",
            "xattrs",
            "a",
            "b",
            "--backup-dir",
            "history",
        ])
    };
    xattr::set(root.join("a/sub/data"), "user.mux", b"changed").unwrap();
    xattr::remove(root.join("a/sub"), "user.mux").unwrap();
    let preview = run(&["sync", "--preserve", "xattrs", "a", "b", "--dry-run"]);
    assert!(
        String::from_utf8_lossy(&preview.stdout).contains("sub/data"),
        "{preview:?}"
    );
    assert_eq!(get("b/sub/data"), Some(vec![0, 255, 0]));
    let result = sync();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(get("b/sub"), None);
    assert_eq!(get("b/sub/data"), Some(b"changed".to_vec()));
    assert_eq!(get("history/sub/data"), Some(vec![0, 255, 0]));
    let again = sync();
    assert!(
        again.status.success() && again.stdout.is_empty(),
        "{again:?}"
    );
    xattr::remove(root.join("a/sub/data"), "user.mux").unwrap();
    assert!(sync().status.success());
    assert_eq!(get("b/sub/data"), None);
    assert_eq!(get("history/sub/data"), Some(b"changed".to_vec()));
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn xattrs_checksum_copy_repairs_attributes_and_probe_counts_without_printing_them() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for file in ["a", "b"] {
        std::fs::write(root.join(file), b"same").unwrap();
    }
    xattr::set(root.join("a"), "user.private", b"sample-value").unwrap();
    let run = |args: &[&str]| {
        mux(&root.join("key"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap()
    };
    let copy = run(&["cp", "a", "b", "--preserve", "xattrs", "--checksum"]);
    assert!(copy.status.success(), "{copy:?}");
    assert_eq!(
        xattr::get(root.join("b"), "user.private").unwrap(),
        Some(b"sample-value".to_vec())
    );
    let probe = run(&["probe", "--json", "b"]);
    let line: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(line["xattrs"], 1);
    assert!(!line.to_string().contains("sample-value"));
    assert!(!line.to_string().contains("user.private"));
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn xattrs_peer_sync_remaps_attributes_after_omitting_an_unchanged_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["src", "dst"] {
        std::fs::create_dir(root.join(dir)).unwrap();
        for name in ["a", "b"] {
            let path = root.join(dir).join(name);
            std::fs::write(&path, b"bytes").unwrap();
            set_mtime(&path, 1_700_000_000);
            xattr::set(&path, "user.label", name.as_bytes()).unwrap();
        }
    }
    xattr::set(root.join("dst/b"), "user.label", b"old").unwrap();
    let (_sender, ticket) = ticket_from(mux(&root.join("sender")).current_dir(root).args([
        "send",
        "--ticket",
        "src",
        "--preserve",
        "all",
    ]));
    let result = mux(&root.join("reader"))
        .current_dir(root)
        .args([
            "sync",
            &ticket,
            "dst",
            "--no-relay",
            "--listen",
            "127.0.0.1:0",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let summary: serde_json::Value = serde_json::from_str(
        std::str::from_utf8(&result.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(summary["replace"], 1);
    assert_eq!(summary["fetched"], 0);
    for name in ["a", "b"] {
        assert_eq!(
            xattr::get(root.join("dst").join(name), "user.label")
                .unwrap()
                .unwrap(),
            name.as_bytes()
        );
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn xattrs_peer_offer_carries_empty_values_and_hard_links() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir(root.join("src")).unwrap();
    let file = root.join("src/a");
    std::fs::write(&file, b"bytes").unwrap();
    xattr::set(&file, "user.empty", b"").unwrap();
    xattr::set(&file, "user.binary", &[0, 255, 10]).unwrap();
    std::fs::hard_link(&file, root.join("src/b")).unwrap();
    let (sender, ticket) = ticket_from(mux(&root.join("sender")).current_dir(root).args([
        "seed",
        "src",
        "--once",
        "--preserve",
        "hard-links,xattrs",
    ]));
    let received = get(&root.join("reader"), &ticket, &root.join("out"))
        .output()
        .unwrap();
    assert!(received.status.success(), "{received:?}");
    assert!(ended(sender).success());
    let a = root.join("out/src/a");
    let b = root.join("out/src/b");
    assert_eq!(a.metadata().unwrap().ino(), b.metadata().unwrap().ino());
    assert_eq!(xattr::get(a, "user.empty").unwrap(), Some(vec![]));
    assert_eq!(
        xattr::get(b, "user.binary").unwrap(),
        Some(vec![0, 255, 10])
    );
}

#[test]
#[cfg(unix)]
fn hard_links_survive_a_filtered_copy_and_a_peer_ticket() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let tree = root.join("src");
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    let data = payload();
    std::fs::write(tree.join("a"), &data).unwrap();
    for name in ["b", "sub/c"] {
        std::fs::hard_link(tree.join("a"), tree.join(name)).unwrap();
    }
    std::fs::write(tree.join("independent"), &data).unwrap();
    std::fs::write(tree.join("empty"), []).unwrap();
    std::fs::hard_link(tree.join("empty"), tree.join("other-empty")).unwrap();
    let inode = |path: &str| root.join(path).metadata().unwrap().ino();
    let run = |args: &[&str]| {
        mux(&root.join("key"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["cp", "src", "plain"]).status.success());
    assert_ne!(inode("plain/a"), inode("plain/b"));
    let probe = run(&["probe", "src", "--json"]);
    let probe: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(probe["hard_links"], 3);
    let copy = run(&[
        "cp",
        "src",
        "dst",
        "--preserve",
        "hard-links",
        "--exclude",
        "a",
        "--json",
    ]);
    assert!(copy.status.success(), "{copy:?}");
    let fetched = |out: &std::process::Output| {
        let event: serde_json::Value = serde_json::from_str(
            std::str::from_utf8(&out.stdout)
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(event["fetched"], data.len() * 2, "{out:?}");
    };
    fetched(&copy);
    assert!(!root.join("dst/a").exists());
    assert_eq!(inode("dst/b"), inode("dst/sub/c"));
    assert_ne!(inode("dst/b"), inode("dst/independent"));
    assert_ne!(inode("dst/b"), inode("src/b"));
    assert_eq!(inode("dst/empty"), inode("dst/other-empty"));

    let (sender, ticket) = ticket_from(mux(&root.join("sender")).arg("seed").arg(&tree).args([
        "--once",
        "--preserve",
        "hard-links",
    ]));
    let received = get(&root.join("reader"), &ticket, &root.join("out"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(received.status.success(), "{received:?}");
    assert!(ended(sender).success());
    fetched(&received);
    assert_eq!(inode("out/src/a"), inode("out/src/b"));
    assert_eq!(inode("out/src/a"), inode("out/src/sub/c"));
    assert_ne!(inode("out/src/a"), inode("out/src/independent"));
    assert_eq!(std::fs::read(root.join("out/src/sub/c")).unwrap(), data);
}

#[test]
#[cfg(unix)]
fn hard_links_sync_repairs_topology_and_keeps_backups() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["a", "b"] {
        std::fs::create_dir(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("first"), b"old").unwrap();
    }
    std::fs::write(root.join("a/unrelated"), b"skip me").unwrap();
    std::fs::hard_link(root.join("a/first"), root.join("a/z")).unwrap();
    let sync = || {
        mux(&root.join("key"))
            .current_dir(root)
            .args([
                "sync",
                "a",
                "b",
                "--preserve",
                "hard-links",
                "--backup-dir",
                "saved",
            ])
            .output()
            .unwrap()
    };
    let inode = |path: &str| root.join(path).metadata().unwrap().ino();
    let first = sync();
    assert!(first.status.success(), "{first:?}");
    assert_eq!(inode("b/first"), inode("b/z"));
    let again = sync();
    assert!(
        again.status.success() && again.stdout.is_empty(),
        "{again:?}"
    );
    std::fs::remove_file(root.join("b/z")).unwrap();
    std::fs::write(root.join("b/z"), b"old").unwrap();
    set_mtime(&root.join("a/first"), 1_700_000_000);
    set_mtime(&root.join("b/z"), 1_700_000_000);
    set_mtime(&root.join("b/first"), 1_700_000_000);
    let repaired = sync();
    assert!(repaired.status.success(), "{repaired:?}");
    assert_eq!(inode("b/first"), inode("b/z"));
    std::fs::write(root.join("a/z"), b"new content").unwrap();
    let changed = sync();
    assert!(changed.status.success(), "{changed:?}");
    assert_eq!(std::fs::read(root.join("saved/z")).unwrap(), b"old");
    assert_eq!(std::fs::read(root.join("b/z")).unwrap(), b"new content");
    assert_eq!(inode("b/first"), inode("b/z"));
    assert_ne!(inode("saved/z"), inode("b/z"));
    std::fs::remove_file(root.join("a/z")).unwrap();
    std::fs::copy(root.join("a/first"), root.join("a/z")).unwrap();
    for path in ["a/first", "a/z", "b/z"] {
        set_mtime(&root.join(path), 1_700_000_001);
    }
    let split = sync();
    assert!(split.status.success(), "{split:?}");
    assert_ne!(inode("b/first"), inode("b/z"));
}

#[cfg(unix)]
#[test]
fn hard_links_do_not_leave_stale_partial_aliases_or_follow_destination_links() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["src", "out/src"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("src/a"), b"file").unwrap();
    std::fs::hard_link(root.join("src/a"), root.join("src/b")).unwrap();
    std::fs::write(root.join("outside"), b"unrelated").unwrap();
    std::os::unix::fs::symlink(root.join("outside"), root.join("out/src/b")).unwrap();
    std::fs::write(root.join("out/src/b.mux-part"), b"stale").unwrap();
    let copy = mux(&root.join("key"))
        .current_dir(root)
        .args(["cp", "src", "out/", "--preserve", "hard-links"])
        .output()
        .unwrap();
    assert!(copy.status.success(), "{copy:?}");
    assert_eq!(std::fs::read(root.join("out/src/b")).unwrap(), b"file");
    assert_eq!(std::fs::read(root.join("outside")).unwrap(), b"unrelated");
    assert!(!root.join("out/src/b.mux-part").exists());
}

#[cfg(unix)]
#[test]
fn hard_links_copy_does_not_merge_independent_groups_already_on_disk() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["src", "out/src"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("a"), b"identical").unwrap();
        set_mtime(&root.join(dir).join("a"), 1_700_000_000);
    }
    std::fs::write(root.join("src/b"), b"identical").unwrap();
    set_mtime(&root.join("src/b"), 1_700_000_000);
    std::fs::hard_link(root.join("src/a"), root.join("src/c")).unwrap();
    std::fs::hard_link(root.join("out/src/a"), root.join("out/src/b")).unwrap();
    let run = || {
        mux(&root.join("key"))
            .current_dir(root)
            .args(["cp", "src", "out/", "--preserve", "hard-links"])
            .output()
            .unwrap()
    };
    let first = run();
    assert!(first.status.success(), "{first:?}");
    let inode = |name: &str| root.join("out/src").join(name).metadata().unwrap().ino();
    assert_eq!(inode("a"), inode("c"));
    assert_ne!(inode("a"), inode("b"));
    let before = inode("a");
    let again = run();
    assert!(again.status.success(), "{again:?}");
    assert_eq!(before, inode("a"));
}

#[cfg(unix)]
#[test]
fn hard_links_peer_sync_renumbers_a_subset_and_resumes_without_fetching_aliases() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["source", "target"] {
        std::fs::create_dir(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("a"), b"unchanged").unwrap();
        set_mtime(&root.join(dir).join("a"), 1_700_000_000);
    }
    let data = payload();
    std::fs::write(root.join("source/b"), &data).unwrap();
    std::fs::hard_link(root.join("source/b"), root.join("source/c")).unwrap();
    std::fs::write(root.join("target/b.mux-part"), &data[..1_048_576]).unwrap();
    let (_sender, ticket) = ticket_from(
        mux(&root.join("sender"))
            .arg("send")
            .arg(root.join("source"))
            .args(["--ticket", "--preserve", "hard-links"]),
    );
    let sync = mux(&root.join("reader"))
        .current_dir(root)
        .args([
            "sync",
            &ticket,
            "target",
            "--json",
            "--no-relay",
            "--listen",
            "127.0.0.1:0",
        ])
        .output()
        .unwrap();
    assert!(sync.status.success(), "{sync:?}");
    let summary: serde_json::Value = serde_json::from_str(
        std::str::from_utf8(&sync.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(summary["kept"], 1_048_576, "{sync:?}");
    assert_eq!(summary["fetched"], data.len() - 1_048_576, "{sync:?}");
    assert_eq!(
        root.join("target/b").metadata().unwrap().ino(),
        root.join("target/c").metadata().unwrap().ino()
    );
    assert_eq!(std::fs::read(root.join("target/c")).unwrap(), data);
}

#[test]
fn seed_then_get() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("payload.bin");
    let data = payload();
    std::fs::write(&source, &data).unwrap();
    let (_seeder, ticket) = seed(&tmp.path().join("seed.key"), &source);

    let out = tmp.path().join("out");
    let status = get(&tmp.path().join("get.key"), &ticket, &out)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(out.join("payload.bin")).unwrap(), data);
}

/// Three processes: a seeder, a downloader that keeps serving, and a second
/// downloader that arrives while both are up.
#[test]
fn a_second_downloader_joins_a_running_swarm() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("payload.bin");
    let data = payload();
    std::fs::write(&source, &data).unwrap();
    let (_seeder, ticket) = seed(&tmp.path().join("seed.key"), &source);

    let first = tmp.path().join("first");
    let _first = KillOnDrop(
        get(&tmp.path().join("first.key"), &ticket, &first)
            .arg("--seed")
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while std::fs::read(first.join("payload.bin")).ok().as_ref() != Some(&data) {
        assert!(
            Instant::now() < deadline,
            "the first download did not finish"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let second = tmp.path().join("second");
    let status = get(&tmp.path().join("second.key"), &ticket, &second)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(second.join("payload.bin")).unwrap(), data);
}

/// What is added to a file's name while it is being downloaded.
const PART_SUFFIX: &str = ".mux-part";

/// Every file under `root`, by its path relative to `root`.
fn files_under(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn visit(root: &Path, dir: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                let name: Vec<_> = relative
                    .iter()
                    .map(|part| part.to_str().unwrap().to_owned())
                    .collect();
                found.insert(name.join("/"), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    visit(root, root, &mut found);
    found
}

/// Stops a download dead at random moments, as a crash or a power cut
/// would. Whenever it stops, every file that has its final name is complete
/// and correct, and running the download again finishes it.
#[test]
fn a_download_killed_at_any_moment_leaves_only_whole_files_and_resumes() {
    const ROUNDS: usize = 8;

    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    std::fs::create_dir_all(source.join("nested")).unwrap();
    let data = payload();
    for (number, name) in ["a.bin", "b.bin", "nested/c.bin", "nested/d.bin"]
        .iter()
        .enumerate()
    {
        // Each file differs, and the last is cut short of a whole chunk.
        let mut contents = data.clone();
        contents.rotate_left(number * 1000 + 1);
        contents.truncate(contents.len() - number * 777);
        std::fs::write(source.join(name), contents).unwrap();
    }
    std::fs::write(source.join("empty"), b"").unwrap();
    let expected = files_under(&source);
    let (_seeder, ticket) = seed(&tmp.path().join("seed.key"), &source);
    let key = tmp.path().join("get.key");
    let quiet = |out: &Path| {
        let mut command = get(&key, &ticket, out);
        command.stdout(Stdio::null());
        command
    };

    // How long an undisturbed download takes on this machine. The first one
    // pays for what the later ones do not: the key is made, and the program
    // is read from disk. Timed against it, most kills would come after a
    // later download was already done, so the second is the one timed.
    assert!(quiet(&tmp.path().join("first")).status().unwrap().success());
    let started = Instant::now();
    assert!(quiet(&tmp.path().join("whole")).status().unwrap().success());
    let whole = started.elapsed();
    assert_eq!(
        files_under(&tmp.path().join("whole").join("tree")),
        expected
    );

    let mut moments = Moments::new(ROUNDS, whole);
    while let Some(round) = moments.round() {
        let out = tmp.path().join(format!("out-{round}"));
        // Kill it twice, so that a resumed download is interrupted too.
        for kill in 0..2 {
            let after = moments.next();
            kills::kill(&mut quiet(&out), after);

            let found = files_under(&out.join("tree"));
            for (name, contents) in &found {
                if name.ends_with(PART_SUFFIX) {
                    continue;
                }
                assert!(
                    expected.get(name) == Some(contents),
                    "round {round}, killed after {after:?}: {name} has its final name but \
                     is not the whole file"
                );
            }
            if kill == 0 {
                moments.first_kill(found != expected);
            }
        }

        assert!(
            quiet(&out).status().unwrap().success(),
            "round {round}: the download did not resume"
        );
        assert!(
            files_under(&out.join("tree")) == expected,
            "round {round}: the resumed download differs from the source"
        );
    }
}

/// A link that stays inside the tree is sent. One that points outside it is
/// left out, and `seed` says so.
#[cfg(unix)]
#[test]
fn seed_says_what_it_left_out() {
    use std::io::Read;
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("a.bin"), b"data").unwrap();
    std::os::unix::fs::symlink("a.bin", source.join("inside")).unwrap();
    std::os::unix::fs::symlink("/etc/hosts", source.join("outside")).unwrap();

    let mut seeder = KillOnDrop(
        mux(&tmp.path().join("seed.key"))
            .args(["seed", "--no-relay", "--listen", "127.0.0.1:0"])
            .arg(&source)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // The ticket is printed once indexing is done, after any note.
    let mut ticket = String::new();
    BufReader::new(seeder.0.stdout.take().unwrap())
        .read_line(&mut ticket)
        .unwrap();
    assert!(
        ticket.starts_with("mux://"),
        "unexpected output: {ticket:?}"
    );
    seeder.0.kill().unwrap();
    let mut said = String::new();
    seeder
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();

    assert!(said.contains("note: left out 1 entry."), "{said}");
    assert!(said.contains("Links that point outside the tree"), "{said}");
}

#[test]
fn a_bad_ticket_is_a_usage_error() {
    let tmp = tempfile::tempdir().unwrap();
    let output = mux(&tmp.path().join("node.key"))
        .args(["get", "not-a-ticket"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ticket"), "{stderr}");
}

/// What cannot be done as it is typed ends with 2, whichever command it
/// is, and gives this machine no key.
#[test]
fn a_command_that_asks_for_what_cannot_be_done_is_a_usage_error() {
    let tmp = tempfile::tempdir().unwrap();
    let key = tmp.path().join("node.key");
    let file = tmp.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let file = file.to_str().unwrap();
    let refused: [(&[&str], &str); 4] = [
        (&["seed", file, "--chunk-size", "1"], "chunk size must be"),
        (&["sync", file, "peer:"], "is not a folder on this machine"),
        (&["cp", file, "peer:", "--dry-run"], "--dry-run has nothing"),
        (&["cp", file, "peer:", "--hash", "blake3:00"], ""),
    ];
    for (line, why) in refused {
        let output = mux(&key).args(line).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{line:?}: {said}");
        assert!(said.contains(why), "{line:?}: {said}");
    }
    assert!(!key.exists());
}

// Another machine through `cp` and `probe`: `peer:` offers, and a ticket is
// a place to copy from.

/// Offers `source` with `mux cp SOURCE peer:` from a new process, and
/// returns it with the ticket it wrote.
fn offer(key: &Path, source: &Path) -> (KillOnDrop, String) {
    ticket_from(mux(key).arg("cp").arg(source).arg("peer:"))
}

/// A command that has to do with the machines of `ticket`, and reaches
/// them at their addresses only.
fn with_ticket<const N: usize>(key: &Path, before: [&str; N], ticket: &str) -> Command {
    let mut command = mux(key);
    command
        .args(before)
        .arg(ticket)
        .args(["--no-relay", "--listen", "127.0.0.1:0"]);
    command
}

/// Checks the one line a copy writes on standard output: the path that was
/// written, and then `rest`. The path is the destination as it was typed
/// with the name after it, which on Windows can mix the two ways of writing
/// a path, so it is compared as a path and not as text.
fn assert_result(stdout: &[u8], path: &Path, rest: &str) {
    let line = String::from_utf8_lossy(stdout);
    let (written, said) = line.trim_end().split_once('\t').unwrap();
    assert_eq!(Path::new(written), path);
    assert_eq!(said, rest);
}

/// A small tree: two files of more than a chunk, one in a folder, and an
/// empty one.
fn small_tree(at: &Path) {
    std::fs::create_dir_all(at.join("nested")).unwrap();
    let data = payload();
    std::fs::write(at.join("a.bin"), &data[..1_500_000]).unwrap();
    std::fs::write(at.join("nested/b.bin"), &data[1_500_000..]).unwrap();
    std::fs::write(at.join("empty"), b"").unwrap();
}

#[test]
fn cp_commits_a_reordered_file_with_no_chunks_fetched() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sample");
    let chunk = 64 * 1024;
    let new: Vec<_> = (1..=5u8)
        .flat_map(|byte| std::iter::repeat_n(byte, chunk))
        .collect();
    std::fs::write(&path, &new).unwrap();
    let (_seeder, ticket) = seed(&tmp.path().join("sender.key"), &path);
    let out = tmp.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let mut old = new.clone();
    old.rotate_left(chunk);
    std::fs::write(out.join("sample"), old).unwrap();

    let copied = with_ticket(&tmp.path().join("receiver.key"), ["--json", "cp"], &ticket)
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        copied.status.success(),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    let lines: Vec<serde_json::Value> = String::from_utf8(copied.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines.iter().filter(|line| line["event"] == "file").count(),
        1
    );
    let done = lines.iter().find(|line| line["event"] == "done").unwrap();
    assert_eq!(done["fetched"], 0);
    assert_eq!(done["kept"], new.len());
    assert_eq!(std::fs::read(out.join("sample")).unwrap(), new);
}

#[test]
fn a_folder_is_offered_and_copied_between_machines_with_cp() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let (_offering, ticket) = offer(&tmp.path().join("offer.key"), &source);

    let key = tmp.path().join("copy.key");
    let out = tmp.path().join("out");
    let into = format!("{}/", out.display());
    let copy = || {
        with_ticket(&key, ["cp"], &ticket)
            .arg(&into)
            .output()
            .unwrap()
    };
    let copied = copy();
    let said = String::from_utf8_lossy(&copied.stderr).into_owned();
    assert!(copied.status.success(), "{said}");
    assert_eq!(files_under(&out.join("tree")), files_under(&source));
    // What was written, its size and how far it was checked, and nothing
    // else on standard output.
    assert_result(&copied.stdout, &out.join("tree"), "3000000\tverified");
    assert!(said.contains("from 1 machine"), "{said}");

    // Copied again, everything is there already.
    let again = copy();
    let said = String::from_utf8_lossy(&again.stderr).into_owned();
    assert!(again.status.success(), "{said}");
    assert!(said.contains("that was already there"), "{said}");
    assert!(!said.contains("fetched"), "{said}");
}

#[test]
fn a_copy_from_a_ticket_is_told_to_a_program_line_by_line() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let (_offering, ticket) = offer(&tmp.path().join("offer.key"), &source);

    let out = tmp.path().join("out");
    let into = format!("{}/", out.display());
    let copied = with_ticket(&tmp.path().join("copy.key"), ["--json", "cp"], &ticket)
        .arg(&into)
        .output()
        .unwrap();
    assert!(
        copied.status.success(),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    let lines: Vec<serde_json::Value> = String::from_utf8(copied.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let events: Vec<&str> = lines
        .iter()
        .map(|line| line["event"].as_str().unwrap())
        .collect();

    // It begins by saying what there is to copy, and ends with what was
    // done. In between, each file is named once as it gets its name: the
    // one with no bytes too, which needs nothing fetched.
    let (first, last) = (&lines[0], &lines[lines.len() - 1]);
    assert_eq!(first["event"], "start");
    assert_eq!(
        (&first["bytes"], &first["files"]),
        (&3_000_000.into(), &3.into())
    );
    assert_eq!(first["source"], ticket.as_str());
    assert_eq!(last["event"], "done");
    assert_eq!(last["checked"], "verified");
    assert_eq!(
        (&last["fetched"], &last["kept"]),
        (&3_000_000.into(), &0.into())
    );
    assert_eq!(Path::new(last["path"].as_str().unwrap()), out.join("tree"));
    let named: Vec<&str> = lines
        .iter()
        .filter(|line| line["event"] == "file")
        .map(|line| line["path"].as_str().unwrap())
        .collect();
    for file in ["a.bin", "empty", "nested/b.bin"] {
        let path = out.join("tree").join(file);
        let times = named.iter().filter(|&&named| Path::new(named) == path);
        assert_eq!(times.count(), 1, "{file} in {named:?}");
    }
    assert_eq!(named.len(), 3, "{named:?}");
    assert!(events.contains(&"progress"), "{events:?}");
    assert!(lines.iter().all(|line| line["v"] == 1));
}

#[test]
fn probe_says_what_a_ticket_names_and_who_holds_it() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let offer_key = tmp.path().join("offer.key");
    let (_offering, ticket) = offer(&offer_key, &source);
    let id = String::from_utf8(mux(&offer_key).arg("id").output().unwrap().stdout).unwrap();
    let id = id.trim();

    let key = tmp.path().join("probe.key");
    let probed = with_ticket(&key, ["probe"], &ticket).output().unwrap();
    let said = String::from_utf8(probed.stdout).unwrap();
    assert!(
        probed.status.success(),
        "{}",
        String::from_utf8_lossy(&probed.stderr)
    );
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(
        lines[..7],
        [
            "name     tree",
            "kind     folder",
            "size     3000000 bytes (2.86 MiB)",
            "files    3",
            "checked  verified, if it is copied",
            "parts    read several at once",
            "swarm    no: it is fetched from the machines the ticket names alone",
        ]
    );
    assert_eq!(lines[7], format!("holder   {}  all of it", &id[..8]));

    let probed = with_ticket(&key, ["--json", "probe"], &ticket)
        .output()
        .unwrap();
    let line: serde_json::Value =
        serde_json::from_str(String::from_utf8(probed.stdout).unwrap().trim()).unwrap();
    assert_eq!(line["event"], "probe");
    assert_eq!(
        (&line["name"], &line["kind"]),
        (&"tree".into(), &"folder".into())
    );
    assert_eq!(line["checked"], "verified");
    assert_eq!(line["swarm"], false);
    assert_eq!(
        line["holders"],
        serde_json::json!([{ "node": id, "bytes": 3_000_000 }])
    );
    // Looking copied nothing.
    assert!(!tmp.path().join("tree.mux-part").exists());
}

#[test]
fn a_dry_run_of_a_ticket_says_what_would_be_copied_and_a_new_name_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let (_offering, ticket) = offer(&tmp.path().join("offer.key"), &source);
    let key = tmp.path().join("copy.key");
    let out = tmp.path().join("out");
    let into = format!("{}/", out.display());

    let planned = with_ticket(&key, ["cp", "--dry-run"], &ticket)
        .arg(&into)
        .output()
        .unwrap();
    assert!(
        planned.status.success(),
        "{}",
        String::from_utf8_lossy(&planned.stderr)
    );
    assert_result(&planned.stdout, &out.join("tree"), "3000000\tverified");
    assert!(!out.exists(), "a dry run wrote something");

    // What a ticket names keeps its name. Nobody is asked: the command is
    // refused as it is typed, and this machine is given no key for it.
    let key = tmp.path().join("unused.key");
    let renamed = with_ticket(&key, ["cp"], &ticket)
        .arg(tmp.path().join("other-name"))
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&renamed.stderr).into_owned();
    assert_eq!(renamed.status.code(), Some(2), "{why}");
    assert!(why.contains("keeps its own name"), "{why}");
    assert!(!key.exists());
}

#[test]
fn only_what_is_on_this_machine_can_be_offered() {
    let tmp = tempfile::tempdir().unwrap();
    let key = tmp.path().join("node.key");
    let refused = mux(&key)
        .args(["cp", "https://example.org/file.bin", "peer:", "--no-relay"])
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert_eq!(refused.status.code(), Some(2), "{why}");
    if cfg!(feature = "web") {
        assert!(why.contains("cannot be offered to other machines"), "{why}");
    }
    // Refusing gave this machine no key.
    assert!(!key.exists());
}

#[test]
fn an_offer_is_told_to_a_program_as_a_line_with_its_ticket() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let mut offering = KillOnDrop(
        mux(&tmp.path().join("offer.key"))
            .args(["--json", "cp"])
            .arg(&source)
            .args(["peer:", "--no-relay", "--listen", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(offering.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let line: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!((&line["v"], &line["event"]), (&1.into(), &"offer".into()));
    assert_eq!(line["name"], "tree");
    assert_eq!(
        (&line["bytes"], &line["files"]),
        (&3_000_000.into(), &3.into())
    );

    // The ticket in it is one to copy from.
    let out = tmp.path().join("out");
    let copied = with_ticket(
        &tmp.path().join("copy.key"),
        ["cp"],
        line["ticket"].as_str().unwrap(),
    )
    .arg(format!("{}/", out.display()))
    .output()
    .unwrap();
    assert!(
        copied.status.success(),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    assert_eq!(files_under(&out.join("tree")), files_under(&source));
}

/// A second machine that copies what `ticket` names with `--seed`, at a
/// port of its own. Gives the process, where it listens, its node id, and
/// what it writes on standard output after the line for what it saved.
fn copy_and_go_on_offering(tmp: &Path, ticket: &str) -> (KillOnDrop, String, String, impl BufRead) {
    // A port for the second machine, so that a ticket can say where it is.
    let free = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let at = free.local_addr().unwrap().to_string();
    drop(free);
    let key = tmp.join("second.key");
    let id = String::from_utf8(mux(&key).arg("id").output().unwrap().stdout).unwrap();
    let second = tmp.join("second");
    let mut copying = KillOnDrop(
        mux(&key)
            .args(["cp", ticket])
            .arg(format!("{}/", second.display()))
            .args(["--seed", "--no-relay", "--listen", &at])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    // It says what it wrote once that is whole, and does not end.
    let mut said = BufReader::new(copying.0.stdout.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    assert!(line.trim_end().ends_with("\tverified"), "{line:?}");
    (copying, at, id.trim().to_owned(), said)
}

/// `ticket` with the machine `id` at `at` in place of the one it names.
fn naming(ticket: &str, id: &str, at: &str) -> String {
    let (before, after) = ticket.split_once("&peer=").unwrap();
    let rest = after
        .split_once('&')
        .map_or(String::new(), |(_, rest)| format!("&{rest}"));
    format!("{before}&peer={id}@{at}{rest}")
}

/// A machine that copied with `--seed` goes on offering what it copied,
/// under a ticket of its own: with the first offer gone, the next machine
/// copies from it alone. The ticket it was given opens nothing there.
#[test]
fn a_copy_that_goes_on_offering_serves_the_next_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let (offering, ticket) = offer(&tmp.path().join("offer.key"), &source);

    let (_copying, at, id, mut said) = copy_and_go_on_offering(tmp.path(), &ticket);
    let mut own = String::new();
    said.read_line(&mut own).unwrap();
    let own = own.trim();
    assert!(own.starts_with("mux://"), "{own:?}");
    assert!(own.contains(&id), "{own:?}");
    drop(offering);

    let third = tmp.path().join("third");
    let copied = with_ticket(&tmp.path().join("third.key"), ["cp"], own)
        .arg(format!("{}/", third.display()))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&copied.stderr).into_owned();
    assert!(copied.status.success(), "{said}");
    assert!(said.contains("from 1 machine"), "{said}");
    assert_eq!(files_under(&third.join("tree")), files_under(&source));

    // The first ticket, pointed at the second machine: its secret is that
    // of the first offer, and the second machine holds nothing under it.
    let passed_on = naming(&ticket, &id, &at);
    let fourth = tmp.path().join("fourth");
    let refused = with_ticket(&tmp.path().join("fourth.key"), ["cp"], &passed_on)
        .arg(format!("{}/", fourth.display()))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert_eq!(refused.status.code(), Some(3), "{said}");
    assert!(!fourth.join("tree").exists());
}

/// What a swarm's ticket names is passed on under that ticket: with the
/// first offer gone, the next machine copies from the second with it.
#[test]
fn a_copy_of_what_a_swarms_ticket_names_is_passed_on_under_that_ticket() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let key = tmp.path().join("offer.key");
    let (offering, ticket) =
        ticket_from(mux(&key).args(["cp", "--swarm"]).arg(&source).arg("peer:"));
    assert!(ticket.ends_with("&swarm=1"), "{ticket:?}");

    let (_copying, at, id, _said) = copy_and_go_on_offering(tmp.path(), &ticket);
    drop(offering);

    let from_the_second = naming(&ticket, &id, &at);
    assert!(from_the_second.ends_with("&swarm=1"), "{from_the_second:?}");
    let third = tmp.path().join("third");
    let copied = with_ticket(&tmp.path().join("third.key"), ["cp"], &from_the_second)
        .arg(format!("{}/", third.display()))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&copied.stderr).into_owned();
    assert!(copied.status.success(), "{said}");
    assert!(said.contains("from 1 machine"), "{said}");
    assert_eq!(files_under(&third.join("tree")), files_under(&source));
}

/// The last line a command wrote for a program, which says how it failed.
fn failure(stdout: &[u8]) -> serde_json::Value {
    let said = String::from_utf8_lossy(stdout);
    serde_json::from_str(said.lines().last().unwrap()).unwrap()
}

/// What is offered with `--to` is copied by the machines that are named.
/// Another machine that has the ticket is refused, and told what to do.
#[test]
fn an_offer_to_named_machines_refuses_every_other() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let named = tmp.path().join("named.key");
    let id = String::from_utf8(mux(&named).arg("id").output().unwrap().stdout).unwrap();
    let offering = mux(&tmp.path().join("offer.key"));
    let mut offering = offering;
    let (_offering, ticket) = ticket_from(
        offering
            .args(["cp", "--to", id.trim()])
            .arg(&source)
            .arg("peer:"),
    );

    let out = tmp.path().join("other");
    let refused = with_ticket(&tmp.path().join("other.key"), ["--json", "cp"], &ticket)
        .arg(format!("{}/", out.display()))
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert_eq!(refused.status.code(), Some(7), "{why}");
    assert!(why.contains("does not let this machine fetch it"), "{why}");
    assert!(why.contains("hint: ") && why.contains("--to"), "{why}");
    // What is said names the ticket and leaves its secret out.
    assert!(!why.contains("secret="), "{why}");
    let line = failure(&refused.stdout);
    assert_eq!(
        (&line["event"], &line["code"], &line["kind"]),
        (&"error".into(), &7.into(), &"refused".into())
    );
    assert!(!out.exists(), "a copy that was refused wrote something");

    let out = tmp.path().join("named");
    let copied = with_ticket(&named, ["cp"], &ticket)
        .arg(format!("{}/", out.display()))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&copied.stderr).into_owned();
    assert!(copied.status.success(), "{said}");
    assert_eq!(files_under(&out.join("tree")), files_under(&source));
}

/// What is offered with `--once` is for the first machine that asks: a
/// machine that comes after it is refused, and the offer ends by itself
/// when the first has all of it.
#[test]
fn an_offer_made_once_is_for_the_first_machine_that_asks() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let mut offering = mux(&tmp.path().join("offer.key"));
    let (offering, ticket) = ticket_from(offering.args(["seed", "--once"]).arg(&source));

    // The first machine asks what the ticket names, and copies nothing
    // yet. That is asking: the place is its own from now on.
    let first = tmp.path().join("first.key");
    let probed = with_ticket(&first, ["probe"], &ticket).output().unwrap();
    assert!(
        probed.status.success(),
        "{}",
        String::from_utf8_lossy(&probed.stderr)
    );

    let copy = |key: &Path, out: &str| {
        with_ticket(key, ["cp"], &ticket)
            .arg(format!("{}/", tmp.path().join(out).display()))
            .output()
            .unwrap()
    };
    let second = copy(&tmp.path().join("second.key"), "second");
    let why = String::from_utf8_lossy(&second.stderr).into_owned();
    assert_eq!(second.status.code(), Some(7), "{why}");
    assert!(!tmp.path().join("second").exists());

    // The first machine is still let in, and copies.
    let copied = copy(&first, "first");
    let said = String::from_utf8_lossy(&copied.stderr).into_owned();
    assert!(copied.status.success(), "{said}");
    assert_eq!(
        files_under(&tmp.path().join("first/tree")),
        files_under(&source)
    );
    // It has all of it, so the offer is over: nobody stops it.
    assert!(ended(offering).success());
}

/// Who may fetch is said of what is offered. A command that offers nothing,
/// or one that passes a swarm on, is refused as it is typed: it opens no
/// socket, and gives this machine no key.
#[test]
fn who_may_fetch_can_be_said_only_of_what_is_offered() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let key = tmp.path().join("unused.key");
    let out = format!("{}/", tmp.path().join("out").display());
    let id = "ab".repeat(32);
    let of_a_swarm = format!(
        "mux://{id}?secret={}&peer={id}@127.0.0.1:9&swarm=1",
        "5e".repeat(16)
    );
    let source = source.to_str().unwrap();
    let cases: [(&[&str], &str); 5] = [
        (&["cp", source, &out, "--once"], "offers nothing"),
        (&["cp", source, &out, "--swarm"], "offers nothing"),
        (&["cp", source, &out, "--to", &id], "offers nothing"),
        (
            &["cp", &of_a_swarm, &out, "--seed", "--once"],
            "every holder of that ticket",
        ),
        (
            &["cp", source, "peer:", "--swarm", "--to", &id],
            "cannot be used with",
        ),
    ];
    for (typed, why) in cases {
        let refused = mux(&key).args(typed).output().unwrap();
        let said = String::from_utf8_lossy(&refused.stderr).into_owned();
        assert_eq!(refused.status.code(), Some(2), "{typed:?}: {said}");
        assert!(said.contains(why), "{typed:?}: {said}");
    }
    assert!(!key.exists());
    assert!(!tmp.path().join("out").exists());
}

/// Runs a sync against the same live peer, and returns its JSON events.
fn sync_ticket(
    key: &Path,
    ticket: &str,
    to: &Path,
    flags: &[&str],
    exit: i32,
) -> Vec<serde_json::Value> {
    let output = with_ticket(key, ["--json", "sync"], ticket)
        .arg(to)
        .args(flags)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn ticket_sync_plans_then_pulls_only_the_missing_chunks_into_the_named_folder() {
    const CHUNK: usize = 64 * 1024;
    const INSERT: usize = 4096;
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("offered");
    let to = tmp.path().join("renamed");
    std::fs::create_dir_all(source.join("nested")).unwrap();
    std::fs::create_dir_all(source.join("empty-dir")).unwrap();
    let key = tmp.path().join("receiver.key");

    // The selected file starts after unselected chunks in the manifest.
    std::fs::write(source.join("a"), vec![17; CHUNK * 2]).unwrap();
    let old: Vec<_> = (1..=12u8)
        .flat_map(|n| std::iter::repeat_n(n, CHUNK))
        .collect();
    let mut new = old.clone();
    new.splice(CHUNK * 3..CHUNK * 3, std::iter::repeat_n(81, INSERT));
    std::fs::write(source.join("nested/b"), &new).unwrap();
    std::fs::write(source.join("z"), b"same bytes, older timestamp").unwrap();
    let (_seed, ticket) = seed(&tmp.path().join("sender.key"), &source);

    let plan = sync_ticket(&key, &ticket, &to, &["--dry-run"], 0);
    assert_eq!(plan.last().unwrap()["event"], "sync_plan");
    assert!(!to.exists());
    sync_ticket(&key, &ticket, &to, &[], 0);
    assert_eq!(files_under(&to), files_under(&source));
    assert!(to.join("empty-dir").is_dir());

    std::fs::write(to.join("nested/b"), &old).unwrap();
    let old_time = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    std::fs::OpenOptions::new()
        .write(true)
        .open(to.join("z"))
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    std::fs::write(to.join("extra"), b"local").unwrap();
    let before = files_under(&to);
    let plan = sync_ticket(&key, &ticket, &to, &["--dry-run", "--delete"], 0);
    let planned = plan.last().unwrap();
    assert_eq!(planned["replace"], 2);
    assert_eq!(planned["remove"], 1);
    assert_eq!(files_under(&to), before);

    let lines = sync_ticket(&key, &ticket, &to, &["--delete"], 0);
    let mut committed: Vec<_> = lines
        .iter()
        .filter(|line| line["event"] == "file")
        .map(|line| Path::new(line["path"].as_str().unwrap()).to_owned())
        .collect();
    committed.sort();
    assert_eq!(committed, [to.join("nested/b"), to.join("z")]);
    let done = lines.last().unwrap();
    assert_eq!(done["event"], "synced");
    assert_eq!(done["fetched"], CHUNK + INSERT);
    assert_eq!(
        done["kept"],
        new.len() - CHUNK - INSERT + b"same bytes, older timestamp".len()
    );
    let trash = Path::new(done["trash"].as_str().unwrap());
    assert_eq!(std::fs::read(trash.join("nested/b")).unwrap(), old);
    assert_eq!(std::fs::read(trash.join("extra")).unwrap(), b"local");
    assert_eq!(
        trash.join("z").metadata().unwrap().modified().unwrap(),
        old_time
    );
    let mut live = files_under(&to);
    live.retain(|name, _| !name.starts_with(".mux-trash/"));
    assert_eq!(live, files_under(&source));
    let again = sync_ticket(&key, &ticket, &to, &["--delete"], 0);
    assert_eq!(again.len(), 1, "{again:?}");
    assert_eq!(again[0]["bytes"], 0);
    assert_eq!(again[0]["fetched"], 0);
}

#[test]
fn ticket_sync_preserves_blocked_paths_and_stops_before_mass_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("source");
    let to = tmp.path().join("out");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("conflict"), b"snapshot").unwrap();
    std::fs::write(source.join("new"), b"from peer").unwrap();
    std::fs::create_dir_all(to.join("conflict")).unwrap();
    for name in ["conflict/mine", "one", "two", "three", "four"] {
        std::fs::write(to.join(name), name).unwrap();
    }
    let (_seed, ticket) = seed(&tmp.path().join("sender.key"), &source);
    let key = tmp.path().join("receiver.key");
    let before = files_under(&to);
    let refused = sync_ticket(&key, &ticket, &to, &["--delete"], 1);
    assert!(
        refused.last().unwrap()["message"]
            .as_str()
            .unwrap()
            .contains("--force")
    );
    assert_eq!(files_under(&to), before);
    assert!(!to.join(".mux-trash").exists());

    let blocked = sync_ticket(&key, &ticket, &to, &[], 1);
    let done = blocked
        .iter()
        .find(|event| event["event"] == "synced")
        .unwrap();
    assert_eq!(done["blocked"], 1);
    assert_eq!(done["fetched"], b"from peer".len());
    assert_eq!(
        std::fs::read(to.join("conflict/mine")).unwrap(),
        b"conflict/mine"
    );
    assert_eq!(std::fs::read(to.join("new")).unwrap(), b"from peer");
    sync_ticket(
        &key,
        &ticket,
        &to,
        &["--delete", "--force", "--no-trash"],
        0,
    );
    assert_eq!(files_under(&to), files_under(&source));
}

#[cfg(unix)]
#[test]
fn ticket_sync_preserves_files_when_the_destination_or_trash_is_a_link() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("offered");
    let to = tmp.path().join("chosen");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&to).unwrap();
    std::fs::write(to.join("mine"), b"local").unwrap();
    let (_seed, ticket) = seed(&tmp.path().join("sender.key"), &source);
    let key = tmp.path().join("receiver.key");
    let alias = tmp.path().join("alias");
    symlink(&to, &alias).unwrap();
    let alias = format!("{}/", alias.display());
    let flags = ["--delete", "--force"];
    sync_ticket(&key, &ticket, Path::new(&alias), &flags, 1);
    assert_eq!(std::fs::read(to.join("mine")).unwrap(), b"local");
    let outside = tmp.path().join("elsewhere");
    std::fs::create_dir(&outside).unwrap();
    symlink(&outside, to.join(".mux-trash")).unwrap();
    sync_ticket(&key, &ticket, &to, &flags, 1);
    assert_eq!(std::fs::read(to.join("mine")).unwrap(), b"local");
    assert_eq!(std::fs::read_dir(outside).unwrap().count(), 0);
}

/// Starts `mux send` for `source` on loopback, with no relay. Gives the
/// process, the four words it wrote on standard output, and what it told
/// a person to type on the other machine after `mux get`.
fn send(key: &Path, source: &Path) -> (KillOnDrop, String, Vec<String>) {
    let mut sender = KillOnDrop(
        mux(key)
            .arg("send")
            .arg(source)
            .args(["--no-relay", "--listen", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut words = String::new();
    BufReader::new(sender.0.stdout.take().unwrap())
        .read_line(&mut words)
        .unwrap();
    let words = words.trim().to_owned();
    assert_eq!(words.split('-').count(), 4, "{words:?}");
    // What follows `mux get` on the line that says what to run: the words,
    // and where this machine is, since nothing can look it up.
    let mut said = BufReader::new(sender.0.stderr.take().unwrap()).lines();
    let told = said
        .by_ref()
        .map(Result::unwrap)
        .find_map(|line| Some(line.split_once("mux get ")?.1.to_owned()))
        .expect("the sender did not say what to run");
    // What it says after that is read too, to its end: a command whose
    // reader has gone away fails when it next speaks.
    std::thread::spawn(move || said.for_each(drop));
    let typed: Vec<String> = told.split_whitespace().map(str::to_owned).collect();
    assert_eq!(typed[0], words);
    (sender, words, typed)
}

/// Waits for a command to end by itself, and gives how it ended.
fn ended(mut command: KillOnDrop) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = command.0.try_wait().unwrap() {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "the command did not end by itself"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `mux send` gives four words, `mux get` with them fetches into the
/// current folder, and both commands end by themselves. The machine that
/// sends is given no key for it: the words are its key.
#[test]
fn four_words_send_a_folder_and_both_commands_end_by_themselves() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let sender_key = tmp.path().join("sender.key");
    let (sender, _words, typed) = send(&sender_key, &source);

    let here = tmp.path().join("here");
    std::fs::create_dir(&here).unwrap();
    let got = mux(&tmp.path().join("receiver.key"))
        .arg("get")
        .args(&typed)
        .args(["--listen", "127.0.0.1:0"])
        .current_dir(&here)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&got.stderr).into_owned();
    assert!(got.status.success(), "{said}");
    assert!(
        String::from_utf8_lossy(&got.stdout)
            .trim_end()
            .ends_with("\tverified")
    );
    assert_eq!(files_under(&here.join("tree")), files_under(&source));

    assert!(ended(sender).success());
    assert!(!sender_key.exists(), "sending with words made a key");
}

/// Other words find nothing, and say so. The offer is still there for the
/// machine that has the right ones, typed as a person might type them.
#[test]
fn other_words_find_nothing_and_the_right_ones_are_read_however_they_are_typed() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let (sender, words, typed) = send(&tmp.path().join("sender.key"), &source);
    let get = |what: &str, out: &str| {
        mux(&tmp.path().join("receiver.key"))
            .args(["get", what])
            .arg(tmp.path().join(out))
            .args(&typed[1..])
            .args(["--listen", "127.0.0.1:0"])
            .output()
            .unwrap()
    };

    let wrong = get("zoo-zoo-zoo-zoo", "wrong");
    let why = String::from_utf8_lossy(&wrong.stderr).into_owned();
    assert_eq!(wrong.status.code(), Some(3), "{why}");
    assert!(why.contains("no machine answers to that code"), "{why}");
    assert!(!tmp.path().join("wrong").exists());

    // In capitals, with spaces, and each word by its first four letters.
    let loosely: Vec<String> = words
        .split('-')
        .map(|word| word.chars().take(4).collect::<String>().to_uppercase())
        .collect();
    let right = get(&loosely.join(" "), "right");
    assert!(
        right.status.success(),
        "{}",
        String::from_utf8_lossy(&right.stderr)
    );
    assert_eq!(
        files_under(&tmp.path().join("right/tree")),
        files_under(&source)
    );
    assert!(ended(sender).success());
}

/// `send --ticket` is the offer that runs until it is stopped, and the
/// flags that say who may fetch go with it and not with the four words.
#[test]
fn send_gives_a_ticket_when_it_is_asked_for_one() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("tree");
    small_tree(&source);
    let key = tmp.path().join("offer.key");
    let mut offering = mux(&key);
    let (_offering, ticket) =
        ticket_from(offering.args(["send", "--ticket", "--swarm"]).arg(&source));
    assert!(ticket.ends_with("&swarm=1"), "{ticket:?}");

    // `get` puts what a ticket names in the folder that is named.
    let out = tmp.path().join("out");
    let got = with_ticket(&tmp.path().join("get.key"), ["get"], &ticket)
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        got.status.success(),
        "{}",
        String::from_utf8_lossy(&got.stderr)
    );
    assert_eq!(files_under(&out.join("tree")), files_under(&source));

    let unused = tmp.path().join("unused.key");
    let refused = mux(&unused)
        .arg("send")
        .arg(&source)
        .arg("--once")
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert_eq!(refused.status.code(), Some(2), "{why}");
    assert!(why.contains("go with --ticket"), "{why}");
    assert!(!unused.exists());
}

#[test]
fn local_two_way_sync_uses_content_even_if_size_and_time_are_identical() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    for folder in ["a", "b"] {
        std::fs::create_dir(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("file"), b"one").unwrap();
    }
    let sync = |from: &str, to: &str| {
        mux(&key)
            .current_dir(root)
            .env("MUX_STAGING", root.join("stage"))
            .args(["sync", "--two-way", from, to])
            .output()
            .unwrap()
    };
    let first = sync("a", "b");
    assert!(first.status.success(), "{first:?}");
    let time = std::fs::metadata(root.join("b/file"))
        .unwrap()
        .modified()
        .unwrap();
    std::fs::write(root.join("a/file"), b"two").unwrap();
    std::fs::File::options()
        .write(true)
        .open(root.join("a/file"))
        .unwrap()
        .set_modified(time)
        .unwrap();
    let updated = sync("a", "b");
    assert!(updated.status.success(), "{updated:?}");
    assert_eq!(std::fs::read(root.join("b/file")).unwrap(), b"two");
    assert!(!key.exists());
    std::fs::create_dir(root.join("a/inside")).unwrap();
    assert!(!sync("a", "a/inside").status.success());
    assert!(!sync("a/inside", "a").status.success());
    std::fs::create_dir(root.join("a/clash")).unwrap();
    std::fs::write(root.join("b/clash"), b"safe").unwrap();
    assert!(!sync("a", "b").status.success());
    assert_eq!(std::fs::read(root.join("b/clash")).unwrap(), b"safe");
}

#[test]
fn two_way_sync_keeps_the_state_directory_out_of_both_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for folder in ["left", "stage/pairs"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    std::fs::write(root.join("left/unsent"), b"keep here").unwrap();
    let run = |to: &str| {
        mux(&root.join("no-key"))
            .current_dir(root)
            .env("MUX_STAGING", root.join("stage"))
            .args(["sync", "left", to, "--two-way"])
            .output()
            .unwrap()
    };
    let refused = run("stage/pairs");
    assert!(!refused.status.success(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("MUX_STAGING"));
    assert_eq!(
        std::fs::read_dir(root.join("stage/pairs")).unwrap().count(),
        0
    );
    #[cfg(unix)]
    {
        std::fs::rename(root.join("stage/pairs"), root.join("right")).unwrap();
        std::os::unix::fs::symlink(root.join("right"), root.join("stage/pairs")).unwrap();
        let linked = run("right");
        assert!(!linked.status.success(), "{linked:?}");
        assert_eq!(std::fs::read_dir(root.join("right")).unwrap().count(), 0);
    }
}

#[test]
fn failed_second_direction_preserves_the_last_common_digests_for_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for folder in ["a", "b"] {
        std::fs::create_dir(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("file"), b"old").unwrap();
    }
    let sync = |flags: &[&str]| {
        mux(&root.join("no-key"))
            .current_dir(root)
            .env("MUX_STAGING", root.join("stage"))
            .args(["sync", "a", "b", "--two-way"])
            .args(flags)
            .output()
            .unwrap()
    };
    assert_eq!(
        sync(&["--delete", "--delete-excluded"]).status.code(),
        Some(2)
    );
    let bad_conflict = mux(&root.join("no-key"))
        .current_dir(root)
        .args(["sync", "a", "b", "--conflict", "newer"])
        .output()
        .unwrap();
    assert_eq!(bad_conflict.status.code(), Some(2));
    assert!(!root.join("stage").exists());
    let first = sync(&[]);
    assert!(first.status.success(), "{first:?}");
    let state = std::fs::read_dir(root.join("stage/pairs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let baseline = std::fs::read(&state).unwrap();
    std::fs::write(root.join("a/only"), b"send").unwrap();
    std::fs::write(root.join("b/file"), b"edit").unwrap();
    // Block the backup needed only by the second direction.
    std::fs::write(root.join("a/.mux-trash"), b"occupied").unwrap();
    let failed = sync(&[]);
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(std::fs::read(root.join("b/only")).unwrap(), b"send");
    assert_eq!(std::fs::read(root.join("a/file")).unwrap(), b"old");
    assert_eq!(std::fs::read(&state).unwrap(), baseline);
    std::fs::remove_file(root.join("a/.mux-trash")).unwrap();
    let retry = sync(&[]);
    assert!(retry.status.success(), "{retry:?}");
    assert_eq!(std::fs::read(root.join("a/file")).unwrap(), b"edit");
    assert_ne!(std::fs::read(&state).unwrap(), baseline);
    let again = sync(&[]);
    assert!(again.status.success(), "{again:?}");
    assert!(again.stdout.is_empty(), "{again:?}");
}

#[test]
fn filters_leave_excluded_content_out_of_each_offered_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("tree");
    std::fs::create_dir_all(tree.join("cache")).unwrap();
    std::fs::write(tree.join("keep"), b"yes").unwrap();
    std::fs::write(tree.join("cache/keep"), b"private").unwrap();
    std::fs::write(tree.join("scratch.tmp"), b"excluded").unwrap();
    for cmd in ["cp", "seed", "send"] {
        let mut command = mux(&tmp.path().join("sender.key"));
        command.arg(cmd).arg(&tree);
        match cmd {
            "cp" => {
                command.arg("peer:");
            }
            "send" => {
                command.arg("--ticket");
            }
            _ => {}
        }
        let (sender, ticket) =
            ticket_from(command.args(["--once", "--exclude", "cache/", "--exclude", "*.tmp"]));
        let out = tmp.path().join(cmd);
        let received = get(&tmp.path().join("reader.key"), &ticket, &out)
            .output()
            .unwrap();
        assert!(received.status.success());
        assert!(ended(sender).success());
        assert_eq!(
            files_under(&out),
            BTreeMap::from([("tree/keep".into(), b"yes".to_vec())])
        );
        assert!(!out.join("tree/cache").exists());
    }
}

#[test]
fn two_way_delete_propagates_removals_with_trash_and_mass_delete_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    for folder in ["a", "b"] {
        std::fs::create_dir(root.join(folder)).unwrap();
        for (name, body) in [("f1", "1"), ("f2", "2"), ("f3", "3"), ("f4", "4")] {
            std::fs::write(root.join(folder).join(name), body).unwrap();
        }
    }
    let run = |flags: &[&str]| {
        mux(&key)
            .current_dir(root)
            .env("MUX_STAGING", root.join("stage"))
            .args(["sync", "a", "b", "--two-way"])
            .args(flags)
            .output()
            .unwrap()
    };
    assert!(run(&[]).status.success());

    // Delete f1 in a, delete f2 in b, edit f3 in a, add f5 in b.
    std::fs::remove_file(root.join("a/f1")).unwrap();
    std::fs::remove_file(root.join("b/f2")).unwrap();
    std::fs::write(root.join("a/f3"), "3-edited").unwrap();
    std::fs::write(root.join("b/f5"), "5").unwrap();

    // Dry run reports removals without changing either folder.
    let dry = run(&["--delete", "--dry-run"]);
    assert!(dry.status.success(), "{dry:?}");
    assert!(root.join("b/f1").exists());
    assert!(root.join("a/f2").exists());
    assert!(!root.join("a/f5").exists());

    // Real run propagates deletions to trash and merges the edits.
    let done = run(&["--delete"]);
    assert!(done.status.success(), "{done:?}");
    assert!(!root.join("b/f1").exists());
    assert!(!root.join("a/f2").exists());
    assert_eq!(std::fs::read(root.join("b/f3")).unwrap(), b"3-edited");
    assert_eq!(std::fs::read(root.join("a/f5")).unwrap(), b"5");
    assert!(root.join("b/.mux-trash").is_dir());
    assert!(root.join("a/.mux-trash").is_dir());

    // Second run is idempotent.
    let again = run(&["--delete"]);
    assert!(again.status.success(), "{again:?}");
    assert!(again.stdout.is_empty(), "{again:?}");

    // Deleting more than half of a folder stops before either folder changes.
    for name in ["f3", "f4", "f5"] {
        std::fs::remove_file(root.join("a").join(name)).unwrap();
    }
    std::fs::write(root.join("b/extra"), "unsent").unwrap();
    let stopped = run(&["--delete"]);
    assert!(!stopped.status.success());
    assert!(String::from_utf8_lossy(&stopped.stderr).contains("--force"));
    assert!(root.join("b/f3").exists());
    assert!(!root.join("a/extra").exists());

    // With --force --no-trash, deletions proceed and b/extra still syncs to a.
    let forced = run(&["--delete", "--force", "--no-trash"]);
    assert!(forced.status.success(), "{forced:?}");
    for name in ["f3", "f4", "f5"] {
        assert!(!root.join("b").join(name).exists());
    }
    assert_eq!(std::fs::read(root.join("a/extra")).unwrap(), b"unsent");
}

#[test]
fn two_way_conflict_policies_resolve_edits_and_delete_vs_edit() {
    use std::time::{Duration, UNIX_EPOCH};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    for folder in ["a", "b"] {
        std::fs::create_dir_all(root.join(folder).join("sub")).unwrap();
        std::fs::write(root.join(folder).join("sub/notes.txt"), "base").unwrap();
    }
    let run = |left: &str, right: &str, flags: &[&str]| {
        mux(&key)
            .current_dir(root)
            .env("MUX_STAGING", root.join("stage"))
            .args(["sync", left, right, "--two-way"])
            .args(flags)
            .output()
            .unwrap()
    };
    let set_time = |path: &std::path::Path, secs: u64| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    };
    assert!(run("a", "b", &[]).status.success());

    // Equal mtime: newer stops rather than guessing; larger picks the longer file.
    std::fs::write(root.join("a/sub/notes.txt"), "short").unwrap();
    std::fs::write(root.join("b/sub/notes.txt"), "much-longer").unwrap();
    set_time(&root.join("a/sub/notes.txt"), 1_700_000_000);
    set_time(&root.join("b/sub/notes.txt"), 1_700_000_000);
    assert!(!run("a", "b", &["--conflict", "newer"]).status.success());
    let larger = run("a", "b", &["--conflict", "larger"]);
    assert!(larger.status.success(), "{larger:?}");
    assert_eq!(
        std::fs::read(root.join("a/sub/notes.txt")).unwrap(),
        b"much-longer"
    );

    // Strictly newer wins under --conflict newer.
    std::fs::write(root.join("a/sub/notes.txt"), "newer-a").unwrap();
    std::fs::write(root.join("b/sub/notes.txt"), "older-b").unwrap();
    set_time(&root.join("a/sub/notes.txt"), 1_700_000_200);
    set_time(&root.join("b/sub/notes.txt"), 1_700_000_100);
    let newer = run("a", "b", &["--conflict", "newer"]);
    assert!(newer.status.success(), "{newer:?}");
    assert_eq!(
        std::fs::read(root.join("b/sub/notes.txt")).unwrap(),
        b"newer-a"
    );

    // Keep-both writes both versions symmetrically on both folders.
    std::fs::write(root.join("a/sub/notes.txt"), "version-a").unwrap();
    std::fs::write(root.join("b/sub/notes.txt"), "version-b").unwrap();
    set_time(&root.join("a/sub/notes.txt"), 1_700_000_300);
    set_time(&root.join("b/sub/notes.txt"), 1_700_000_400);
    let dry = run("b", "a", &["--conflict", "keep-both", "--dry-run"]);
    assert!(dry.status.success(), "{dry:?}");
    assert_eq!(
        std::fs::read(root.join("a/sub/notes.txt")).unwrap(),
        b"version-a"
    );
    let kept = run("b", "a", &["--conflict", "keep-both"]);
    assert!(kept.status.success(), "{kept:?}");
    assert_eq!(
        std::fs::read(root.join("a/sub/notes.txt")).unwrap(),
        b"version-b"
    );
    assert_eq!(
        std::fs::read(root.join("b/sub/notes.txt")).unwrap(),
        b"version-b"
    );
    let mut a_entries: Vec<String> = std::fs::read_dir(root.join("a/sub"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    let mut b_entries: Vec<String> = std::fs::read_dir(root.join("b/sub"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    a_entries.sort();
    b_entries.sort();
    assert_eq!(a_entries, b_entries);
    assert_eq!(a_entries.len(), 2);
    let conflict_file = a_entries
        .iter()
        .find(|n| {
            n.starts_with("notes.conflict-")
                && std::path::Path::new(n)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
        })
        .unwrap();
    assert_eq!(
        std::fs::read(root.join("a/sub").join(conflict_file)).unwrap(),
        b"version-a"
    );
    assert_eq!(
        std::fs::read(root.join("b/sub").join(conflict_file)).unwrap(),
        b"version-a"
    );
    let idempotent = run("a", "b", &["--conflict", "keep-both"]);
    assert!(idempotent.status.success(), "{idempotent:?}");
    assert!(idempotent.stdout.is_empty(), "{idempotent:?}");
}

#[test]
fn two_way_delete_vs_edit_respects_conflict_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    for folder in ["a", "b"] {
        std::fs::create_dir_all(root.join(folder).join("sub")).unwrap();
        std::fs::write(root.join(folder).join("sub/notes.txt"), "base").unwrap();
        std::fs::write(root.join(folder).join("sub/stay.txt"), "stay").unwrap();
    }
    let run = |flags: &[&str]| {
        mux(&key)
            .current_dir(root)
            .env("MUX_STAGING", root.join("stage"))
            .args(["sync", "a", "b", "--two-way"])
            .args(flags)
            .output()
            .unwrap()
    };
    assert!(run(&[]).status.success());

    // Delete-vs-edit conflicts on stop, keeps edit on keep-both, deletes on explicit side win.
    std::fs::remove_file(root.join("a/sub/notes.txt")).unwrap();
    std::fs::write(root.join("b/sub/notes.txt"), "edited-after-delete").unwrap();
    assert!(!run(&["--delete"]).status.success());
    let preserved = run(&["--delete", "--conflict", "keep-both"]);
    assert!(preserved.status.success(), "{preserved:?}");
    assert_eq!(
        std::fs::read(root.join("a/sub/notes.txt")).unwrap(),
        b"edited-after-delete"
    );
    std::fs::remove_file(root.join("a/sub/notes.txt")).unwrap();
    std::fs::write(root.join("b/sub/notes.txt"), "deleted-by-left").unwrap();
    let left_wins = run(&["--delete", "--conflict", "left"]);
    assert!(left_wins.status.success(), "{left_wins:?}");
    assert!(!root.join("b/sub/notes.txt").exists());
}

#[test]
fn two_way_delete_keeps_excluded_files_and_their_baseline() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    for folder in ["a", "b"] {
        std::fs::create_dir_all(root.join(folder).join("cache")).unwrap();
        std::fs::write(root.join(folder).join("cache/keep"), "cached").unwrap();
        std::fs::write(root.join(folder).join("one"), "1").unwrap();
        std::fs::write(root.join(folder).join("two"), "2").unwrap();
    }
    let run = |flags: &[&str]| {
        mux(&key)
            .current_dir(root)
            .env("MUX_STAGING", root.join("stage"))
            .args(["sync", "a", "b", "--two-way"])
            .args(flags)
            .output()
            .unwrap()
    };
    assert!(run(&[]).status.success());
    std::fs::remove_file(root.join("a/one")).unwrap();
    std::fs::remove_file(root.join("a/cache/keep")).unwrap();
    let filtered = run(&["--delete", "--exclude", "cache/"]);
    assert!(filtered.status.success(), "{filtered:?}");
    assert!(!root.join("b/one").exists());
    assert_eq!(std::fs::read(root.join("b/cache/keep")).unwrap(), b"cached");
    // Unfiltered later run still knows cache/keep was in baseline and deletes it from b.
    let later = run(&["--delete"]);
    assert!(later.status.success(), "{later:?}");
    assert!(!root.join("b/cache/keep").exists());
}

fn set_mtime(path: &std::path::Path, seconds: u64) {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

#[test]
fn sync_and_cp_support_checksum_size_only_update_and_ignore_existing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    let (src, dst) = (root.join("src"), root.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();

    // Same size & identical mtime, different bytes -> default skips, --checksum replaces.
    std::fs::write(src.join("same_meta.txt"), b"AAAA").unwrap();
    std::fs::write(dst.join("same_meta.txt"), b"BBBB").unwrap();
    set_mtime(&src.join("same_meta.txt"), 1_700_000_100);
    set_mtime(&dst.join("same_meta.txt"), 1_700_000_100);

    // Same content, different mtime -> --checksum keeps without replacing.
    std::fs::write(src.join("same_bytes.txt"), b"SAME").unwrap();
    std::fs::write(dst.join("same_bytes.txt"), b"SAME").unwrap();
    set_mtime(&src.join("same_bytes.txt"), 1_700_000_100);
    set_mtime(&dst.join("same_bytes.txt"), 1_700_000_200);

    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();

    // check --size-only sees both files as matching sizes; default check sees same_meta differ.
    assert!(
        run(&["check", "--size-only", "src", "dst"])
            .status
            .success()
    );
    assert!(!run(&["check", "src", "dst"]).status.success());

    // sync --size-only keeps both files without overwriting.
    let size_sync = run(&["sync", "--size-only", "src", "dst"]);
    assert!(size_sync.status.success(), "{size_sync:?}");
    assert_eq!(std::fs::read(dst.join("same_meta.txt")).unwrap(), b"BBBB");

    // sync --checksum replaces same_meta.txt despite equal size+mtime, and keeps same_bytes.txt.
    let chk_sync = run(&["sync", "-c", "--no-trash", "src", "dst"]);
    assert!(chk_sync.status.success(), "{chk_sync:?}");
    let out = String::from_utf8_lossy(&chk_sync.stdout);
    assert!(out.contains("replace\tsame_meta.txt"), "{out}");
    assert!(!out.contains("same_bytes.txt"), "{out}");
    assert_eq!(std::fs::read(dst.join("same_meta.txt")).unwrap(), b"AAAA");

    // --update skips a strictly newer destination even with different size, replaces older one.
    std::fs::write(src.join("newer_dst.txt"), b"old-src").unwrap();
    std::fs::write(dst.join("newer_dst.txt"), b"newer-destination").unwrap();
    set_mtime(&src.join("newer_dst.txt"), 1_700_000_100);
    set_mtime(&dst.join("newer_dst.txt"), 1_700_000_500);
    let upd = run(&["sync", "-u", "--no-trash", "src", "dst"]);
    assert!(upd.status.success(), "{upd:?}");
    assert_eq!(
        std::fs::read(dst.join("newer_dst.txt")).unwrap(),
        b"newer-destination"
    );

    // --ignore-existing skips existing files (even older & smaller) and copies new files.
    std::fs::write(src.join("existing.txt"), b"brand-new-long-content").unwrap();
    std::fs::write(dst.join("existing.txt"), b"old").unwrap();
    std::fs::write(src.join("fresh.txt"), b"hello").unwrap();
    set_mtime(&src.join("existing.txt"), 1_700_000_900);
    set_mtime(&dst.join("existing.txt"), 1_700_000_100);
    let ign = run(&["sync", "--ignore-existing", "--no-trash", "src", "dst"]);
    assert!(ign.status.success(), "{ign:?}");
    assert_eq!(std::fs::read(dst.join("existing.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read(dst.join("fresh.txt")).unwrap(), b"hello");

    // Invalid flag combinations exit with code 2 (misuse).
    for bad in [
        &["sync", "--checksum", "--size-only", "src", "dst"][..],
        &["sync", "--two-way", "--size-only", "src", "dst"][..],
        &["sync", "--two-way", "--update", "src", "dst"][..],
        &["sync", "--two-way", "--ignore-existing", "src", "dst"][..],
        &["cp", "--checksum", "src", "peer:"][..],
    ] {
        let failed = run(bad);
        assert_eq!(failed.status.code(), Some(2), "{bad:?}: {failed:?}");
    }
}

#[test]
fn cp_honors_checksum_size_only_update_and_ignore_existing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();

    // Same size & mtime, different bytes: default cp skips, cp -c replaces.
    std::fs::write(root.join("a.bin"), b"1111").unwrap();
    std::fs::write(root.join("b.bin"), b"2222").unwrap();
    set_mtime(&root.join("a.bin"), 1_700_000_100);
    set_mtime(&root.join("b.bin"), 1_700_000_100);
    assert!(run(&["cp", "a.bin", "b.bin"]).status.success());
    assert_eq!(std::fs::read(root.join("b.bin")).unwrap(), b"2222");
    assert!(run(&["cp", "-c", "a.bin", "b.bin"]).status.success());
    assert_eq!(std::fs::read(root.join("b.bin")).unwrap(), b"1111");

    // --size-only keeps matching size despite newer source mtime.
    std::fs::write(root.join("a.bin"), b"3333").unwrap();
    set_mtime(&root.join("a.bin"), 1_700_000_500);
    assert!(
        run(&["cp", "--size-only", "a.bin", "b.bin"])
            .status
            .success()
    );
    assert_eq!(std::fs::read(root.join("b.bin")).unwrap(), b"1111");

    // --update keeps strictly newer destination even with different size.
    std::fs::write(root.join("b.bin"), b"kept-newer").unwrap();
    set_mtime(&root.join("b.bin"), 1_700_000_900);
    assert!(run(&["cp", "-u", "a.bin", "b.bin"]).status.success());
    assert_eq!(std::fs::read(root.join("b.bin")).unwrap(), b"kept-newer");

    // --ignore-existing keeps older smaller destination.
    set_mtime(&root.join("b.bin"), 1_700_000_050);
    assert!(
        run(&["cp", "--ignore-existing", "a.bin", "b.bin"])
            .status
            .success()
    );
    assert_eq!(std::fs::read(root.join("b.bin")).unwrap(), b"kept-newer");
}

#[test]
fn filtered_inspection_du_and_tree_commands_work() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    std::fs::create_dir_all(root.join("proj/src/deep")).unwrap();
    std::fs::write(root.join("proj/readme.md"), b"12345").unwrap();
    std::fs::write(root.join("proj/src/main.rs"), b"1234567890").unwrap();
    std::fs::write(root.join("proj/src/deep/skip.tmp"), b"xxx").unwrap();
    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();

    // ls --max-depth 1 lists only immediate children.
    let ls1 = run(&["ls", "proj", "--max-depth", "1"]);
    assert!(ls1.status.success(), "{ls1:?}");
    let out = String::from_utf8_lossy(&ls1.stdout);
    assert!(out.contains("readme.md") && out.contains("src"), "{out}");
    assert!(!out.contains("main.rs"), "{out}");

    // Whatever the depth, the same is shown as of the whole.
    let whole = String::from_utf8(run(&["ls", "proj"]).stdout).unwrap();
    for depth in 0..5 {
        let listed = run(&["ls", "proj", "--max-depth", &depth.to_string()]);
        assert!(listed.status.success(), "{listed:?}");
        let expected = whole.lines().filter(|line| {
            let path = line.rsplit('\t').next().unwrap();
            path.split('/').count() <= depth
        });
        let listed = String::from_utf8(listed.stdout).unwrap();
        assert_eq!(
            listed.lines().collect::<Vec<_>>(),
            expected.collect::<Vec<_>>()
        );
    }

    // What lies too deep is not even looked at: a link that leads in a
    // circle, where links are followed.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("..", root.join("proj/src/deep/up")).unwrap();
        let shown = |command: &str, depth: &str| {
            let shown = run(&[command, "proj", "-L", "--max-depth", depth]);
            shown.status.success()
        };
        for command in ["ls", "tree"] {
            assert!(shown(command, "2"));
            assert!(!shown(command, "4"));
        }
        std::fs::remove_file(root.join("proj/src/deep/up")).unwrap();
    }

    // du --exclude *.tmp --json counts only non-tmp files.
    let du = run(&["du", "proj", "--exclude", "*.tmp", "--json"]);
    assert!(du.status.success(), "{du:?}");
    let size: serde_json::Value = serde_json::from_slice(&du.stdout).unwrap();
    assert_eq!(size["event"], "size");
    assert_eq!(size["bytes"], 15);
    assert_eq!(size["files"], 2);

    // tree renders box-drawing characters and honors --max-depth and filters.
    let tree = run(&["tree", "proj", "--exclude", "*.tmp"]);
    assert!(tree.status.success(), "{tree:?}");
    let tree_out = String::from_utf8_lossy(&tree.stdout);
    assert!(tree_out.contains("├── readme.md"), "{tree_out}");
    assert!(
        tree_out.contains("└── main.rs") || tree_out.contains("├── main.rs"),
        "{tree_out}"
    );
    assert!(!tree_out.contains("skip.tmp"), "{tree_out}");

    // hash and check both honor filter flags.
    let hashed = run(&["hash", "proj", "--exclude", "*.tmp"]);
    assert!(hashed.status.success(), "{hashed:?}");
    let h_out = String::from_utf8_lossy(&hashed.stdout);
    assert!(
        !h_out.contains("skip.tmp") && h_out.contains("main.rs"),
        "{h_out}"
    );
    std::fs::create_dir_all(root.join("copy/src/deep")).unwrap();
    std::fs::write(root.join("copy/readme.md"), b"12345").unwrap();
    std::fs::write(root.join("copy/src/main.rs"), b"1234567890").unwrap();
    std::fs::write(root.join("copy/src/deep/skip.tmp"), b"DIFFERENT").unwrap();
    assert!(!run(&["check", "proj", "copy"]).status.success());
    assert!(
        run(&["check", "proj", "copy", "--exclude", "*.tmp"])
            .status
            .success()
    );
}

#[test]
fn mkdir_rmdir_touch_rm_and_mv_manage_local_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();

    // mkdir creates nested directories; touch creates and updates mtime without truncating.
    assert!(run(&["mkdir", "a/b/c", "--json"]).status.success());
    #[cfg(unix)]
    {
        // A link to a folder is that folder, and one to nothing is in the way.
        std::os::unix::fs::symlink("a", root.join("way")).unwrap();
        std::os::unix::fs::symlink("gone", root.join("lost")).unwrap();
        assert!(run(&["mkdir", "way"]).status.success());
        assert!(!run(&["mkdir", "lost"]).status.success());
        assert!(!root.join("gone").exists());
    }
    assert!(root.join("a/b/c").is_dir());
    assert!(run(&["touch", "a/b/c/file.txt"]).status.success());
    assert_eq!(std::fs::read(root.join("a/b/c/file.txt")).unwrap(), b"");
    std::fs::write(root.join("a/b/c/file.txt"), b"keep-me").unwrap();
    set_mtime(&root.join("a/b/c/file.txt"), 1_700_000_101);
    assert!(run(&["touch", "a/b/c/file.txt"]).status.success());
    assert_eq!(
        std::fs::read(root.join("a/b/c/file.txt")).unwrap(),
        b"keep-me"
    );
    assert!(
        std::fs::metadata(root.join("a/b/c/file.txt"))
            .unwrap()
            .modified()
            .unwrap()
            > std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_501)
    );

    // rmdir refuses non-empty dir; rm refuses dir without -r.
    assert!(!run(&["rmdir", "a/b/c"]).status.success());
    assert_eq!(run(&["rm", "a/b/c"]).status.code(), Some(2));

    // rm --dry-run deletes nothing; rm -r --exclude keeps excluded file and parent dirs.
    std::fs::write(root.join("a/b/c/drop.log"), b"bye").unwrap();
    assert!(run(&["rm", "-r", "a", "--dry-run"]).status.success());
    assert!(root.join("a/b/c/drop.log").exists());
    let pruned = run(&["rm", "-r", "a", "--exclude", "*.txt"]);
    assert!(pruned.status.success(), "{pruned:?}");
    assert!(!root.join("a/b/c/drop.log").exists());
    assert_eq!(
        std::fs::read(root.join("a/b/c/file.txt")).unwrap(),
        b"keep-me"
    );

    // mv renames and moves files and folders; refuses moving a folder into itself.
    assert_eq!(run(&["mv", "a", "a/sub/"]).status.code(), Some(2));
    let moved = run(&["mv", "a/b/c/file.txt", "renamed.txt", "--json"]);
    assert!(moved.status.success(), "{moved:?}");
    let ev: serde_json::Value = serde_json::from_slice(&moved.stdout).unwrap();
    assert_eq!(ev["event"], "moved");
    assert!(!root.join("a/b/c/file.txt").exists());
    assert_eq!(std::fs::read(root.join("renamed.txt")).unwrap(), b"keep-me");

    // Now a/b/c is empty so rmdir removes it, and rm -r removes remaining a/.
    assert!(run(&["rmdir", "a/b/c"]).status.success());
    assert!(run(&["rm", "-r", "a"]).status.success());
    assert!(!root.join("a").exists());
}

/// What no copy can hold, and what syncs took away, is removed with the rest
/// of a folder. What a link leads to is not.
#[cfg(unix)]
#[test]
fn rm_leaves_nothing_of_a_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();
    let fill = || {
        std::fs::create_dir_all(root.join("full/sub")).unwrap();
        std::fs::create_dir_all(root.join("full/.mux-trash/1.0/sub")).unwrap();
        for file in ["sub/file", "sub/late.mux-part", ".mux-trash/1.0/sub/old"] {
            std::fs::write(root.join("full").join(file), b"x").unwrap();
        }
        for (target, link) in [("../outside", "out"), ("sub", "in"), ("gone", "sub/lost")] {
            std::os::unix::fs::symlink(target, root.join("full").join(link)).unwrap();
        }
        std::os::unix::net::UnixListener::bind(root.join("full/sub/socket")).unwrap();
    };
    std::fs::create_dir(root.join("outside")).unwrap();
    std::fs::write(root.join("outside/file"), b"keep").unwrap();
    fill();

    let planned = run(&["rm", "-r", "full", "--dry-run"]);
    assert!(root.join("full/sub/socket").exists());
    let removed = run(&["rm", "-r", "full"]);
    assert!(removed.status.success(), "{removed:?}");
    assert_eq!(removed.stdout, planned.stdout);
    let told = String::from_utf8(removed.stdout).unwrap();
    assert_eq!(told.lines().count(), 12, "{told}");
    assert!(root.join("full").symlink_metadata().is_err());
    assert_eq!(std::fs::read(root.join("outside/file")).unwrap(), b"keep");

    fill();
    let rules = ["--exclude", "out", "--exclude", "*.mux-part"];
    let some = run(&[&["rm", "-r", "full"], &rules[..]].concat());
    assert!(some.status.success(), "{some:?}");
    let mut left = Vec::new();
    for folder in ["full", "full/sub"] {
        for item in std::fs::read_dir(root.join(folder)).unwrap() {
            left.push(item.unwrap().file_name().into_string().unwrap());
        }
    }
    left.sort();
    assert_eq!(left, ["late.mux-part", "out", "sub"]);
}

#[test]
fn size_age_and_file_lists_narrow_a_local_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();

    // Set up files with different sizes and ages.
    std::fs::create_dir_all(root.join("src/sub")).unwrap();
    std::fs::write(root.join("src/tiny.txt"), b"hi").unwrap();
    std::fs::write(root.join("src/mid.txt"), vec![b'a'; 2048]).unwrap();
    std::fs::write(root.join("src/big.bin"), vec![b'b'; 8192]).unwrap();
    std::fs::write(root.join("src/sub/old.log"), b"ancient").unwrap();
    let old_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 7_200;
    set_mtime(&root.join("src/sub/old.log"), old_secs);

    // --min-size and --max-size select only mid.txt (2 KiB).
    let by_size = run(&["ls", "src", "--min-size", "1K", "--max-size", "4K"]);
    assert!(by_size.status.success(), "{by_size:?}");
    let listed = String::from_utf8(by_size.stdout).unwrap();
    assert!(listed.contains("mid.txt"), "{listed}");
    assert!(!listed.contains("tiny.txt"), "{listed}");
    assert!(!listed.contains("big.bin"), "{listed}");

    // --min-age 1h selects only old.log; --max-age 30m omits old.log.
    let older = run(&["ls", "src", "--min-age", "1h"]);
    assert!(older.status.success(), "{older:?}");
    let older_out = String::from_utf8(older.stdout).unwrap();
    assert!(older_out.contains("sub/old.log"), "{older_out}");
    assert!(!older_out.contains("tiny.txt"), "{older_out}");

    let newer = run(&["ls", "src", "--max-age", "30m"]);
    assert!(newer.status.success(), "{newer:?}");
    let newer_out = String::from_utf8(newer.stdout).unwrap();
    assert!(newer_out.contains("tiny.txt"), "{newer_out}");
    assert!(!newer_out.contains("sub/old.log"), "{newer_out}");

    // --include-from interleaved with --exclude, and --files-from.
    std::fs::write(root.join("inc.txt"), "# keep txt\n*/\n*.txt\n").unwrap();
    std::fs::write(
        root.join("list.txt"),
        "# explicit\n./tiny.txt\nsub/old.log\n",
    )
    .unwrap();
    let inc = run(&["ls", "src", "--include-from", "inc.txt", "--exclude", "*"]);
    assert!(inc.status.success(), "{inc:?}");
    let inc_out = String::from_utf8(inc.stdout).unwrap();
    assert!(inc_out.contains("tiny.txt") && inc_out.contains("mid.txt"));
    assert!(!inc_out.contains("big.bin"));

    let from_list = run(&["cp", "src", "picked", "--files-from", "list.txt"]);
    assert!(from_list.status.success(), "{from_list:?}");
    assert_eq!(std::fs::read(root.join("picked/tiny.txt")).unwrap(), b"hi");
    assert_eq!(
        std::fs::read(root.join("picked/sub/old.log")).unwrap(),
        b"ancient"
    );
    assert!(!root.join("picked/mid.txt").exists());
    assert!(!root.join("picked/big.bin").exists());

    // Invalid filter ranges and zero --bwlimit return exit code 2 (misuse).
    assert_eq!(
        run(&["ls", "src", "--min-size", "10K", "--max-size", "1K"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(&["ls", "src", "--min-age", "2h", "--max-age", "1h"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(&["cp", "src/mid.txt", "out.txt", "--bwlimit", "0"])
            .status
            .code(),
        Some(2)
    );

    // Valid --bwlimit copies intact.
    let limited = run(&["cp", "src/big.bin", "limited.bin", "--bwlimit", "10M"]);
    assert!(limited.status.success(), "{limited:?}");
    assert_eq!(std::fs::read(root.join("limited.bin")).unwrap().len(), 8192);
}

#[test]
fn filtered_sync_does_not_mistake_a_large_source_for_a_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["a", "b"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("a/doc"), b"larger").unwrap();
    std::fs::write(root.join("b/doc"), b"old").unwrap();
    let run = |extra: &[&str]| {
        mux(&root.join("no-key"))
            .current_dir(root)
            .args(["sync", "a", "b", "--max-size", "3", "--delete", "--force"])
            .args(extra)
            .output()
            .unwrap()
    };
    let kept = run(&[]);
    assert!(kept.status.success(), "{kept:?}");
    assert_eq!(std::fs::read(root.join("b/doc")).unwrap(), b"old");
    assert!(run(&["--delete-excluded"]).status.success());
    assert!(!root.join("b/doc").exists());
}

#[test]
fn filtered_pair_remembers_which_side_edited_a_hidden_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["a", "b"] {
        std::fs::create_dir(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("doc"), b"old").unwrap();
    }
    let sync = |extra: &[&str]| {
        mux(&root.join("no-key"))
            .current_dir(root)
            .env("MUX_STAGING", root.join("stage"))
            .args(["sync", "a", "b", "--two-way"])
            .args(extra)
            .output()
            .unwrap()
    };
    assert!(sync(&[]).status.success());
    std::fs::write(root.join("a/doc"), b"edited").unwrap();
    assert!(sync(&["--max-size", "1"]).status.success());
    let resumed = sync(&[]);
    assert!(resumed.status.success(), "{resumed:?}");
    assert_eq!(std::fs::read(root.join("b/doc")).unwrap(), b"edited");
}

#[test]
fn backup_dir_must_be_separate_from_the_source_even_in_a_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["a", "b"] {
        std::fs::create_dir(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("doc"), dir).unwrap();
    }
    let result = mux(&root.join("no-key"))
        .current_dir(root)
        .args(["sync", "a", "b", "--backup-dir", "a", "--dry-run"])
        .output()
        .unwrap();
    assert!(!result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("--backup-dir"));
}

#[cfg(unix)]
#[test]
fn backup_dir_never_writes_through_links_from_an_earlier_run() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["a/sub", "b/sub", "backup", "other"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("a/sub/doc"), b"newer").unwrap();
    std::fs::write(root.join("b/sub/doc"), b"old").unwrap();
    std::fs::write(root.join("other/doc"), b"unrelated").unwrap();
    std::os::unix::fs::symlink("../other", root.join("backup/sub")).unwrap();
    let run = || {
        mux(&root.join("no-key"))
            .current_dir(root)
            .args(["sync", "a", "b", "--backup-dir", "backup"])
            .output()
            .unwrap()
    };
    let refused = run();
    assert_eq!(std::fs::read(root.join("other/doc")).unwrap(), b"unrelated");
    assert!(!refused.status.success(), "{refused:?}");
    assert_eq!(std::fs::read(root.join("b/sub/doc")).unwrap(), b"old");
    std::fs::remove_file(root.join("backup/sub")).unwrap();
    std::fs::create_dir(root.join("backup/sub")).unwrap();
    std::fs::hard_link(root.join("other/doc"), root.join("backup/sub/doc")).unwrap();
    let replaced = run();
    assert!(replaced.status.success(), "{replaced:?}");
    assert_eq!(std::fs::read(root.join("backup/sub/doc")).unwrap(), b"old");
    assert_eq!(std::fs::read(root.join("other/doc")).unwrap(), b"unrelated");
}

#[test]
fn sync_backs_up_replaced_and_removed_files_with_a_suffix() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();
    std::fs::create_dir_all(root.join("s1")).unwrap();
    std::fs::create_dir_all(root.join("s2/gone")).unwrap();
    std::fs::write(root.join("s1/doc.txt"), b"v2-new").unwrap();
    std::fs::write(root.join("s2/doc.txt"), b"v1").unwrap();
    std::fs::write(root.join("s2/gone/extra.txt"), b"bye").unwrap();
    assert_eq!(
        run(&["sync", "s1", "s2", "--backup-dir", "s2/inside"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run(&["sync", "s1", "s2", "--suffix", "bad/ext"])
            .status
            .code(),
        Some(2)
    );
    let backed = run(&[
        "sync",
        "s1",
        "s2",
        "--delete",
        "--force",
        "--backup-dir",
        "backups",
        "--suffix",
        ".bak",
    ]);
    assert!(backed.status.success(), "{backed:?}");
    assert_eq!(std::fs::read(root.join("s2/doc.txt")).unwrap(), b"v2-new");
    assert!(!root.join("s2/gone").exists());
    assert_eq!(
        std::fs::read(root.join("backups/doc.txt.bak")).unwrap(),
        b"v1"
    );
    assert_eq!(
        std::fs::read(root.join("backups/gone/extra.txt.bak")).unwrap(),
        b"bye"
    );
    assert!(!root.join("s2/.mux-trash").exists());
}

#[cfg(unix)]
#[test]
fn copy_links_follows_targets_but_rejects_cycles_and_broken_links() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let key = root.join("no-key");
    let run = |args: &[&str]| mux(&key).current_dir(root).args(args).output().unwrap();
    std::fs::create_dir_all(root.join("outside/nested")).unwrap();
    std::fs::write(root.join("outside/target.txt"), b"external-bytes").unwrap();
    std::fs::write(root.join("outside/nested/deep.txt"), b"deep-bytes").unwrap();
    std::fs::create_dir_all(root.join("linked")).unwrap();
    std::os::unix::fs::symlink(
        root.join("outside/target.txt"),
        root.join("linked/file.txt"),
    )
    .unwrap();
    std::os::unix::fs::symlink(root.join("outside/nested"), root.join("linked/dir")).unwrap();

    let copied = run(&["cp", "-L", "linked", "deref"]);
    assert!(copied.status.success(), "{copied:?}");
    assert!(
        !root
            .join("deref/file.txt")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read(root.join("deref/file.txt")).unwrap(),
        b"external-bytes"
    );
    assert_eq!(
        std::fs::read(root.join("deref/dir/deep.txt")).unwrap(),
        b"deep-bytes"
    );

    // Two-way sync refuses --copy-links.
    assert_eq!(
        run(&["sync", "--two-way", "-L", "s1", "s2"]).status.code(),
        Some(2)
    );

    // Broken link and cycle are refused cleanly.
    std::fs::create_dir_all(root.join("broken")).unwrap();
    std::os::unix::fs::symlink(root.join("does-not-exist"), root.join("broken/dangling")).unwrap();
    assert!(!run(&["ls", "-L", "broken"]).status.success());
    assert!(
        run(&["ls", "-L", "broken", "--exclude", "dangling"])
            .status
            .success()
    );

    std::fs::create_dir_all(root.join("loopdir")).unwrap();
    std::os::unix::fs::symlink(root.join("loopdir"), root.join("loopdir/self")).unwrap();
    let looped = run(&["ls", "-L", "loopdir"]);
    assert!(!looped.status.success());
    assert!(
        String::from_utf8_lossy(&looped.stderr).contains("loop"),
        "{}",
        String::from_utf8_lossy(&looped.stderr)
    );
}
