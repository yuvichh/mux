//! Drives the real binary against a store of objects. The store is this
//! test: a bucket that speaks as S3 does, which the binary is told of in
//! `AWS_ENDPOINT_URL`, as it is told of any store that is not Amazon's.
#![cfg(feature = "cloud")]

#[allow(dead_code, reason = "shared with the tests of the cloud crate")]
#[path = "../../cloud/src/tests/bucket.rs"]
mod bucket;
#[path = "../../peer/tests/common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[allow(
    dead_code,
    reason = "only the guard for a child process is needed here"
)]
mod kills;

use bucket::{Bucket, Stumble};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_mux");

/// A bucket, and a folder on this machine to copy into.
struct Trial {
    bucket: Bucket,
    tmp: tempfile::TempDir,
}

impl Trial {
    /// A bucket called `box` that holds a small site, and something
    /// beside it whose name begins the same.
    async fn new() -> Self {
        let bucket = Bucket::start("box", 2).await;
        bucket.put("site/index.html", b"<h1>mux</h1>\n");
        bucket.put("site/css/main.css", &styles());
        bucket.put("site/empty", b"");
        bucket.put("site-old/index.html", b"old");
        Self {
            bucket,
            tmp: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// Point mux at the trial's bucket and keep the user's keys out of it.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .stdin(Stdio::null())
            .current_dir(self.tmp.path())
            .env("AWS_ENDPOINT_URL", self.bucket.endpoint())
            .env("MUX_STAGING", self.path("staging"))
            .env("AWS_SHARED_CREDENTIALS_FILE", self.path("no-credentials"))
            .env("AWS_CONFIG_FILE", self.path("no-config"))
            // Never the drive of whoever runs the tests.
            .env("MUX_LOGINS", self.path("no-logins"));
        for name in [
            "MUX_GDRIVE_ACCESS_TOKEN",
            "MUX_GDRIVE_REFRESH_TOKEN",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_PROFILE",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "AWS_ENDPOINT_URL_S3",
            "AWS_ROLE_ARN",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        ] {
            command.env_remove(name);
        }
        command
    }

    /// Run the command away from the thread that serves the bucket.
    async fn mux(&self, args: &[&str], more: &[(&str, &str)]) -> Output {
        let mut command = self.command(args);
        command.envs(more.iter().copied());
        tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap()
    }

    /// How many times a part of an object was asked for, of the objects
    /// whose key ends with `key`.
    fn reads_of(&self, key: &str) -> usize {
        let asked = self.bucket.asked();
        let reads = asked.iter().filter(|a| a.method == "GET");
        reads
            .filter(|a| !a.target.contains("list-type") && a.target.ends_with(key))
            .count()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pipes_round_trip_a_bucket_object() {
    use std::io::Write;
    let trial = Trial::new().await;
    let mut child = trial
        .command(&["cp", "-", "s3://box/from-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = styles();
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{}", said(&result));
    let out = trial.mux(&["cp", "s3://box/from-stdin", "-"], &[]).await;
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(out.stdout, input);
}

/// A file of two chunks and a bit, of bytes that do not repeat.
fn styles() -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    (0..1_100_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The line on standard output: what was written, its size, and how far
/// it was checked.
fn result(output: &Output) -> Vec<String> {
    let line = String::from_utf8_lossy(&output.stdout);
    line.trim().split('\t').map(str::to_owned).collect()
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_in_a_bucket_is_copied_into_a_folder_here() {
    let trial = Trial::new().await;
    let copied = trial.mux(&["cp", "s3://box/site", "out/"], &[]).await;
    assert!(copied.status.success(), "{}", said(&copied));
    let told = result(&copied);
    assert_eq!(Path::new(&told[0]), Path::new("out/site"));
    assert_eq!(told[1..], ["1100013", "consistent"]);

    let site = trial.path("out/site");
    assert_eq!(read(&site.join("index.html")), b"<h1>mux</h1>\n");
    assert_eq!(read(&site.join("css/main.css")), styles());
    assert_eq!(read(&site.join("empty")), b"");
    // What is beside the folder in the bucket is not in it.
    let mut names: Vec<_> = std::fs::read_dir(&site)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["css", "empty", "index.html"]);
    assert_eq!(trial.reads_of("site-old/index.html"), 0);
    // No key was in sight, and none was made up.
    assert!(trial.bucket.asked().iter().all(|asked| !asked.signed));

    // Run again, the copy finds everything there and reads no object.
    let before = trial.reads_of("");
    let again = trial.mux(&["cp", "s3://box/site", "out/"], &[]).await;
    assert!(again.status.success(), "{}", said(&again));
    assert_eq!(result(&again)[2], "already there");
    assert_eq!(trial.reads_of(""), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_object_is_copied_under_its_name_or_under_another() {
    let trial = Trial::new().await;
    let object = "s3://box/site/index.html";
    let copied = trial.mux(&["get", object], &[]).await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert_eq!(read(&trial.path("index.html")), b"<h1>mux</h1>\n");

    let named = trial.mux(&["cp", object, "page.html"], &[]).await;
    assert!(named.status.success(), "{}", said(&named));
    assert_eq!(read(&trial.path("page.html")), b"<h1>mux</h1>\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sync_from_a_bucket_reads_only_what_has_changed() {
    let trial = Trial::new().await;
    let synced = trial.mux(&["sync", "s3://box/site", "site"], &[]).await;
    assert!(synced.status.success(), "{}", said(&synced));
    assert_eq!(read(&trial.path("site/css/main.css")), styles());
    let (pages, styles_read) = (trial.reads_of("index.html"), trial.reads_of("main.css"));
    assert!(pages > 0 && styles_read > 0);

    trial
        .bucket
        .put("site/index.html", b"<h1>mux</h1>\n<p>and more</p>\n");
    let again = trial.mux(&["sync", "s3://box/site", "site"], &[]).await;
    assert!(again.status.success(), "{}", said(&again));
    assert_eq!(
        read(&trial.path("site/index.html")),
        b"<h1>mux</h1>\n<p>and more</p>\n"
    );
    assert!(trial.reads_of("site/index.html") > pages);
    assert_eq!(
        trial.reads_of("main.css"),
        styles_read,
        "it had not changed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_probe_says_what_a_bucket_holds_and_reads_none_of_it() {
    let trial = Trial::new().await;
    let probed = trial.mux(&["--json", "probe", "s3://box/site"], &[]).await;
    assert!(probed.status.success(), "{}", said(&probed));
    let line = String::from_utf8_lossy(&probed.stdout).into_owned();
    for part in [
        r#""place":"s3://box/site""#,
        r#""name":"site""#,
        r#""kind":"folder""#,
        r#""bytes":1100013"#,
        r#""files":3"#,
    ] {
        assert!(line.contains(part), "{part} is not in {line}");
    }
    assert_eq!(trial.reads_of(""), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_is_locked_is_opened_by_keys_in_the_environment() {
    let trial = Trial::new().await;
    trial.bucket.lock();
    let refused = trial.mux(&["cp", "s3://box/site", "out/"], &[]).await;
    assert_eq!(refused.status.code(), Some(1), "{}", said(&refused));
    let why = said(&refused);
    assert!(
        why.contains("the store refuses access. Keys are read from AWS_ACCESS_KEY_ID"),
        "{why}"
    );
    assert!(!trial.path("out/site").exists());

    let keys = [
        ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        ),
    ];
    let asked_before = trial.bucket.asked().len();
    let copied = trial.mux(&["cp", "s3://box/site", "out/"], &keys).await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert_eq!(read(&trial.path("out/site/css/main.css")), styles());
    let asked = trial.bucket.asked();
    assert!(asked[asked_before..].iter().all(|asked| asked.signed));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_in_a_bucket_ends_with_3_and_what_cannot_be_asked_of_one_with_2() {
    let trial = Trial::new().await;
    let missing = trial.mux(&["cp", "s3://box/nothing", "out/"], &[]).await;
    assert_eq!(missing.status.code(), Some(3), "{}", said(&missing));
    assert!(said(&missing).contains("nothing is at s3://box/nothing"));

    let mirrored = trial
        .mux(
            &["cp", "s3://box/site", "out/", "--mirror", "s3://box/site"],
            &[],
        )
        .await;
    assert_eq!(mirrored.status.code(), Some(2), "{}", said(&mirrored));

    // An upload requires a token, even when the source bucket is public.
    let to_a_drive = trial
        .mux(&["cp", "s3://box/site", "gdrive://new/"], &[])
        .await;
    assert_eq!(to_a_drive.status.code(), Some(1), "{}", said(&to_a_drive));
    assert!(said(&to_a_drive).contains("MUX_GDRIVE_ACCESS_TOKEN"));
    assert!(said(&to_a_drive).contains("mux login gdrive"));
}

/// Signing in needs a client to ask as, and signing out of nothing is said
/// and is no failure.
#[tokio::test(flavor = "multi_thread")]
async fn signing_in_without_a_client_and_out_of_nothing_is_said() {
    let trial = Trial::new().await;
    let mut signing = trial.command(&["login", "gdrive"]);
    signing.env_remove("MUX_GDRIVE_CLIENT_ID");
    let refused = signing.output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{}", said(&refused));
    assert!(said(&refused).contains("MUX_GDRIVE_CLIENT_ID"));
    let out = trial.mux(&["--json", "logout", "gdrive"], &[]).await;
    let line = r#"{"v":1,"event":"signed_out","drive":"gdrive","everywhere":false}"#;
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), line);
    let odd = trial.mux(&["login", "s3"], &[]).await;
    assert_eq!(odd.status.code(), Some(2), "{}", said(&odd));
}

impl Trial {
    /// A folder `site` in the trial's folder, with a page, a large file of
    /// styles in a folder of its own, and a file with nothing in it.
    fn with_a_site_here(&self) -> PathBuf {
        let site = self.path("site");
        std::fs::create_dir_all(site.join("css")).unwrap();
        std::fs::write(site.join("index.html"), b"<h1>mux</h1>\n").unwrap();
        std::fs::write(site.join("css/main.css"), styles()).unwrap();
        std::fs::write(site.join("empty"), b"").unwrap();
        site
    }

    /// How many requests brought bytes with them since the first `from`.
    fn sent_since(&self, from: usize) -> usize {
        let asked = self.bucket.asked();
        asked[from..].iter().filter(|asked| asked.sent > 0).count()
    }
}

/// The time a file of this machine was last changed, as it is kept with
/// the object the file is sent as.
fn time_of(path: &Path) -> String {
    let changed = std::fs::metadata(path).unwrap().modified().unwrap();
    let since = changed.duration_since(std::time::UNIX_EPOCH).unwrap();
    format!("{}.{:09}", since.as_secs(), since.subsec_nanos())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_here_is_copied_into_a_bucket() {
    let trial = Trial::new().await;
    let site = trial.with_a_site_here();
    let copied = trial.mux(&["cp", "site", "s3://box/backups/"], &[]).await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert_eq!(
        result(&copied),
        ["s3://box/backups/site", "1100013", "consistent"]
    );

    let bucket = &trial.bucket;
    assert_eq!(
        bucket.object("backups/site/index.html").unwrap(),
        b"<h1>mux</h1>\n"
    );
    assert_eq!(
        bucket.object("backups/site/css/main.css").unwrap(),
        styles()
    );
    assert_eq!(bucket.object("backups/site/empty").unwrap(), b"");
    let in_backups = |key: &String| key.starts_with("backups/");
    assert_eq!(bucket.keys().into_iter().filter(in_backups).count(), 3);
    // Each file went with the time it was last changed here.
    assert_eq!(
        bucket.kept("backups/site/css/main.css").unwrap(),
        time_of(&site.join("css/main.css"))
    );
    // Nothing of it is left on this machine but the folder itself.
    let left: Vec<_> = std::fs::read_dir(trial.path("staging"))
        .map(|left| left.map(|entry| entry.unwrap().path()).collect())
        .unwrap_or_default();
    assert_eq!(left, Vec::<PathBuf>::new());

    // Run again, the copy finds every file there and sends nothing.
    let asked = bucket.asked().len();
    let again = trial.mux(&["cp", "site", "s3://box/backups/"], &[]).await;
    assert!(again.status.success(), "{}", said(&again));
    assert_eq!(result(&again)[2], "already there");
    assert_eq!(trial.sent_since(asked), 0);

    // A file that has changed is sent, and the others are not.
    std::fs::write(site.join("index.html"), b"<h1>mux</h1>\n<p>more</p>\n").unwrap();
    let asked = bucket.asked().len();
    let changed = trial.mux(&["cp", "site", "s3://box/backups/"], &[]).await;
    assert!(changed.status.success(), "{}", said(&changed));
    assert_eq!(
        bucket.object("backups/site/index.html").unwrap(),
        b"<h1>mux</h1>\n<p>more</p>\n"
    );
    assert_eq!(trial.sent_since(asked), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_destination_in_a_bucket_is_read_as_cp_reads_one() {
    let trial = Trial::new().await;
    trial.with_a_site_here();
    let page = b"<h1>mux</h1>\n";
    for (to, key) in [
        // Written as a folder: inside it, under the name the source has.
        ("s3://box/new/", "new/index.html"),
        // Not a folder and not there: the name the copy is given.
        ("s3://box/pages/home.html", "pages/home.html"),
        // Something is below it, which is what a folder is in a bucket.
        ("s3://box/pages", "pages/index.html"),
        // All of the bucket.
        ("s3://box", "index.html"),
    ] {
        let copied = trial.mux(&["cp", "site/index.html", to], &[]).await;
        assert!(copied.status.success(), "{to}: {}", said(&copied));
        assert_eq!(trial.bucket.object(key).unwrap(), page, "{to}");
        assert_eq!(result(&copied)[0], format!("s3://box/{key}"), "{to}");
    }
}

/// A file larger than one part is sent in parts, and what a dry run says
/// of it is what a copy then does.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_goes_to_a_bucket_in_parts() {
    let trial = Trial::new().await;
    let large: Vec<u8> = styles().iter().copied().cycle().take(9_000_000).collect();
    std::fs::write(trial.path("large.bin"), &large).unwrap();

    let asked = trial.bucket.asked().len();
    let planned = trial
        .mux(&["cp", "--dry-run", "large.bin", "s3://box/big/"], &[])
        .await;
    assert!(planned.status.success(), "{}", said(&planned));
    assert_eq!(
        result(&planned),
        ["s3://box/big/large.bin", "9000000", "consistent"]
    );
    assert_eq!(trial.sent_since(asked), 0);
    assert_eq!(trial.bucket.object("big/large.bin"), None);

    let copied = trial
        .mux(&["--json", "cp", "large.bin", "s3://box/big/"], &[])
        .await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert_eq!(trial.bucket.object("big/large.bin").unwrap(), large);
    let lines = String::from_utf8_lossy(&copied.stdout).into_owned();
    let done = lines.lines().last().unwrap();
    assert!(
        done.contains(r#""event":"done","path":"s3://box/big/large.bin","bytes":9000000"#),
        "{done}"
    );
    let asked = trial.bucket.asked();
    let parts = asked.iter().filter(|a| a.target.contains("partNumber="));
    assert_eq!(parts.count(), 2, "eight mebibytes and the rest");
}

#[tokio::test(flavor = "multi_thread")]
async fn one_bucket_is_copied_to_another_place_in_a_bucket() {
    let trial = Trial::new().await;
    let copied = trial
        .mux(&["cp", "s3://box/site", "s3://box/copy/"], &[])
        .await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert_eq!(result(&copied)[0], "s3://box/copy/site");
    for file in ["index.html", "css/main.css", "empty"] {
        let (from, to) = (format!("site/{file}"), format!("copy/site/{file}"));
        assert_eq!(
            trial.bucket.object(&to),
            trial.bucket.object(&from),
            "{file}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_does_not_let_this_machine_write_says_so() {
    let trial = Trial::new().await;
    trial.with_a_site_here();
    trial.bucket.lock();
    let refused = trial.mux(&["cp", "site", "s3://box/backups/"], &[]).await;
    assert_eq!(refused.status.code(), Some(1), "{}", said(&refused));
    let why = said(&refused);
    assert!(
        why.contains("the store refuses access. Keys are read from AWS_ACCESS_KEY_ID"),
        "{why}"
    );
    assert_eq!(trial.bucket.object("backups/site/index.html"), None);
}

/// A store that is busy or has met with a fault now and then is asked
/// again, and the command goes on. Here every request goes wrong once.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_stumbles_is_asked_again() {
    let trial = Trial::new().await;
    let site = trial.with_a_site_here();
    std::fs::write(site.join("index.html"), b"new").unwrap();
    for how in [Stumble::Status(500), Stumble::HangUp, Stumble::HalfAnswer] {
        for args in [
            &["ls", "s3://box/site"][..],
            &["sync", "site", "s3://box/site/", "--no-trash"],
            &["mv", "s3://box/site/css", "s3://box/styles"],
            &["rm", "-r", "s3://box/styles"],
        ] {
            trial.bucket.stumble(Some(how));
            let done = trial.mux(args, &[]).await;
            assert!(done.status.success(), "{how:?} {args:?}: {}", said(&done));
        }
        let new = trial.bucket.object("site/index.html");
        assert_eq!(new.unwrap(), b"new", "{how:?}");
        let keys = trial.bucket.keys();
        assert!(!keys.iter().any(|key| key.contains("css")), "{keys:?}");
    }
}

/// A copy to a bucket that is cut off leaves there the parts it has sent of
/// a large file. The second run sends the others, and reads no more than
/// those of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_to_a_bucket_that_was_cut_off_sends_the_parts_that_are_missing() {
    const PART: usize = 8 * 1024 * 1024;
    let trial = Trial::new().await;
    let large = [b"some ".as_slice(), &vec![b'x'; 3 * PART]].concat();
    trial.bucket.put("site/large", &large);
    trial.bucket.take_parts(2);
    let copy = ["cp", "s3://box/site/large", "s3://box/copy/"];
    let cut_off = trial.mux(&copy, &[]).await;
    assert_eq!(cut_off.status.code(), Some(1), "{}", said(&cut_off));
    assert_eq!(trial.bucket.object("copy/large"), None);
    let there = trial.bucket.arriving();
    let there = there.iter().map(Vec::len).collect::<Vec<_>>();
    assert_eq!(there, [2], "{}", said(&cut_off));

    trial.bucket.take_all();
    let before = trial.bucket.asked().len();
    let again = trial.mux(&copy, &[]).await;
    assert!(again.status.success(), "{}", said(&again));
    assert!(trial.bucket.object("copy/large").unwrap() == large);
    let asked = &trial.bucket.asked()[before..];
    let sent = asked.iter().map(|asked| asked.sent).max();
    assert_eq!(sent, Some(PART));
    let parts = asked
        .iter()
        .filter(|asked| asked.target.contains("partNumber="));
    assert_eq!(parts.count(), 2, "the parts that were there are kept");
    let told = said(&again);
    assert!(told.contains("that was already there"), "{told}");
}

#[tokio::test(flavor = "multi_thread")]
async fn forced_delete_still_requires_a_complete_source_listing() {
    let trial = Trial::new().await;
    std::fs::create_dir(trial.path("unfinished")).unwrap();
    std::fs::write(trial.path("unfinished/file.mux-part"), b"partial").unwrap();
    let before = trial.bucket.keys();
    let out = trial
        .mux(
            &[
                "sync",
                "unfinished",
                "s3://box/site",
                "--delete",
                "--force",
                "--no-trash",
            ],
            &[],
        )
        .await;
    assert!(!out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("source entries"), "{}", said(&out));
    assert_eq!(trial.bucket.keys(), before);
    assert_eq!(trial.sent_since(0), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_to_a_bucket_updates_the_exact_prefix_and_keeps_a_backup() {
    let trial = Trial::new().await;
    let site = trial.with_a_site_here();
    std::fs::write(site.join("index.html"), b"new").unwrap();
    trial.bucket.put("site/extra", b"safe");
    let sync = ["sync", "site", "s3://box/site/", "--delete", "--json"];
    let before = trial.bucket.keys();
    let plan = trial.mux(&[&sync[..], &["--dry-run"]].concat(), &[]).await;
    assert!(plan.status.success(), "{}", said(&plan));
    assert!(String::from_utf8_lossy(&plan.stdout).contains("\"event\":\"sync_plan\""));
    assert_eq!(before, trial.bucket.keys());
    assert_eq!(trial.sent_since(0), 0);
    let done = trial.mux(&sync, &[]).await;
    assert!(done.status.success(), "{}", said(&done));
    assert_eq!(trial.bucket.object("site/index.html").unwrap(), b"new");
    assert_eq!(trial.bucket.object("site/extra"), None);
    assert_eq!(trial.bucket.object("site-old/index.html").unwrap(), b"old");
    let keys = trial.bucket.keys();
    for (file, old) in [
        ("index.html", b"<h1>mux</h1>\n".as_slice()),
        ("extra", b"safe"),
    ] {
        let saved = keys
            .iter()
            .find(|k| k.starts_with("site/.mux-trash/") && k.ends_with(file))
            .unwrap();
        assert_eq!(trial.bucket.object(saved).unwrap(), old);
    }
    let start = trial.bucket.asked().len();
    let again = trial.mux(&sync, &[]).await;
    assert!(again.status.success(), "{}", said(&again));
    assert!(String::from_utf8_lossy(&again.stdout).contains("\"bytes\":0"));
    assert_eq!(trial.sent_since(start), 0);
    assert_eq!(trial.bucket.keys(), keys);
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_delete_requires_a_complete_transfer_and_explicit_consent() {
    let trial = Trial::new().await;
    let site = trial.with_a_site_here();
    let to = "s3://box/new";
    trial.bucket.put("new/extra", b"not yet");
    let sync = ["sync", "site", to, "--delete", "--no-trash"];
    let stopped = trial.mux(&sync, &[]).await;
    assert!(said(&stopped).contains("--force"), "{}", said(&stopped));
    assert_eq!(trial.bucket.object("new/extra").unwrap(), b"not yet");
    trial.bucket.refuse(Some(507));
    let forced = [&sync[..], &["--force"]].concat();
    let failed = trial.mux(&forced, &[]).await;
    assert!(!failed.status.success());
    assert_eq!(trial.bucket.object("new/extra").unwrap(), b"not yet");
    trial.bucket.refuse(None);
    let copied = trial.mux(&["sync", "site", to], &[]).await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert_eq!(trial.bucket.object("new/extra").unwrap(), b"not yet");
    let removed = trial.mux(&sync, &[]).await;
    assert!(removed.status.success(), "{}", said(&removed));
    assert_eq!(trial.bucket.object("new/extra"), None);
    assert_eq!(
        trial.bucket.object("new/index.html").unwrap(),
        read(&site.join("index.html"))
    );
    assert!(!trial.bucket.keys().iter().any(|k| k.contains(".mux-trash")));
}

#[tokio::test(flavor = "multi_thread")]
async fn syncing_back_excludes_trash_and_refuses_overlapping_prefixes() {
    let trial = Trial::new().await;
    trial.bucket.put("site/.mux-trash/1/old", b"trash");
    let overlap = trial
        .mux(
            &["sync", "s3://box/site", "s3://box/site/sub", "--delete"],
            &[],
        )
        .await;
    assert!(!overlap.status.success());
    assert!(trial.bucket.asked().is_empty());
    let copied = trial.mux(&["sync", "s3://box/site", "local"], &[]).await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert!(!trial.path("local/.mux-trash").exists());
    let file = trial
        .mux(&["sync", "local/index.html", "s3://box/exact"], &[])
        .await;
    assert!(file.status.success(), "{}", said(&file));
    assert_eq!(trial.bucket.object("exact").unwrap(), b"<h1>mux</h1>\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn inspect_and_compare_objects_without_copying_to_a_folder() {
    let trial = Trial::new().await;
    let listed = trial.mux(&["--json", "ls", "s3://box/site"], &[]).await;
    assert!(listed.status.success(), "{}", said(&listed));
    let lines = String::from_utf8(listed.stdout).unwrap();
    assert_eq!(lines.lines().count(), 4);
    assert!(lines.contains("css/main.css"));
    assert_eq!(trial.reads_of(""), 0);
    let bytes = trial.mux(&["cat", "s3://box/site/css/main.css"], &[]).await;
    assert!(bytes.status.success(), "{}", said(&bytes));
    assert_eq!(bytes.stdout, styles());
    let digest = trial.mux(&["hash", "s3://box/site/empty"], &[]).await;
    assert!(digest.status.success(), "{}", said(&digest));
    assert_eq!(
        result(&digest)[0],
        "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let local = trial.with_a_site_here();
    let check = ["check", "site", "s3://box/site", "--json"];
    let matched = trial.mux(&check, &[]).await;
    assert!(matched.status.success(), "{}", said(&matched));
    std::fs::write(local.join("index.html"), b"<h1>bad</h1>\n").unwrap();
    let different = trial.mux(&check, &[]).await;
    assert_eq!(different.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&different.stdout).contains(r#""path":"index.html","equal":false"#)
    );
}

/// The tag S3 gives an object that was sent whole.
fn md5(bytes: &[u8]) -> String {
    let mut hasher = mux::engine::digest::Hasher::new(mux::artifact::DigestKind::Md5);
    hasher.update(bytes);
    let digest = hasher.finish().to_string();
    digest.strip_prefix("md5:").unwrap().to_owned()
}

/// Files are compared with a bucket by the MD5 that is the tag of most
/// objects, and those are not read. A tag that is something else, or the MD5
/// of other bytes, has the object read.
#[tokio::test(flavor = "multi_thread")]
async fn files_are_compared_with_a_bucket_by_the_tags_of_its_objects() {
    let trial = Trial::new().await;
    trial.bucket.tag_with(md5);
    let local = trial.with_a_site_here();
    let sent = ["sync", "site", "s3://box/copy", "--no-trash"];
    let sent = trial.mux(&sent, &[]).await;
    assert!(sent.status.success(), "{}", said(&sent));

    let check = ["check", "site", "s3://box/copy", "--json"];
    let checksum = ["sync", "--checksum", "site", "s3://box/copy", "--no-trash"];
    let from_there = ["cp", "--checksum", "s3://box/copy", "here"];
    std::fs::create_dir(trial.path("here")).unwrap();
    let first = trial.mux(&["cp", "s3://box/copy", "here"], &[]).await;
    assert!(first.status.success(), "{}", said(&first));
    let reads = trial.reads_of("");
    for args in [&check[..], &checksum, &from_there] {
        let output = trial.mux(args, &[]).await;
        assert!(output.status.success(), "{args:?} {}", said(&output));
        assert_eq!(trial.reads_of(""), reads, "{args:?}");
    }

    // The tag says that these are other bytes, and might be something else.
    std::fs::write(local.join("index.html"), b"<h1>bad</h1>\n").unwrap();
    let differs = trial.mux(&check, &[]).await;
    assert_eq!(differs.status.code(), Some(1), "{}", said(&differs));
    assert_eq!(trial.reads_of(""), trial.reads_of("index.html") + reads - 1);
    assert_eq!(trial.reads_of("copy/index.html"), 2);

    // Here the tag is not the MD5 of the bytes, and they are the same.
    trial
        .bucket
        .tag_with(|_| "0123456789abcdef0123456789abcdef".into());
    trial.bucket.put("copy/index.html", b"<h1>bad</h1>\n");
    let same = trial.mux(&check, &[]).await;
    assert!(same.status.success(), "{}", said(&same));
    assert_eq!(trial.reads_of("copy/index.html"), 3);
}

/// The tag S3 gives an object that was sent in parts of `each` bytes.
fn md5_of_parts(bytes: &[u8], each: usize) -> String {
    let kind = mux::artifact::DigestKind::Md5OfParts(each as u64);
    let mut hasher = mux::engine::digest::Hasher::new(kind);
    hasher.update(bytes);
    let digest = hasher.finish().to_string();
    let (_, md5) = digest.rsplit_once(':').unwrap();
    format!("{md5}-{}", bytes.len().div_ceil(each))
}

/// A large object is sent in parts, by mux and by others, and its tag is made
/// of theirs. The file that is here is read for the same tag, however large the
/// parts were, and the object is not.
#[tokio::test(flavor = "multi_thread")]
async fn large_objects_are_compared_by_the_tags_of_their_parts() {
    let trial = Trial::new().await;
    trial.bucket.tag_with(md5);
    let folder = trial.path("large");
    std::fs::create_dir(&folder).unwrap();
    let bytes: Vec<u8> = (0..11_000_000_u32).map(|n| (n % 253) as u8).collect();
    std::fs::write(folder.join("film"), &bytes).unwrap();
    let sync = ["sync", "large", "s3://box/up", "--delete", "--no-trash"];
    let sent = trial.mux(&sync, &[]).await;
    assert!(sent.status.success(), "{}", said(&sent));
    let parts = trial.bucket.asked().into_iter();
    assert_eq!(
        parts.filter(|a| a.target.contains("partNumber=")).count(),
        2
    );

    let check = ["check", "large", "s3://box/up"];
    let same = trial.mux(&check, &[]).await;
    assert!(same.status.success(), "{}", said(&same));
    std::fs::rename(folder.join("film"), folder.join("the film")).unwrap();
    let moved = trial.mux(&sync, &[]).await;
    assert_eq!(moved.stdout, b"move\tthe film\tfrom film\n");
    assert_eq!(trial.reads_of(""), 0);

    // As rclone cuts it.
    trial.bucket.tag_with(|bytes| md5_of_parts(bytes, 5 << 20));
    trial.bucket.put("up/the film", &bytes);
    let same = trial.mux(&check, &[]).await;
    assert!(same.status.success(), "{}", said(&same));
    assert_eq!(trial.reads_of(""), 0);

    // A tag nothing can be made of, and one of other bytes.
    trial
        .bucket
        .tag_with(|bytes| md5_of_parts(bytes, 7_000_000));
    trial.bucket.put("up/the film", &bytes);
    let same = trial.mux(&check, &[]).await;
    assert!(same.status.success(), "{}", said(&same));
    let reads = trial.reads_of("");
    assert!(reads > 0);
    trial.bucket.tag_with(|bytes| md5_of_parts(bytes, 5 << 20));
    let mut others = bytes;
    others[10_999_999] ^= 1;
    trial.bucket.put("up/the film", &others);
    let differs = trial.mux(&check, &[]).await;
    assert_eq!(differs.status.code(), Some(1), "{}", said(&differs));
    assert!(trial.reads_of("") > reads);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_mount_never_hides_existing_files() {
    let trial = Trial::new().await;
    let local = trial.with_a_site_here();
    let failed = trial.mux(&["mount", "s3://box/site", "site"], &[]).await;
    assert!(!failed.status.success());
    assert!(said(&failed).contains("empty directory"));
    assert_eq!(read(&local.join("index.html")), b"<h1>mux</h1>\n");
    assert_eq!(trial.reads_of(""), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_way_sync_detects_changes_in_both_directions_and_stops_on_conflict() {
    let trial = Trial::new().await;
    let site = trial.with_a_site_here();
    let pair = ["sync", "site", "s3://box/site", "--two-way", "--json"];
    let first = trial.mux(&pair, &[]).await;
    assert!(first.status.success(), "{}", said(&first));

    std::fs::write(site.join("index.html"), b"<h1>new</h1>\n").unwrap();
    trial.bucket.put("site/empty", b"now full");
    trial.bucket.put("site/another", b"new");
    let dry = trial.mux(&[&pair[..], &["--dry-run"]].concat(), &[]).await;
    assert!(dry.status.success(), "{}", said(&dry));
    assert_eq!(
        String::from_utf8_lossy(&dry.stdout)
            .matches("sync_plan")
            .count(),
        2
    );
    assert_eq!(
        trial.bucket.object("site/index.html").unwrap(),
        b"<h1>mux</h1>\n"
    );
    assert!(!site.join("another").exists());
    let reverse = ["sync", "--two-way", "s3://box/site/", "./site"];
    let done = trial.mux(&reverse, &[]).await;
    assert!(done.status.success(), "{}", said(&done));
    assert_eq!(
        trial.bucket.object("site/index.html").unwrap(),
        b"<h1>new</h1>\n"
    );
    assert_eq!(read(&site.join("empty")), b"now full");
    assert_eq!(read(&site.join("another")), b"new");

    trial.bucket.put("site/another", b"one");
    std::fs::write(site.join("another"), b"two").unwrap();
    std::fs::write(site.join("unsent"), b"three").unwrap();
    trial.bucket.put("site/unfetched", b"four");
    let conflict = trial.mux(&pair, &[]).await;
    assert!(!conflict.status.success());
    let text = String::from_utf8_lossy(&conflict.stdout);
    assert!(
        text.contains("conflict") && text.contains("another"),
        "{text} {}",
        said(&conflict)
    );
    assert_eq!(trial.bucket.object("site/another").unwrap(), b"one");
    assert_eq!(read(&site.join("another")), b"two");
    assert!(trial.bucket.object("site/unsent").is_none());
    assert!(!site.join("unfetched").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn two_way_sync_never_guesses_the_winner_or_overwrites_an_unknown_file() {
    let trial = Trial::new().await;
    let site = trial.with_a_site_here();
    let pair = ["sync", "site", "s3://box/site", "--two-way"];
    let dry = trial.mux(&[&pair[..], &["--dry-run"]].concat(), &[]).await;
    assert!(dry.status.success(), "{}", said(&dry));
    trial.bucket.put("site/empty", b"other");
    let conflict = trial.mux(&pair, &[]).await;
    assert!(!conflict.status.success());
    assert!(said(&conflict).contains("empty"));
    assert_eq!(read(&site.join("empty")), b"");
    std::fs::remove_file(site.join("empty")).unwrap();
    let restored = trial.mux(&pair, &[]).await;
    assert!(restored.status.success(), "{}", said(&restored));
    assert_eq!(read(&site.join("empty")), b"other");
    std::fs::remove_file(site.join("empty")).unwrap();
    let restored = trial.mux(&pair, &[]).await;
    assert!(restored.status.success(), "{}", said(&restored));
    assert_eq!(read(&site.join("empty")), b"other");
}

const PEER: [&str; 5] = [
    "--no-relay",
    "--listen",
    "127.0.0.1:0",
    "--key",
    "reader.key",
];

#[tokio::test(flavor = "multi_thread")]
async fn ticket_to_cloud_verifies_chunks_and_respects_copy_and_sync_roots() {
    let trial = Trial::new().await;
    let node = common::node().await;
    let (_, ticket) = common::seed(&node, &trial.with_a_site_here());
    let text = ticket.to_string();
    let cp = [&["cp", &text, "s3://box/fetched/"][..], &PEER].concat();
    let dry = trial.mux(&[&cp[..], &["--dry-run"]].concat(), &[]).await;
    assert!(dry.status.success(), "{}", said(&dry));
    assert_eq!(result(&dry)[0], "s3://box/fetched/site");
    assert_eq!(trial.sent_since(0), 0);
    assert!(!trial.path("staging").exists());
    assert!(trial.bucket.object("fetched/site/empty").is_none());
    let copied = trial.mux(&cp, &[]).await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert_eq!(
        result(&copied),
        ["s3://box/fetched/site", "1100013", "verified"]
    );
    assert_eq!(trial.bucket.object("fetched/site/empty").unwrap(), b"");
    assert_eq!(
        trial.bucket.object("fetched/site/index.html").unwrap(),
        b"<h1>mux</h1>\n"
    );
    assert_eq!(
        trial.bucket.object("fetched/site/css/main.css").unwrap(),
        styles()
    );
    // A different file with the right length still has to match the ticket.
    trial
        .bucket
        .put("fetched/site/index.html", b"<h1>old</h1>\n");
    let before = trial.bucket.asked().len();
    let get = [&["get", &text, "s3://box/fetched", "--json"][..], &PEER].concat();
    let repaired = trial.mux(&get, &[]).await;
    assert!(repaired.status.success(), "{}", said(&repaired));
    let output = String::from_utf8(repaired.stdout).unwrap();
    let done: serde_json::Value = serde_json::from_str(output.lines().last().unwrap()).unwrap();
    assert_eq!(done["path"], "s3://box/fetched/site");
    assert_eq!(done["fetched"], 13);
    assert_eq!(done["kept"], 1_100_000);
    assert_eq!(trial.sent_since(before), 1);
    assert_eq!(
        trial.bucket.object("fetched/site/index.html").unwrap(),
        b"<h1>mux</h1>\n"
    );
    let sync = [&["sync", &text, "s3://box/synced/"][..], &PEER].concat();
    let synced = trial.mux(&sync, &[]).await;
    assert!(synced.status.success(), "{}", said(&synced));
    assert_eq!(
        trial.bucket.object("synced/css/main.css").unwrap(),
        styles()
    );
    assert!(trial.bucket.object("synced/site/css/main.css").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_to_cloud_only_confirms_after_upload_and_reuses_staging() {
    use mux::swarm::{Access, Guests};
    use std::time::Duration;
    use tokio::time::timeout;

    let trial = Trial::new().await;
    let node = common::node().await;
    let once = Access {
        guests: Guests::first(1),
        ..Access::new()
    };
    let source = trial.with_a_site_here().join("css/main.css");
    let (artifact, ticket) = common::seed_for(&node, &source, once);
    let share = node.share(artifact.content_id()).unwrap();
    let text = ticket.to_string();
    let cp = [&["cp", &text, "s3://box/incoming/", "--json"][..], &PEER].concat();
    let dry = trial.mux(&[&cp[..], &["--dry-run"]].concat(), &[]).await;
    assert!(dry.status.success(), "{}", said(&dry));
    let plan: serde_json::Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(plan["event"], "plan");
    assert_eq!(plan["path"], "s3://box/incoming/main.css");
    assert_eq!(share.uploaded_bytes(), 0);
    assert!(
        timeout(Duration::from_millis(50), share.fetched_by(1))
            .await
            .is_err()
    );

    trial.bucket.refuse(Some(507));
    let failed = trial.mux(&cp, &[]).await;
    assert!(!failed.status.success(), "{}", said(&failed));
    assert!(trial.bucket.object("incoming/main.css").is_none());
    assert!(!said(&failed).contains("secret="));
    let sent = share.uploaded_bytes();
    assert!(sent > 0);
    assert!(
        timeout(Duration::from_millis(50), share.fetched_by(1))
            .await
            .is_err()
    );

    trial.bucket.refuse(None);
    let resumed = trial.mux(&cp, &[]).await;
    assert!(resumed.status.success(), "{}", said(&resumed));
    let rows: Vec<serde_json::Value> = std::str::from_utf8(&resumed.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows[0]["event"], "start");
    assert!(
        rows.iter()
            .any(|r| r["event"] == "file" && r["path"] == plan["path"])
    );
    let done = rows.last().unwrap();
    assert_eq!(done["event"], "done");
    assert_eq!(done["path"], plan["path"]);
    assert_eq!(done["checked"], "verified");
    assert_eq!(done["fetched"], 0);
    assert_eq!(done["kept"], 1_100_000);
    assert_eq!(share.uploaded_bytes(), sent);
    assert_eq!(trial.bucket.object("incoming/main.css").unwrap(), styles());
    timeout(Duration::from_secs(3), share.fetched_by(1))
        .await
        .expect("the one-time sender is still waiting");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ticket_to_cloud_reports_links_the_store_cannot_represent() {
    let trial = Trial::new().await;
    let node = common::node().await;
    let site = trial.with_a_site_here();
    std::os::unix::fs::symlink("index.html", site.join("link")).unwrap();
    let (_, ticket) = common::seed(&node, &site);
    let text = ticket.to_string();
    let cp = [&["cp", &text, "s3://box/incoming/"][..], &PEER].concat();
    let copied = trial.mux(&cp, &[]).await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert!(
        said(&copied).contains("left out 1 link"),
        "{}",
        said(&copied)
    );
    assert!(trial.bucket.object("incoming/site/link").is_none());
    let again = trial.mux(&[&cp[..], &["--json"]].concat(), &[]).await;
    assert!(again.status.success(), "{}", said(&again));
    let output = String::from_utf8(again.stdout).unwrap();
    let done: serde_json::Value = serde_json::from_str(output.lines().last().unwrap()).unwrap();
    assert_eq!(done["skipped_links"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_to_cloud_rejects_invalid_options_before_joining_a_transfer() {
    let trial = Trial::new().await;
    let node = common::node().await;
    let (_, ticket) = common::seed(&node, &trial.with_a_site_here());
    let text = ticket.to_string();
    for (to, flags) in [
        ("s3://box/renamed", &[][..]),
        ("s3://box/incoming/", &["--seed"]),
        (
            "gdrive://Incoming/",
            &["--mirror", "https://example.org/file"],
        ),
        (
            "s3://box/incoming/",
            &["--hash", &format!("sha256:{}", "00".repeat(32))],
        ),
    ] {
        let args = [&["cp", &text, to, "--json"][..], &PEER, flags].concat();
        let failed = trial.mux(&args, &[]).await;
        assert_eq!(failed.status.code(), Some(2), "{to} {}", said(&failed));
        let error: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
        assert_eq!(error["event"], "error");
        assert!(!said(&failed).contains("secret="));
        assert!(!error.to_string().contains("secret="));
    }
    assert!(!trial.path("reader.key").exists());
    assert!(!trial.path("staging").exists());
    assert_eq!(trial.sent_since(0), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_to_cloud_refusal_leaves_the_destination_untouched() {
    use mux::swarm::{Access, Guests};
    let trial = Trial::new().await;
    let node = common::node().await;
    let access = Access {
        guests: Guests::only(vec![node.node_id()]),
        ..Access::new()
    };
    let (_, ticket) = common::seed_for(&node, &trial.with_a_site_here(), access);
    let text = ticket.to_string();
    let cp = [&["cp", &text, "s3://box/incoming/", "--json"][..], &PEER].concat();
    let refused = trial.mux(&cp, &[]).await;
    assert_eq!(refused.status.code(), Some(7), "{}", said(&refused));
    let error: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(error["kind"], "refused");
    assert!(!error.to_string().contains("secret="));
    assert!(!trial.path("staging").exists());
    assert!(trial.bucket.asked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn implicit_directories_cannot_hide_a_mass_deletion() {
    let trial = Trial::new().await;
    std::fs::create_dir(trial.path("empty")).unwrap();
    trial.bucket.put("deep/nested/folder/only", b"important");
    let plan = trial
        .mux(
            &[
                "sync",
                "empty",
                "s3://box/deep",
                "--delete",
                "--dry-run",
                "--json",
            ],
            &[],
        )
        .await;
    assert!(plan.status.success());
    let output = String::from_utf8_lossy(&plan.stdout);
    let summary: serde_json::Value = serde_json::from_str(output.lines().last().unwrap()).unwrap();
    assert!(
        summary["stopped"]
            .as_str()
            .is_some_and(|s| s.contains("--force")),
        "{output}"
    );
    let stopped = trial
        .mux(
            &["sync", "empty", "s3://box/deep", "--delete", "--no-trash"],
            &[],
        )
        .await;
    assert!(said(&stopped).contains("--force"), "{}", said(&stopped));
    assert_eq!(
        trial.bucket.object("deep/nested/folder/only").unwrap(),
        b"important"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn mount_rejects_a_bad_target_before_contacting_the_source() {
    let trial = Trial::new().await;
    std::fs::create_dir(trial.path("empty")).unwrap();
    std::os::unix::fs::symlink(trial.path("empty"), trial.path("alias")).unwrap();
    std::fs::write(trial.path("file"), b"preserve").unwrap();
    for path in ["absent", "file", "alias", "alias/"] {
        let failed = trial
            .mux(&["mount", "s3://box/site", path, "--json"], &[])
            .await;
        assert!(!failed.status.success(), "{path}");
        let error: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
        assert_eq!(error["event"], "error");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("empty directory"),
            "{path} {error}"
        );
        assert!(trial.bucket.asked().is_empty(), "{path}");
    }
    assert_eq!(read(&trial.path("file")), b"preserve");
    assert!(
        std::fs::read_dir(trial.path("empty"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn filters_skip_cloud_objects_and_protect_them_during_sync() {
    let trial = Trial::new().await;
    let copied = trial
        .mux(&["cp", "s3://box/site", "out/", "--exclude", "css/"], &[])
        .await;
    assert!(copied.status.success(), "{}", said(&copied));
    assert!(!trial.path("out/site/css").exists());
    assert_eq!(trial.reads_of("/css/main.css"), 0);
    let site = trial.with_a_site_here();
    trial.bucket.put("dest/old/keep.tmp", b"protected");
    trial.bucket.put("dest/old/remove", b"old");
    let args = [
        "sync",
        site.to_str().unwrap(),
        "s3://box/dest/",
        "--delete",
        "--exclude",
        "css/",
        "--exclude",
        "*.tmp",
        "--force",
        "--no-trash",
        "--json",
    ];
    let synced = trial.mux(&args, &[]).await;
    assert!(synced.status.success(), "{}", said(&synced));
    assert!(trial.bucket.object("dest/old/remove").is_none());
    assert!(trial.bucket.object("dest/css/main.css").is_none());
    assert_eq!(
        trial.bucket.object("dest/old/keep.tmp").unwrap(),
        b"protected"
    );
    assert!(
        !trial
            .bucket
            .asked()
            .iter()
            .any(|a| a.target.ends_with("old/keep.tmp"))
    );
    let cleared = trial
        .mux(&[&args[..], &["--delete-excluded"]].concat(), &[])
        .await;
    assert!(cleared.status.success(), "{}", said(&cleared));
    assert!(trial.bucket.object("dest/old/keep.tmp").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn two_way_delete_and_keep_both_work_with_cloud_storage() {
    let trial = Trial::new().await;
    let site = trial.with_a_site_here();
    let base = ["sync", "site", "s3://box/site", "--two-way"];
    let first = trial.mux(&base, &[]).await;
    assert!(first.status.success(), "{}", said(&first));

    // Delete one local file and one cloud object; both propagate under --delete.
    std::fs::remove_file(site.join("empty")).unwrap();
    trial.bucket.put("site/added", b"fresh");
    let deleted = trial.mux(&[&base[..], &["--delete"]].concat(), &[]).await;
    assert!(deleted.status.success(), "{}", said(&deleted));
    assert!(trial.bucket.object("site/empty").is_none());
    assert_eq!(read(&site.join("added")), b"fresh");

    // Edit both sides and converge with --conflict keep-both.
    std::fs::write(site.join("added"), b"local-edit").unwrap();
    trial.bucket.put("site/added", b"cloud-edit");
    let kept = trial
        .mux(
            &[&base[..], &["--delete", "--conflict", "keep-both"]].concat(),
            &[],
        )
        .await;
    assert!(kept.status.success(), "{}", said(&kept));
    let local_main = read(&site.join("added"));
    let cloud_main = trial.bucket.object("site/added").unwrap();
    assert_eq!(local_main, cloud_main);
    let conflict_file = std::fs::read_dir(&site)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .find(|name| name.starts_with("added.conflict-"))
        .expect("conflict copy on local disk");
    let local_copy = read(&site.join(&conflict_file));
    let cloud_copy = trial
        .bucket
        .object(&format!("site/{conflict_file}"))
        .expect("conflict copy in bucket");
    assert_eq!(local_copy, cloud_copy);
    assert_ne!(local_main, local_copy);

    let again = trial
        .mux(
            &[&base[..], &["--delete", "--conflict", "keep-both"]].concat(),
            &[],
        )
        .await;
    assert!(again.status.success(), "{}", said(&again));
    assert!(again.stdout.is_empty(), "{}", said(&again));
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_sync_supports_checksum_compare_modes_and_caches_two_way_etags() {
    let trial = Trial::new().await;
    let dir = trial.path("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("note.txt"), b"AAAA").unwrap();
    std::fs::write(dir.join("stay.txt"), b"keep").unwrap();

    // Upload initial folder to S3.
    let init = trial
        .mux(&["sync", "work", "s3://box/work", "--no-trash"], &[])
        .await;
    assert!(init.status.success(), "{}", said(&init));

    // Overwrite local note.txt with same size and same mtime, different bytes.
    let mtime = std::fs::metadata(dir.join("note.txt"))
        .unwrap()
        .modified()
        .unwrap();
    std::fs::write(dir.join("note.txt"), b"BBBB").unwrap();
    std::fs::File::options()
        .write(true)
        .open(dir.join("note.txt"))
        .unwrap()
        .set_modified(mtime)
        .unwrap();

    // Default sync skips (same size & mtime); --checksum replaces on S3.
    let skipped = trial
        .mux(&["sync", "work", "s3://box/work", "--no-trash"], &[])
        .await;
    assert!(skipped.status.success(), "{}", said(&skipped));
    assert_eq!(trial.bucket.object("work/note.txt").unwrap(), b"AAAA");

    let checked = trial
        .mux(
            &["sync", "--checksum", "work", "s3://box/work", "--no-trash"],
            &[],
        )
        .await;
    assert!(checked.status.success(), "{}", said(&checked));
    assert_eq!(trial.bucket.object("work/note.txt").unwrap(), b"BBBB");

    // Two-way sync caches S3 ETags so unchanged runs download 0 bytes from S3.
    let two_way = ["sync", "work", "s3://box/work", "--two-way"];
    let first = trial.mux(&two_way, &[]).await;
    assert!(first.status.success(), "{}", said(&first));

    let reads_before = trial.reads_of("");
    let second = trial.mux(&two_way, &[]).await;
    assert!(second.status.success(), "{}", said(&second));
    assert_eq!(
        trial.reads_of(""),
        reads_before,
        "second two-way sync should not re-download unchanged S3 objects"
    );

    // Upload a brand-new local file via two-way sync; the next run must still
    // read 0 bytes because PutObject's ETag was captured atomically on upload.
    std::fs::write(dir.join("brand_new.txt"), b"fresh-upload").unwrap();
    let uploaded = trial.mux(&two_way, &[]).await;
    assert!(uploaded.status.success(), "{}", said(&uploaded));
    assert_eq!(
        trial.bucket.object("work/brand_new.txt").unwrap(),
        b"fresh-upload"
    );
    let reads_after_upload = trial.reads_of("");
    let steady = trial.mux(&two_way, &[]).await;
    assert!(steady.status.success(), "{}", said(&steady));
    assert_eq!(
        trial.reads_of(""),
        reads_after_upload,
        "newly uploaded S3 object should not be re-downloaded on the next run"
    );

    // A same-size S3 edit changes ETag -> detected and pulled to local.
    trial.bucket.put("work/note.txt", b"CCCC");
    let third = trial.mux(&two_way, &[]).await;
    assert!(third.status.success(), "{}", said(&third));
    assert_eq!(read(&dir.join("note.txt")), b"CCCC");

    // Passing --checksum with --two-way bypasses the ETag cache and re-reads S3.
    let reads_before_forced = trial.reads_of("work/note.txt");
    let forced = trial
        .mux(&[&two_way[..], &["--checksum"]].concat(), &[])
        .await;
    assert!(forced.status.success(), "{}", said(&forced));
    assert!(
        trial.reads_of("work/note.txt") > reads_before_forced,
        "--two-way --checksum must bypass cached ETags"
    );
}

/// The bucket says that an object is the file that was moved, and copies it to
/// where that is now. It is neither sent nor fetched.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_moved_in_the_source_is_moved_in_a_bucket() {
    let trial = Trial::new().await;
    trial.bucket.tag_with(md5);
    let site = trial.with_a_site_here();
    let one_way = ["sync", "site", "s3://box/up", "--delete"];
    let two_way = ["sync", "site", "s3://box/up", "--delete", "--two-way"];
    let first = trial.mux(&one_way, &[]).await;
    assert!(first.status.success(), "{}", said(&first));
    for (sync, from, to) in [
        (&one_way[..], "css/main.css", "styles/all.css"),
        (&two_way[..], "styles/all.css", "css/again.css"),
    ] {
        if sync == two_way {
            // The first time everything is compared.
            let compared = trial.mux(sync, &[]).await;
            assert!(compared.status.success(), "{}", said(&compared));
        }
        std::fs::create_dir_all(site.join(to).parent().unwrap()).unwrap();
        std::fs::rename(site.join(from), site.join(to)).unwrap();
        let (before, reads) = (trial.bucket.asked().len(), trial.reads_of(".css"));
        let moved = trial.mux(sync, &[]).await;
        assert!(moved.status.success(), "{}", said(&moved));
        let steps = String::from_utf8_lossy(&moved.stdout).into_owned();
        assert_eq!(steps, format!("move\t{to}\tfrom {from}\n"));
        assert_eq!(trial.sent_since(before), 0);
        // What is removed is read once more before a two-way sync.
        assert!(trial.reads_of(".css") == reads || sync == two_way);
        assert_eq!(trial.bucket.object(&format!("up/{to}")), Some(styles()));
        assert_eq!(trial.bucket.object(&format!("up/{from}")), None);
        // It kept its time, and which version it is was not lost either.
        let reads = trial.reads_of(".css");
        let again = trial.mux(sync, &[]).await;
        assert!(again.status.success(), "{}", said(&again));
        assert_eq!(again.stdout, b"");
        assert_eq!(trial.reads_of(".css"), reads);
    }
    let keys = trial.bucket.keys();
    assert!(
        !keys.iter().any(|key| key.contains(".mux-trash")),
        "{keys:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_file_management_and_server_side_move_work() {
    let trial = Trial::new().await;

    // du, tree, mkdir, touch, rmdir on S3 bucket.
    let du = trial
        .mux(&["du", "s3://box/site", "--exclude", "css/", "--json"], &[])
        .await;
    assert!(du.status.success(), "{}", said(&du));
    let size: serde_json::Value = serde_json::from_slice(&du.stdout).unwrap();
    assert_eq!(size["event"], "size");
    assert_eq!(size["files"], 2);

    let tree = trial
        .mux(&["tree", "s3://box/site", "--max-depth", "1"], &[])
        .await;
    assert!(tree.status.success(), "{}", said(&tree));
    let shown = String::from_utf8_lossy(&tree.stdout);
    let shown: Vec<_> = shown.lines().collect();
    assert_eq!(shown, ["site/", "├── css/", "├── empty", "└── index.html"]);

    assert!(
        trial
            .mux(&["mkdir", "s3://box/dir"], &[])
            .await
            .status
            .success()
    );
    assert!(
        trial
            .mux(&["rmdir", "s3://box/dir"], &[])
            .await
            .status
            .success()
    );

    let touched = trial.mux(&["touch", "s3://box/note.txt"], &[]).await;
    assert!(touched.status.success(), "{}", said(&touched));
    assert_eq!(trial.bucket.object("note.txt").unwrap(), b"");

    // Server-side mv inside the same S3 bucket downloads 0 bytes!
    let reads_before = trial.reads_of("");
    let moved = trial
        .mux(
            &["mv", "s3://box/site/index.html", "s3://box/moved.html"],
            &[],
        )
        .await;
    assert!(moved.status.success(), "{}", said(&moved));
    assert_eq!(trial.reads_of(""), reads_before);
    assert!(trial.bucket.object("site/index.html").is_none());
    assert_eq!(
        trial.bucket.object("moved.html").unwrap(),
        b"<h1>mux</h1>\n"
    );

    // Cross-place mv local -> S3 (preserving any symlink S3 cannot store) and S3 -> local.
    std::fs::create_dir_all(trial.path("send")).unwrap();
    std::fs::write(trial.path("send/a.txt"), b"payload").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("a.txt", trial.path("send/link")).unwrap();
    let up = trial.mux(&["mv", "send", "s3://box/uploaded/"], &[]).await;
    assert!(up.status.success(), "{}", said(&up));
    assert_eq!(
        trial.bucket.object("uploaded/send/a.txt").unwrap(),
        b"payload"
    );
    assert!(!trial.path("send/a.txt").exists());
    #[cfg(unix)]
    assert!(trial.path("send/link").symlink_metadata().is_ok());

    let down = trial
        .mux(&["mv", "s3://box/moved.html", "fetched.html"], &[])
        .await;
    assert!(down.status.success(), "{}", said(&down));
    assert!(trial.bucket.object("moved.html").is_none());
    assert_eq!(read(&trial.path("fetched.html")), b"<h1>mux</h1>\n");

    // rm -r --exclude keeps excluded S3 objects.
    let rm = trial
        .mux(&["rm", "-r", "s3://box/site", "--exclude", "*.css"], &[])
        .await;
    assert!(rm.status.success(), "{}", said(&rm));
    assert!(trial.bucket.object("site/empty").is_none());
    assert!(trial.bucket.object("site/css/main.css").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn folders_made_in_a_bucket_go_where_what_is_in_them_goes() {
    let trial = Trial::new().await;
    let keys = || {
        let mut keys = trial.bucket.keys();
        keys.retain(|key| !key.starts_with("site"));
        keys
    };
    let run = async |args: &[&str]| {
        let out = trial.mux(args, &[]).await;
        assert!(out.status.success(), "{}", said(&out));
        let lines = String::from_utf8(out.stdout).unwrap();
        lines.lines().map(str::to_owned).collect::<Vec<_>>()
    };
    for folder in ["alone", "a", "a/empty", "a/empty/deep"] {
        run(&["mkdir", &format!("s3://box/{folder}")]).await;
    }
    trial.bucket.put("a/file", b"x");
    trial.bucket.put("a/named/file", b"x");

    // What would be done is said, and then done.
    let mv = ["mv", "s3://box/a", "s3://box/b"];
    let moved = [
        "move\ts3://box/a/\ts3://box/b/",
        "move\ts3://box/a/empty/\ts3://box/b/empty/",
        "move\ts3://box/a/empty/deep/\ts3://box/b/empty/deep/",
        "move\ts3://box/a/file\ts3://box/b/file",
        "move\ts3://box/a/named/file\ts3://box/b/named/file",
    ];
    assert_eq!(run(&[&mv[..], &["--dry-run"]].concat()).await, moved);
    assert_eq!(keys().len(), 6);
    assert_eq!(run(&mv).await, moved);
    let there = [
        "alone/",
        "b/",
        "b/empty/",
        "b/empty/deep/",
        "b/file",
        "b/named/file",
    ];
    assert_eq!(keys(), there);
    run(&["mv", "s3://box/alone", "s3://box/other"]).await;
    assert_eq!(keys()[5], "other/");

    // No request is made for a folder that only names tell of.
    let before = trial.bucket.asked().len();
    let removed = run(&["rm", "-r", "s3://box/b"]).await;
    let asked = trial.bucket.asked().split_off(before);
    let asked = asked.iter().filter(|asked| asked.method == "DELETE");
    assert_eq!(asked.count(), 5);
    assert_eq!(
        removed,
        [
            "remove\ts3://box/b/named/file",
            "remove\ts3://box/b/file",
            "remove\ts3://box/b/empty/deep",
            "remove\ts3://box/b/empty",
            "remove\ts3://box/b",
        ]
    );
    assert_eq!(keys(), ["other/"]);
    let only = ["rm", "-r", "s3://box/other"];
    assert_eq!(
        run(&[&only[..], &["--dry-run"]].concat()).await,
        ["remove\ts3://box/other"]
    );
    assert_eq!(keys(), ["other/"]);
    run(&only).await;
    assert_eq!(keys(), Vec::<String>::new());

    // What syncs took away goes with the rest.
    trial.bucket.put("synced/file", b"x");
    trial.bucket.put("synced/.mux-trash/1.0/old", b"x");
    let whole = run(&["rm", "-r", "s3://box/synced"]).await;
    assert!(whole.contains(&"remove\ts3://box/synced/.mux-trash/1.0/old".to_owned()));
    assert_eq!(keys(), Vec::<String>::new());

    // Something that is kept keeps the folder it is in.
    run(&["mkdir", "s3://box/kept"]).await;
    trial.bucket.put("kept/a.txt", b"x");
    trial.bucket.put("kept/b.md", b"x");
    run(&["rm", "-r", "s3://box/kept", "--exclude", "*.md"]).await;
    assert_eq!(keys(), ["kept/", "kept/b.md"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_filters_copy_links_and_backup_dir_work() {
    let trial = Trial::new().await;
    trial.bucket.put("data/small.txt", b"ab");
    trial.bucket.put("data/big.bin", &vec![b'z'; 4096]);

    // Size filter on S3 listing.
    let ls = trial
        .mux(&["ls", "s3://box/data", "--min-size", "1K"], &[])
        .await;
    assert!(ls.status.success(), "{}", said(&ls));
    let out = String::from_utf8(ls.stdout).unwrap();
    assert!(out.contains("big.bin"), "{out}");
    assert!(!out.contains("small.txt"), "{out}");

    // Sync local folder with internal + external symlinks into S3:
    // internal link is refused without -L (hinting --copy-links); with -L both targets upload!
    #[cfg(unix)]
    {
        std::fs::create_dir_all(trial.path("ext")).unwrap();
        std::fs::write(trial.path("ext/real.txt"), b"from-external").unwrap();
        std::fs::create_dir_all(trial.path("src")).unwrap();
        std::fs::write(trial.path("src/inside.txt"), b"from-internal").unwrap();
        std::os::unix::fs::symlink("inside.txt", trial.path("src/internal.txt")).unwrap();
        std::os::unix::fs::symlink(trial.path("ext/real.txt"), trial.path("src/linked.txt"))
            .unwrap();
        let no_follow = trial.mux(&["sync", "src", "s3://box/dst"], &[]).await;
        assert!(!no_follow.status.success());
        assert!(
            said(&no_follow).contains("--copy-links"),
            "{}",
            said(&no_follow)
        );

        let follow = trial.mux(&["sync", "-L", "src", "s3://box/dst"], &[]).await;
        assert!(follow.status.success(), "{}", said(&follow));
        assert_eq!(
            trial.bucket.object("dst/internal.txt").unwrap(),
            b"from-internal"
        );
        assert_eq!(
            trial.bucket.object("dst/linked.txt").unwrap(),
            b"from-external"
        );
    }

    // --backup-dir and --suffix on S3 sync --delete use server-side copies (0 downloads).
    std::fs::create_dir_all(trial.path("next")).unwrap();
    std::fs::write(trial.path("next/small.txt"), b"updated-content").unwrap();
    let reads_before = trial.reads_of("");
    let synced = trial
        .mux(
            &[
                "sync",
                "next",
                "s3://box/data",
                "--delete",
                "--force",
                "--backup-dir",
                "s3://box/archive",
                "--suffix",
                ".old",
            ],
            &[],
        )
        .await;
    assert!(synced.status.success(), "{}", said(&synced));
    assert_eq!(trial.reads_of(""), reads_before);
    assert_eq!(
        trial.bucket.object("data/small.txt").unwrap(),
        b"updated-content"
    );
    assert!(trial.bucket.object("data/big.bin").is_none());
    assert_eq!(trial.bucket.object("archive/small.txt.old").unwrap(), b"ab");
    assert_eq!(
        trial.bucket.object("archive/big.bin.old").unwrap().len(),
        4096
    );
}

/// The address is all that is on standard output, and whoever has it needs
/// nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_to_an_object_is_fetched_by_someone_with_no_key() {
    let trial = Trial::new().await;
    trial.bucket.put("out/a film", &styles());
    trial.bucket.lock();
    let keys = [
        ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
        ("AWS_SECRET_ACCESS_KEY", "an example of a key"),
    ];
    let film = "s3://box/out/a film";
    let given = trial.mux(&["link", film, "--expires", "2h"], &keys).await;
    assert!(given.status.success(), "{}", said(&given));
    let url = String::from_utf8(given.stdout.clone()).unwrap();
    let url = url.trim_end();
    assert!(url.contains("X-Amz-Expires=7200"), "{url}");
    assert!(said(&given).starts_with("until    2"), "{}", said(&given));
    let fetched = trial.mux(&["cp", url, "film"], &[]).await;
    assert!(fetched.status.success(), "{}", said(&fetched));
    assert_eq!(std::fs::read(trial.path("film")).unwrap(), styles());

    let given = trial.mux(&["link", film, "--json"], &keys).await;
    let line: serde_json::Value = serde_json::from_slice(&given.stdout).unwrap();
    assert_eq!(
        (&line["event"], &line["place"]),
        (&"link".into(), &film.into())
    );
    assert!(line["until"].as_str().unwrap().ends_with('Z'), "{line}");

    let back = trial.mux(&["link", film, "--remove"], &keys).await;
    assert_eq!(back.status.code(), Some(1), "{}", said(&back));
    let none = trial.mux(&["link", "s3://box/none"], &keys).await;
    assert_eq!(none.status.code(), Some(3), "{}", said(&none));
    let no_key = trial.mux(&["link", film], &[]).await;
    assert!(said(&no_key).contains("AWS_ACCESS_KEY_ID"));
    // What is here and what is encrypted is given away in other ways.
    let password = [("MUX_CRYPT_PASSWORD", "potato")];
    for place in ["film", "crypt:s3://box/out//film"] {
        let other = trial.mux(&["link", place], &password).await;
        assert_eq!(other.status.code(), Some(2), "{place} {}", said(&other));
        assert!(said(&other).contains("mux send"), "{}", said(&other));
    }
}
