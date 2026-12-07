//! Drives the real binary against a store of objects. The store is this
//! test: a bucket that speaks as S3 does, which the binary is told of in
//! `AWS_ENDPOINT_URL`, as it is told of any store that is not Amazon's.
#![cfg(feature = "cloud")]

// The bucket: shared with the tests of the cloud crate.
#[path = "../../cloud/src/tests/bucket.rs"]
mod bucket;

use bucket::Bucket;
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

    /// Runs `mux` with `args` in the trial's folder, away from the thread
    /// that serves. It is told where the bucket is and `more`, and nothing
    /// of the keys of whoever runs the tests.
    async fn mux(&self, args: &[&str], more: &[(&str, &str)]) -> Output {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .stdin(Stdio::null())
            .current_dir(self.tmp.path())
            .env("AWS_ENDPOINT_URL", self.bucket.endpoint())
            .env("AWS_SHARED_CREDENTIALS_FILE", self.path("no-credentials"))
            .env("AWS_CONFIG_FILE", self.path("no-config"));
        for name in [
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

    let to_a_bucket = trial.mux(&["cp", "site-here", "s3://box/new"], &[]).await;
    assert_eq!(to_a_bucket.status.code(), Some(2), "{}", said(&to_a_bucket));
}
