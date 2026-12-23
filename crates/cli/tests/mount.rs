//! Mounts places on Linux, and uses them as programs use any folder.
#![cfg(target_os = "linux")]

#[cfg(feature = "cloud")]
#[allow(dead_code, reason = "shared with the tests of the cloud crate")]
#[path = "../../cloud/src/tests/bucket.rs"]
mod bucket;
#[allow(dead_code, reason = "only the child guard is needed here")]
mod kills;

use kills::KillOnDrop;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Whether this system mounts anything. Where these tests are meant to run,
/// it has to.
fn can_mount() -> bool {
    let can = File::options().write(true).open("/dev/fuse").is_ok();
    assert!(can || std::env::var_os("CI").is_none(), "no /dev/fuse");
    if !can {
        eprintln!("this system has no /dev/fuse: nothing was run");
    }
    can
}

fn mux(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mux"));
    command.current_dir(root).args(args).stdin(Stdio::null());
    command.env("MUX_LOGINS", root.join("no-logins"));
    command.env("MUX_STAGING", root.join("staging"));
    command
}

fn succeeded(out: &Output) {
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
}

/// A place that is mounted at `view`, until this is dropped.
struct Mount {
    mux: KillOnDrop,
    view: PathBuf,
    event: Value,
}

impl Mount {
    fn of(root: &Path, args: &[&str], reach: &dyn Fn(&mut Command)) -> Self {
        let view = root.join("view");
        fs::create_dir_all(&view).unwrap();
        let mut command = mux(root, &["mount", "--json"]);
        command.args(args).arg("view");
        reach(&mut command);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut mux = KillOnDrop(command.spawn().unwrap());
        let mut line = String::new();
        let stdout = mux.0.stdout.take().unwrap();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["event"], "mounted", "{event}");
        Self { mux, view, event }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.view.join(path)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap()
    }

    /// Runs what somebody would type in a shell in the mount.
    fn sh(&self, script: &str) -> String {
        let mut command = Command::new("sh");
        command.args(["-euc", script]).current_dir(&self.view);
        let out = command.output().unwrap();
        succeeded(&out);
        String::from_utf8(out.stdout).unwrap()
    }

    fn interrupt(&self) {
        let id = self.mux.0.id().to_string();
        let killed = Command::new("kill").args(["-INT", &id]).status();
        assert!(killed.unwrap().success());
    }

    /// Waits until mux ends, and gives what it said.
    fn ends(mut self) -> (ExitStatus, String) {
        let until = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = self.mux.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < until, "mux goes on");
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut said = String::new();
        let mut stderr = self.mux.0.stderr.take().unwrap();
        stderr.read_to_string(&mut said).unwrap();
        // Nothing is mounted there any more, and nothing was put there.
        assert_eq!(fs::read_dir(&self.view).unwrap().count(), 0, "{said}");
        (status, said)
    }

    fn unmount(self) -> String {
        self.interrupt();
        let (status, said) = self.ends();
        assert!(status.success(), "{status}: {said}");
        said
    }
}

fn waits(is_so: &dyn Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !is_so() {
        assert!(Instant::now() < until, "it never is so");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn names(folder: &Path) -> Vec<String> {
    let names = fs::read_dir(folder).unwrap();
    let names = names.map(|name| name.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

/// All these places are on the disk of the trial, but for the bucket, which
/// says nothing.
fn has_the_room_of_the_place(place: &str, df: &dyn Fn(&str) -> String) {
    let said = |of: &str| serde_json::from_str::<Value>(&df(of)).unwrap();
    let (shown, disk) = (said("view"), said("."));
    if place.contains("s3:") {
        assert_eq!(shown["free"], 1_u64 << 50, "{shown}");
        return;
    }
    let blocks = |said: &Value| said["total"].as_u64().unwrap() / 4096;
    assert_eq!(blocks(&shown), blocks(&disk), "{shown} {disk}");
    assert_ne!(shown["free"], 0, "{shown}");
}

/// Changes a place through a mount in the ways programs do, and looks at the
/// place itself then. `reach` lets mux reach it.
fn is_changed_through_a_mount(root: &Path, place: &str, reach: &dyn Fn(&mut Command)) {
    let run = |args: &[&str]| {
        let mut command = mux(root, args);
        reach(&mut command);
        let out = command.output().unwrap();
        succeeded(&out);
        String::from_utf8(out.stdout).unwrap()
    };
    let large: Vec<u8> = (0..700_000_u32).flat_map(u32::to_le_bytes).collect();
    fs::create_dir_all(root.join("before/deep/er")).unwrap();
    fs::write(root.join("before/old.txt"), b"old").unwrap();
    fs::write(root.join("before/deep/er/x"), b"x").unwrap();
    fs::write(root.join("large"), &large).unwrap();
    run(&["sync", "before", place]);

    let mount = Mount::of(root, &[place, "--write"], reach);
    assert_eq!(mount.event["read_only"], false, "{}", mount.event);
    assert_eq!(names(&mount.view), ["deep", "old.txt"]);
    assert_eq!(mount.read("old.txt"), "old");

    has_the_room_of_the_place(place, &|of| run(&["df", of, "--json"]));

    // With the programs of the system. Each closes what it wrote, and the
    // place has it then.
    let cat = |path: &str| run(&["cat", &format!("{}/{path}", place.trim_end_matches('/'))]);
    mount.sh("echo one > note; echo two >> note; mkdir new; cp note 'new/a b'");
    if !place.starts_with("crypt:") {
        assert_eq!(cat("note"), "one\ntwo\n");
    }
    mount.sh("sed -i s/one/1/ note; test \"$(cat note)\" = \"$(printf '1\\ntwo')\"");
    mount.sh("cp ../large new/large; cmp ../large new/large");
    mount.sh(
        "cp -r new copied; mv copied moved; rm moved/large; mv moved/'a b' old.txt; rmdir moved",
    );
    mount.sh("dd if=/dev/zero of=new/large bs=4 seek=1 count=1 conv=notrunc 2>/dev/null");
    mount.sh("mkdir -p many/deep; cd many; for i in 1 2 3 4 5 6 7 8 9; do echo $i > deep/$i; done; rm -r deep; cd ..; rmdir many");
    let mut large = large;
    large[4..8].fill(0);
    assert!(fs::read(mount.at("new/large")).unwrap() == large);
    assert_eq!(names(&mount.at("new")), ["a b", "large"]);

    // As a program that keeps a file open does.
    let path = mount.at("log");
    let mut log = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let number = log.metadata().unwrap().ino();
    log.write_all(b"0123456789").unwrap();
    log.write_all_at(b"ab", 2).unwrap();
    log.sync_all().unwrap();
    fs::rename(&path, mount.at("deep/log")).unwrap();
    fs::rename(mount.at("deep"), mount.at("deeper")).unwrap();
    log.set_len(6).unwrap();
    log.seek(SeekFrom::End(0)).unwrap();
    log.write_all(b"!").unwrap();
    let mut all = String::new();
    log.rewind().unwrap();
    log.read_to_string(&mut all).unwrap();
    assert_eq!(all, "01ab45!");
    drop(log);
    assert_eq!(mount.read("deeper/log"), all);
    assert_eq!(fs::metadata(mount.at("deeper/log")).unwrap().ino(), number);
    assert_eq!(mount.read("deeper/er/x"), "x");

    // What cannot be done is refused as in any other folder.
    let kind = |done: std::io::Result<()>| done.unwrap_err().kind();
    let again = fs::create_dir(mount.at("new"));
    assert_eq!(kind(again), std::io::ErrorKind::AlreadyExists);
    let removed = fs::remove_dir(mount.at("new"));
    assert_eq!(kind(removed), std::io::ErrorKind::DirectoryNotEmpty);
    let gone = fs::remove_file(mount.at("none"));
    assert_eq!(kind(gone), std::io::ErrorKind::NotFound);
    let link = std::os::unix::fs::symlink("note", mount.at("link"));
    assert_eq!(kind(link), std::io::ErrorKind::PermissionDenied);

    // A time and a mode, where the place keeps them.
    let time = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let note = File::options().write(true).open(mount.at("note")).unwrap();
    note.set_modified(time).unwrap();
    let mode = fs::Permissions::from_mode(0o750);
    fs::set_permissions(mount.at("note"), mode).unwrap();
    drop(note);
    let cannot = place.contains("s3:");
    let kept = fs::metadata(mount.at("note")).unwrap();
    assert_eq!(kept.modified().unwrap() == time, !cannot);
    assert_eq!(kept.permissions().mode() & 0o777 == 0o750, !cannot);
    let said = mount.unmount();
    assert_eq!(said, "");

    let there = [
        "file\t1\tdeeper/er/x",
        "file\t2800000\tnew/large",
        "file\t6\tnote",
        "file\t7\tdeeper/log",
        "file\t8\tnew/a b",
        "file\t8\told.txt",
        "folder\t0\tdeeper",
        "folder\t0\tdeeper/er",
        "folder\t0\tnew",
    ];
    let listed = run(&["ls", place]);
    let mut listed: Vec<&str> = listed.lines().collect();
    listed.sort_unstable();
    assert_eq!(listed, there);
    run(&["cp", place, "after"]);
    let after = root.join("after");
    assert!(fs::read(after.join("new/large")).unwrap() == large);
    assert_eq!(fs::read(after.join("old.txt")).unwrap(), b"one\ntwo\n");
    let kept = fs::metadata(after.join("note")).unwrap();
    assert_eq!(kept.modified().unwrap() == time, !cannot);
}

#[test]
fn a_folder_is_changed_through_a_mount() {
    if !can_mount() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    is_changed_through_a_mount(tmp.path(), "place", &|_| ());
    let names = names(&tmp.path().join("place"));
    assert_eq!(names, ["deeper", "new", "note", "old.txt"]);
}

#[test]
fn an_encrypted_folder_is_changed_through_a_mount() {
    if !can_mount() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    is_changed_through_a_mount(tmp.path(), "crypt:place//", &|command| {
        command.env("MUX_CRYPT_PASSWORD", "potato");
    });
}

/// The machine is this one: in place of `ssh`, a program runs the system's
/// own SFTP server.
#[cfg(feature = "ssh")]
#[test]
fn a_folder_on_another_machine_is_changed_through_a_mount() {
    if !can_mount() {
        return;
    }
    let servers = [
        "/usr/lib/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
    ];
    let Some(server) = servers.iter().find(|path| Path::new(path).exists()) else {
        eprintln!("no sftp-server on this system: nothing was run");
        return;
    };
    for sealed in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ssh = root.join("ssh");
        fs::write(&ssh, format!("#!/bin/sh\nexec {server}\n")).unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let mut place = format!("server:{}", root.join("place").display());
        if sealed {
            place = format!("crypt:{place}//");
        }
        is_changed_through_a_mount(root, &place, &|command| {
            command.env("MUX_SSH", &ssh);
            command.env("MUX_CRYPT_PASSWORD", "potato");
        });
    }
}

#[cfg(feature = "cloud")]
fn reach(bucket: &bucket::Bucket) -> impl Fn(&mut Command) + use<> {
    let endpoint = bucket.endpoint();
    move |command| {
        command.env("AWS_ENDPOINT_URL", &endpoint);
        command.env("AWS_ACCESS_KEY_ID", "key");
        command.env("AWS_SECRET_ACCESS_KEY", "secret");
        command.env("AWS_REGION", "us-east-1");
        command.env("MUX_CRYPT_PASSWORD", "potato");
    }
}

#[cfg(feature = "cloud")]
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_is_changed_through_a_mount() {
    if !can_mount() {
        return;
    }
    let bucket = bucket::Bucket::start("box", 1000).await;
    let tmp = tempfile::tempdir().unwrap();
    is_changed_through_a_mount(tmp.path(), "s3://box/place", &reach(&bucket));
    let tmp = tempfile::tempdir().unwrap();
    is_changed_through_a_mount(tmp.path(), "crypt:s3://box/sealed//", &reach(&bucket));
}

/// Only the bytes that are read are fetched, and nothing is changed.
#[cfg(feature = "cloud")]
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_is_read_on_demand_through_a_mount() {
    if !can_mount() {
        return;
    }
    let bucket = bucket::Bucket::start("box", 1000).await;
    let styles: Vec<u8> = (0..=255).cycle().take(1_100_000).collect();
    bucket.put("site/index.html", b"<h1>mux</h1>");
    bucket.put("site/css/main.css", &styles);
    let tmp = tempfile::tempdir().unwrap();
    let mount = Mount::of(tmp.path(), &["s3://box/site"], &reach(&bucket));
    let said = mux(tmp.path(), &["df", "view", "--json"]).output().unwrap();
    let said: Value = serde_json::from_slice(&said.stdout).unwrap();
    assert_eq!(said["free"], 0, "nothing is written to it: {said}");
    assert_eq!(mount.event["read_only"], true);
    assert_eq!(mount.event["allow_other"], false);
    let path = mount.at("css/main.css");
    assert_eq!(fs::metadata(&path).unwrap().len(), 1_100_000);
    let reads = || {
        let asked = bucket.asked();
        let read = asked
            .iter()
            .filter(|it| it.method == "GET" && !it.target.contains("list-type"));
        read.cloned().collect::<Vec<_>>()
    };
    assert!(reads().is_empty(), "{:?}", reads());
    let mut some = [0; 256];
    let file = File::open(&path).unwrap();
    file.read_exact_at(&mut some, 1_048_500).unwrap();
    assert_eq!(some, styles[1_048_500..1_048_756]);
    let read = reads();
    assert!(
        !read.is_empty() && read.iter().all(|it| it.target.contains("css/main.css")),
        "{read:?}"
    );
    for refused in [
        fs::write(&path, b"denied"),
        fs::remove_file(&path),
        fs::create_dir(mount.at("new")),
    ] {
        let kind = refused.unwrap_err().kind();
        assert_eq!(kind, std::io::ErrorKind::ReadOnlyFilesystem);
    }
    drop(file);
    mount.unmount();
    assert_eq!(bucket.object("site/css/main.css").unwrap(), styles);
}

/// A folder is looked into when somebody wants to see what lies in it, and
/// again later, for others may have changed it.
#[cfg(feature = "cloud")]
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_others_change_is_seen_as_it_is() {
    if !can_mount() {
        return;
    }
    for (place, root) in [("s3://box/site", "site"), ("s3://box", "")] {
        let bucket = bucket::Bucket::start("box", 1000).await;
        let key = |path: &str| [root, path].join("/").trim_start_matches('/').to_owned();
        bucket.put(&key("a/one"), b"one");
        bucket.put(&key("b/c/two"), b"two");
        let tmp = tempfile::tempdir().unwrap();
        let mount = Mount::of(tmp.path(), &[place], &reach(&bucket));
        let mut asked = bucket.asked();
        asked.retain(|it| it.method == "GET");
        assert!(!asked.is_empty() && asked.iter().all(|it| it.target.contains("delimiter=")));
        assert_eq!(names(&mount.view), ["a", "b"]);
        assert_eq!(mount.read("a/one"), "one");
        assert_eq!(names(&mount.at("b/c")), ["two"]);
        bucket.put(&key("a/more"), b"more");
        bucket.put(&key("a/one"), b"another one");
        waits(&|| names(&mount.at("a")) == ["more", "one"]);
        waits(&|| mount.read("a/one") == "another one");
        assert_eq!(mount.read("a/more"), "more");
        assert_eq!(mount.unmount(), "");
    }
}

/// Whoever reads a whole file is read ahead of, with few requests that ask
/// for no byte twice.
#[cfg(feature = "cloud")]
#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_of_a_bucket_is_read_ahead_through_a_mount() {
    if !can_mount() {
        return;
    }
    let bucket = bucket::Bucket::start("box", 1000).await;
    let film: Vec<u8> = (0..5_000_000_u32).flat_map(u32::to_le_bytes).collect();
    bucket.put("films/one", &film);
    let tmp = tempfile::tempdir().unwrap();
    let mount = Mount::of(tmp.path(), &["s3://box/films"], &reach(&bucket));
    assert!(fs::read(mount.at("one")).unwrap() == film);
    let asked = bucket.asked();
    let ranges = asked.iter().filter(|it| it.method == "GET");
    let mut ranges: Vec<(u64, u64)> = ranges
        .filter_map(|it| {
            let (from, to) = it.range.as_ref()?.strip_prefix("bytes=")?.split_once('-')?;
            Some((from.parse().ok()?, to.parse().ok()?))
        })
        .collect();
    ranges.sort_unstable();
    assert!(ranges.len() < 60, "{ranges:?}");
    assert!(
        ranges.windows(2).all(|it| it[0].1 + 1 == it[1].0),
        "{ranges:?}"
    );
    assert_eq!(ranges.first().unwrap().0, 0);
    assert_eq!(ranges.last().unwrap().1 + 1, 20_000_000);
    mount.unmount();
}

/// Others change the folder that is mounted, and a program that has a file
/// open in the mount sees what is written to it.
#[test]
fn a_folder_that_others_change_is_seen_as_it_is() {
    if !can_mount() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let place = tmp.path().join("place");
    fs::create_dir_all(place.join("a/b")).unwrap();
    fs::write(place.join("a/log"), "one\n").unwrap();
    std::os::unix::fs::symlink("a/log", place.join("link")).unwrap();
    std::os::unix::fs::symlink("a/../link", place.join("out")).unwrap();
    let mount = Mount::of(tmp.path(), &["place"], &|_| ());
    // Who reads it is told, and not whoever mounts the place.
    let out = fs::read_link(mount.at("out")).unwrap_err();
    assert_eq!(out.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(mount.read("link"), "one\n");

    let mut log = File::open(mount.at("a/log")).unwrap();
    let mut said = String::new();
    log.read_to_string(&mut said).unwrap();
    let more = || File::options().append(true).open(place.join("a/log"));
    more().unwrap().write_all(b"two\n").unwrap();
    waits(&|| log.metadata().unwrap().len() == 8);
    log.read_to_string(&mut said).unwrap();
    assert_eq!(said, "one\ntwo\n");

    fs::write(place.join("a/b/new"), "new").unwrap();
    waits(&|| mount.at("a/b/new").exists());
    assert_eq!(mount.read("a/b/new"), "new");
    fs::remove_dir_all(place.join("a")).unwrap();
    waits(&|| names(&mount.view) == ["link", "out"]);
    assert!(!mount.at("a/log").exists() && !mount.at("link").exists());
    drop(log);
    let said = mount.unmount();
    assert!(said.contains("may lead out of the mount"), "{said}");
}

/// Ctrl-C while a file is being written: whoever writes it can finish, and
/// it is saved.
#[test]
fn what_is_open_when_mux_is_interrupted_is_still_saved() {
    if !can_mount() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("place")).unwrap();
    let mount = Mount::of(tmp.path(), &["place", "--write"], &|_| ());
    let mut file = File::create(mount.at("file")).unwrap();
    file.write_all(b"first").unwrap();
    mount.interrupt();
    waits(&|| names(&mount.view).is_empty());
    file.write_all(b", second").unwrap();
    drop(file);
    let (status, said) = mount.ends();
    assert!(status.success(), "{status}: {said}");
    let saved = fs::read(tmp.path().join("place/file")).unwrap();
    assert_eq!(saved, b"first, second");
    assert_eq!(names(&tmp.path().join("place")), ["file"]);
}

/// Whoever only reads a file does not say that it is whole.
#[test]
fn a_file_is_not_saved_because_somebody_read_it() {
    if !can_mount() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let place = tmp.path().join("place");
    fs::create_dir(&place).unwrap();
    fs::write(place.join("file"), "as it was").unwrap();
    let mount = Mount::of(tmp.path(), &["place", "--write"], &|_| ());
    let mut file = File::create(mount.at("file")).unwrap();
    file.write_all(b"half").unwrap();
    assert_eq!(mount.read("file"), "half");
    assert_eq!(fs::read(place.join("file")).unwrap(), b"as it was");
    file.write_all(b" and half").unwrap();
    drop(file);
    assert_eq!(fs::read(place.join("file")).unwrap(), b"half and half");
    mount.unmount();
}

/// The place is gone while it is mounted. What is written then is not lost,
/// and whoever writes it is told.
#[test]
fn what_cannot_be_saved_is_put_aside() {
    if !can_mount() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let place = tmp.path().join("place");
    fs::create_dir(&place).unwrap();
    let mount = Mount::of(tmp.path(), &["crypt:place//", "--write"], &|command| {
        command.env("MUX_CRYPT_PASSWORD", "potato");
    });
    let mut command = Command::new("sh");
    command
        .args(["-c", "cp ../text file"])
        .current_dir(&mount.view);
    fs::write(tmp.path().join("text"), "not to be lost").unwrap();
    fs::remove_dir(&place).unwrap();
    fs::write(&place, "in the way").unwrap();
    let out = command.output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    // A system remembers what it was told for a moment.
    waits(&|| !mount.at("file").exists());
    let said = mount.unmount();
    let kept = names(&tmp.path().join("staging/unsaved"));
    let [kept] = kept.as_slice() else {
        panic!("{kept:?}: {said}")
    };
    assert!(
        said.contains(kept.as_str()) && said.contains("/file"),
        "{said}"
    );
    let kept = fs::read(tmp.path().join("staging/unsaved").join(kept)).unwrap();
    assert_eq!(kept, b"not to be lost");
}

#[test]
fn only_a_place_that_can_be_written_to_is_mounted_for_writing() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("view")).unwrap();
    let args = ["mount", "https://example.com/x", "view", "--write"];
    let out = mux(tmp.path(), &args).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(said.contains("Remove --write"), "{said}");
}
