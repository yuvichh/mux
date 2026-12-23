//! Drives the real binary on encrypted places: a folder here, one on a
//! machine reached by SSH, and one in a bucket. What was made by rclone is
//! read, and what mux makes has the same names and the same shape.

#[cfg(feature = "cloud")]
#[allow(dead_code, reason = "shared with the tests of the cloud crate")]
#[path = "../../cloud/src/tests/bucket.rs"]
mod bucket;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A folder to work in, with a small site in it: `site/index.html`,
/// `site/css/main.css`, and `site/empty`.
struct Trial {
    tmp: tempfile::TempDir,
}

/// The rule of a style sheet, over more than two of the blocks that are
/// encrypted at a time.
fn styles() -> Vec<u8> {
    b"p { color: teal }\n".repeat(8_000)
}

impl Trial {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let site = tmp.path().join("site");
        fs::create_dir_all(site.join("css")).unwrap();
        fs::write(site.join("index.html"), b"<h1>mux</h1>\n").unwrap();
        fs::write(site.join("css/main.css"), styles()).unwrap();
        fs::write(site.join("empty"), b"").unwrap();
        Self { tmp }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// mux in the trial's folder, with a password and none of the user's
    /// own logins or keys.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mux"));
        command
            .args(args)
            .stdin(Stdio::null())
            .current_dir(self.tmp.path())
            .env("MUX_CRYPT_PASSWORD", "potato")
            .env_remove("MUX_CRYPT_PASSWORD2")
            .env("MUX_STAGING", self.path("staging"))
            .env("MUX_LOGINS", self.path("no-logins"))
            .env("MUX_KEY", self.path("key"));
        command
    }

    fn mux(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// What a command that must succeed writes, line by line.
    #[track_caller]
    fn ok(&self, args: &[&str]) -> Vec<String> {
        lines(&self.mux(args))
    }

    /// The message of a command that must be refused, with the number it
    /// ends with.
    #[track_caller]
    fn refused(&self, args: &[&str]) -> (i32, String) {
        let output = self.mux(args);
        assert!(!output.status.success(), "{args:?} was not refused");
        (output.status.code().unwrap(), said(&output))
    }

    /// The paths under `folder` in the trial's folder, in order.
    fn on_disk(&self, folder: &str) -> Vec<String> {
        fn walk(root: &Path, at: &Path, found: &mut Vec<String>) {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                found.push(name.replace(std::path::MAIN_SEPARATOR, "/"));
                if path.is_dir() {
                    walk(root, &path, found);
                }
            }
        }
        let (root, mut found) = (self.path(folder), Vec::new());
        walk(&root, &root, &mut found);
        found.sort();
        found
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[track_caller]
fn lines(output: &Output) -> Vec<String> {
    assert!(output.status.success(), "{}", said(output));
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    text.lines().map(str::to_owned).collect()
}

/// What a sync says it did, but for the time of the folder itself. Whether
/// that differs is a matter of the second things were done in.
#[track_caller]
fn changes(output: &Output) -> Vec<String> {
    let mut lines = lines(output);
    lines.retain(|line| line != "touch\t.");
    lines
}

/// What `mux ls` says of the site, once it is at the top of a place.
const SITE: [&str; 4] = [
    "folder\t0\tcss",
    "file\t144000\tcss/main.css",
    "file\t0\tempty",
    "file\t13\tindex.html",
];

/// Written by rclone 1.76.1, with `potato` and `sausage` for passwords and
/// everything else as it is unless told.
const BY_RCLONE: [(&str, &str); 3] = [
    (
        "l9pvd1dsuj2pgjingfnur05mfs/e1lq3vq3m99jlv0nkv83lmebb8",
        "UkNMT05FAADZ6q6jtFJM7C3MHaQH3jC0duFqzzVo2OJT18WPtHm2837cFcTxkV7exI8KHLA=",
    ),
    (
        "m8k7294vb7n4tpp53s7luhckb8",
        "UkNMT05FAAD5qpf8PZauq8FiLN7+zLl8kyQo9g9tGrM=",
    ),
    (
        "mljvute7i7vrcqj5rc4sutq5sk-v2001-02-03-040506-123",
        "UkNMT05FAAB8+Ur7rzkhG/6CGotOPiRstYmGCWTbmaLISrD1S8wOv3mZxn/cffBK8BrcKw==",
    ),
];

#[test]
fn a_folder_rclone_encrypted_is_read() {
    let trial = Trial::new();
    for (name, bytes) in BY_RCLONE {
        let path = trial.path("theirs").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, STANDARD.decode(bytes).unwrap()).unwrap();
    }
    let mux = |args: &[&str]| {
        let mut command = trial.command(args);
        command.env("MUX_CRYPT_PASSWORD2", "sausage");
        command.output().unwrap()
    };
    assert_eq!(
        lines(&mux(&["ls", "crypt:theirs"])),
        [
            "folder\t0\t2026 été",
            "file\t5\t2026 été/beach.jpg",
            "file\t0\tempty",
            "file\t4\treport-v2001-02-03-040506-123.txt",
        ]
    );
    // It takes room where it is.
    let room = |place| mux(&["df", place]).stdout;
    let (sealed, plain) = (room("crypt:theirs"), room("theirs"));
    let total = |line: &[u8]| line.split(|&b| b == b'\t').next().map(<[u8]>::to_vec);
    assert_eq!(total(&sealed), total(&plain));
    assert!(sealed.ends_with(b"\tcrypt:theirs\n"));

    let beach = mux(&["cat", "crypt:theirs//2026 été/beach.jpg"]);
    assert_eq!(beach.stdout, b"sand\n", "{}", said(&beach));
    // What is added has the name rclone would look for.
    lines(&mux(&[
        "mv",
        "crypt:theirs//empty",
        "crypt:theirs//2026 été/",
    ]));
    assert!(
        trial
            .path("theirs/l9pvd1dsuj2pgjingfnur05mfs/m8k7294vb7n4tpp53s7luhckb8")
            .exists()
    );
}

#[test]
fn a_folder_goes_into_an_encrypted_one_and_comes_back() {
    let trial = Trial::new();
    let told = trial.ok(&["--json", "cp", "site", "crypt:vault//2026/"]);
    let files: Vec<Value> = told
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|line: &Value| line["event"] == "file")
        .collect();
    let mut named: Vec<&str> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
    named.sort_unstable();
    assert_eq!(
        named,
        [
            "crypt:vault//2026/site/css/main.css",
            "crypt:vault//2026/site/empty",
            "crypt:vault//2026/site/index.html",
        ]
    );
    assert!(told.last().unwrap().contains("crypt:vault//2026/site\""));

    // Nothing there has a name or bytes from here.
    for path in trial.on_disk("vault") {
        for name in ["2026", "site", "css", "index", "empty"] {
            assert!(!path.contains(name), "{path}");
        }
        let path = trial.path("vault").join(path);
        if path.is_file() {
            let bytes = fs::read(&path).unwrap();
            assert!(bytes.starts_with(b"RCLONE\0\0"));
            assert!(!bytes.windows(5).any(|bytes| bytes == b"color"));
        }
    }

    let place = "crypt:vault//2026/site";
    assert_eq!(trial.ok(&["ls", place]), SITE);
    assert_eq!(trial.ok(&["hash", place]), trial.ok(&["hash", "site"]));
    trial.ok(&["check", "site", place]);
    let page = trial.mux(&["cat", "crypt:vault//2026/site/index.html"]);
    assert_eq!(page.stdout, b"<h1>mux</h1>\n");

    // The same copy again finds that all of it is there.
    let again = trial.ok(&["cp", "site", "crypt:vault//2026"]);
    assert!(again[0].ends_with("\talready there"), "{again:?}");

    trial.ok(&["cp", place, "back/"]);
    trial.ok(&["check", "site", "back/site"]);
    // One file, under another name.
    trial.ok(&["cp", "crypt:vault//2026/site/css/main.css", "one.css"]);
    assert_eq!(fs::read(trial.path("one.css")).unwrap(), styles());
}

#[test]
fn another_password_is_noticed_and_nothing_is_written_with_it() {
    let trial = Trial::new();
    trial.ok(&["cp", "site", "crypt:vault"]);
    let before = trial.on_disk("vault");
    for args in [
        &["ls", "crypt:vault"][..],
        &["ls", "crypt:vault//site"],
        &["cat", "crypt:vault//site/index.html"],
        &["cp", "site", "crypt:vault"],
        &["sync", "site", "crypt:vault", "--delete"],
        &["mkdir", "crypt:vault//new"],
        &["rm", "-r", "crypt:vault"],
        &["mv", "crypt:vault//site", "crypt:vault//moved"],
    ] {
        let mut command = trial.command(args);
        let output = command
            .env("MUX_CRYPT_PASSWORD", "tomato")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}: {}", said(&output));
        assert!(said(&output).contains("Check MUX_CRYPT_PASSWORD"));
    }
    assert_eq!(trial.on_disk("vault"), before);

    // A folder with files that nobody encrypted is not one either.
    let (code, why) = trial.refused(&["cp", "site/empty", "crypt:site"]);
    assert_eq!(code, 2, "{why}");
    assert!(why.contains("begins empty"), "{why}");

    // No password at all, and a path that is not there under the right one.
    let output = trial
        .command(&["ls", "crypt:vault"])
        .env_remove("MUX_CRYPT_PASSWORD")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(said(&output).contains("Set MUX_CRYPT_PASSWORD"));
    let (code, why) = trial.refused(&["ls", "crypt:vault//sight"]);
    assert_eq!(code, 3, "{why}");
    assert!(why.contains("crypt:vault//sight"), "{why}");
}

#[test]
fn a_sync_replaces_and_removes_by_plain_names_and_keeps_what_it_took() {
    let trial = Trial::new();
    trial.ok(&["sync", "site", "crypt:vault"]);
    assert_eq!(trial.ok(&["ls", "crypt:vault"]), SITE);
    assert_eq!(
        trial.ok(&["sync", "site", "crypt:vault"]),
        Vec::<String>::new()
    );

    fs::write(trial.path("site/index.html"), b"<h1>new</h1>").unwrap();
    fs::remove_file(trial.path("site/empty")).unwrap();
    // Something of someone else's, which is never removed.
    fs::write(trial.path("vault/notes.txt"), b"mine").unwrap();
    fs::write(trial.path("vault/.DS_Store"), b"").unwrap();
    let args = ["sync", "site", "crypt:vault", "--delete"];
    let expected = ["remove\tempty", "replace\tindex.html"];
    let mut dry = args.to_vec();
    dry.push("--dry-run");
    assert_eq!(changes(&trial.mux(&dry)), expected);
    let synced = trial.mux(&args);
    assert_eq!(changes(&synced), expected);
    let told = said(&synced);
    assert!(told.contains("left 1 thing there as before, notes.txt for one"));
    assert_eq!(fs::read(trial.path("vault/notes.txt")).unwrap(), b"mine");

    // What was replaced and removed can be read where it is said to be.
    let trash = told.lines().find_map(|line| {
        line.strip_prefix("what was replaced or removed is in ")
            .map(str::to_owned)
    });
    let trash = trash.unwrap_or_else(|| panic!("no trash in {told}"));
    assert_eq!(
        trial.ok(&["ls", &trash]),
        ["file\t0\tempty", "file\t13\tindex.html"]
    );

    // From it: what cannot be read is said, and nothing is removed for it.
    let (code, why) = trial.refused(&["sync", "crypt:vault", "back", "--delete"]);
    assert_eq!(code, 2, "{why}");
    assert!(why.contains("notes.txt"), "{why}");
    fs::remove_file(trial.path("vault/notes.txt")).unwrap();
    trial.ok(&["sync", "crypt:vault", "back", "--delete"]);
    trial.ok(&["check", "site", "back"]);
}

#[test]
fn filters_are_about_the_plain_names_and_sizes() {
    let trial = Trial::new();
    trial.ok(&["sync", "site", "crypt:vault"]);
    let listed = trial.mux(&["ls", "crypt:vault", "--exclude", "*.html"]);
    assert_eq!(lines(&listed), SITE[..3]);
    // An empty file has 32 bytes there, and is smaller than ten all the same.
    assert_eq!(
        trial.ok(&["ls", "crypt:vault", "--min-size", "10"]),
        [SITE[0], SITE[1], SITE[3]]
    );
    assert_eq!(
        trial.ok(&["ls", "crypt:vault//css", "--max-size", "144000"]),
        ["file\t144000\tmain.css"]
    );

    // What the rules leave out is not removed at the destination.
    fs::remove_file(trial.path("site/index.html")).unwrap();
    let args = ["sync", "site", "crypt:vault", "--exclude", "*.html"];
    let synced = trial.mux(&[&args[..], &["--delete"]].concat());
    assert_eq!(changes(&synced), Vec::<String>::new());
    assert!(said(&synced).contains("excluded  crypt:vault  index.html"));
    assert_eq!(trial.ok(&["ls", "crypt:vault"]), SITE);

    // And `rm` leaves it, with the folder it is in.
    let removed = trial.ok(&["rm", "-r", "crypt:vault", "--exclude", "*.css"]);
    assert_eq!(
        removed,
        [
            "remove\tcrypt:vault//index.html",
            "remove\tcrypt:vault//empty"
        ]
    );
    assert_eq!(trial.ok(&["ls", "crypt:vault"]), SITE[..2]);
}

#[test]
fn things_in_an_encrypted_folder_are_made_moved_and_removed() {
    let trial = Trial::new();
    trial.ok(&["cp", "site", "crypt:vault"]);
    assert_eq!(
        trial.ok(&["mkdir", "crypt:vault//a/b"]),
        ["crypt:vault//a/b"]
    );
    trial.ok(&["rmdir", "crypt:vault//a/b"]);
    assert_eq!(
        trial.ok(&["mv", "crypt:vault//site/empty", "crypt:vault//a/"]),
        ["move\tcrypt:vault//site/empty\tcrypt:vault//a/empty"]
    );
    // To another encrypted folder: the bytes go as they are.
    let page = |vault: &str| {
        let mut files = trial.on_disk(vault);
        files.retain(|path| trial.path(vault).join(path).is_file());
        let read = |path: &String| fs::read(trial.path(vault).join(path)).unwrap();
        files.iter().map(read).find(|b| b.len() == 48 + 13).unwrap()
    };
    let before = page("vault");
    trial.ok(&["mv", "crypt:vault//site/index.html", "crypt:other//page"]);
    assert_eq!(page("other"), before);
    assert_eq!(trial.ok(&["cat", "crypt:other//page"]), ["<h1>mux</h1>"]);

    assert_eq!(
        trial.ok(&["rm", "crypt:other//page"]),
        ["remove\tcrypt:other//page"]
    );
    trial.ok(&["rm", "-r", "crypt:vault"]);
    assert!(!trial.path("vault").exists());
}

/// Each of these says what to write in its place.
#[test]
fn what_cannot_be_done_with_an_encrypted_place_says_what_can() {
    let trial = Trial::new();
    trial.ok(&["sync", "site", "crypt:vault"]);
    let digest = format!("sha256:{}", "ab".repeat(32));
    for (args, hint) in [
        (
            &["cp", "site", "crypt:vault", "--checksum"][..],
            "Remove --checksum",
        ),
        (&["cp", "site", "crypt:vault", "--seed"], "Remove --seed"),
        (
            &["cp", "site/empty", "crypt:vault", "--hash", &digest],
            "from there",
        ),
        (&["cp", "crypt:vault//empty", "peer:"], "cannot be offered"),
        (
            &["sync", "site", "crypt:vault", "--two-way"],
            "Remove --two-way",
        ),
        (
            &["sync", "crypt:vault", "site", "--two-way"],
            "Remove --two-way",
        ),
        (
            &["sync", "site", "crypt:vault", "--checksum"],
            "Remove --checksum",
        ),
        (
            &["sync", "site", "crypt:vault", "--watch"],
            "Remove --watch",
        ),
        (
            &["sync", "site", "crypt:vault", "--backup-dir", "old"],
            "`.mux-trash`",
        ),
        (
            &["sync", "site", "crypt:vault", "--suffix", ".old"],
            "`.mux-trash`",
        ),
        (
            &["sync", "site/empty", "crypt:vault"],
            "`crypt:vault//NAME`",
        ),
        (&["touch", "crypt:vault//new"], "mux cp - crypt:vault//new"),
        (&["mv", "site", "crypt:vault"], "mux cp site crypt:vault"),
        (&["mv", "crypt:vault", "crypt:other//"], "without `crypt:`"),
        (&["ls", "crypt:site/empty"], "is a file"),
        (&["cp", "site/index.html", "crypt:site/empty"], "is a file"),
        (&["rm", "crypt:vault"], "Pass -r"),
    ] {
        let (code, why) = trial.refused(args);
        assert_eq!(code, 2, "{args:?}: {why}");
        assert!(why.contains(hint), "{args:?}: {why}");
    }
    assert_eq!(trial.ok(&["ls", "crypt:vault"]), SITE);

    let long = format!("crypt:vault//{}", "n".repeat(144));
    let (code, why) = trial.refused(&["cp", "site/empty", &long]);
    assert_eq!(code, 2, "{why}");
    assert!(why.contains("143 bytes"), "{why}");
}

/// What a sync leaves when it is stopped dead before its first file is
/// whole: nothing there has an encrypted name yet, and all of it is ours.
#[test]
fn a_copy_that_was_cut_off_is_no_sign_of_another_password() {
    let trial = Trial::new();
    trial.ok(&["sync", "site/css", "crypt:vault"]);
    let whole = trial.path("vault").join(&trial.on_disk("vault")[0]);
    let part = PathBuf::from(format!("{}.mux-part", whole.display()));
    fs::rename(&whole, &part).unwrap();

    let listed = trial.mux(&["ls", "crypt:vault"]);
    assert_eq!(lines(&listed), Vec::<String>::new());
    assert!(said(&listed).contains("a copy that was cut off"));
    assert_eq!(
        changes(&trial.mux(&["sync", "site/css", "crypt:vault"])),
        ["add\tmain.css"]
    );
    assert_eq!(trial.ok(&["ls", "crypt:vault"]), ["file\t144000\tmain.css"]);
    assert!(!part.exists());
}

/// An encrypted file that lost its end or was changed is not given out.
#[test]
fn damage_is_noticed() {
    let trial = Trial::new();
    trial.ok(&["cp", "site/index.html", "crypt:vault"]);
    let stored = trial.path("vault").join(&trial.on_disk("vault")[0]);
    let whole = fs::read(&stored).unwrap();

    let mut changed = whole.clone();
    changed[50] ^= 1;
    fs::write(&stored, &changed).unwrap();
    let (code, why) = trial.refused(&["cat", "crypt:vault//index.html"]);
    assert_eq!(code, 6, "{why}");
    assert!(why.contains("index.html"), "{why}");

    fs::write(&stored, &whole[..40]).unwrap();
    let listed = trial.mux(&["ls", "crypt:vault"]);
    assert_eq!(lines(&listed), Vec::<String>::new());
    let told = said(&listed);
    assert!(told.contains("the end of the file is missing"), "{told}");
    let (code, why) = trial.refused(&["cat", "crypt:vault//index.html"]);
    assert_eq!(code, 6, "{why}");
    assert!(why.contains("the end of the file is missing"), "{why}");
}

/// Symbolic links have no encrypted form.
#[cfg(unix)]
#[test]
fn links_are_left_out_or_copied_as_what_they_name() {
    let trial = Trial::new();
    std::os::unix::fs::symlink("index.html", trial.path("site/latest")).unwrap();
    let copied = trial.mux(&["cp", "site", "crypt:vault"]);
    lines(&copied);
    assert!(said(&copied).contains("left out 1 link"));
    let (code, why) = trial.refused(&["sync", "site", "crypt:other", "--delete"]);
    assert_eq!(code, 2, "{why}");
    assert!(why.contains("--copy-links"), "{why}");
    trial.ok(&["sync", "site", "crypt:other", "--delete", "--copy-links"]);
    assert_eq!(trial.ok(&["cat", "crypt:other//latest"]), ["<h1>mux</h1>"]);
}

/// The other machine is this one: in place of `ssh`, a program runs the
/// system's own SFTP server.
#[cfg(all(unix, feature = "ssh"))]
#[test]
fn an_encrypted_folder_can_be_on_another_machine() {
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
    let trial = Trial::new();
    let stand_in = trial.path("ssh");
    fs::write(&stand_in, format!("#!/bin/sh\nexec {server}\n")).unwrap();
    fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o755)).unwrap();
    let mux = |args: &[&str]| {
        let mut command = trial.command(args);
        command.env("MUX_SSH", &stand_in).output().unwrap()
    };
    // The other machine begins in the folder of the trial.
    let vault = "crypt:server:vault".to_owned();
    let within = |path: &str| format!("{vault}//{path}");

    assert_eq!(
        lines(&mux(&["cp", "site", &vault]))[0].split('\t').next(),
        Some(&*within("site"))
    );
    assert_eq!(lines(&mux(&["ls", &within("site")])), SITE);
    lines(&mux(&["check", "site", &within("site")]));
    lines(&mux(&["sync", "site", &within("site"), "--delete"]));
    assert_eq!(
        lines(&mux(&["mv", &within("site/empty"), &within("e")])),
        [format!("move\t{}\t{}", within("site/empty"), within("e"))]
    );
    assert_eq!(
        lines(&mux(&["rm", "-r", &within("site/css")])),
        [
            format!("remove\t{}", within("site/css/main.css")),
            format!("remove\t{}", within("site/css"))
        ]
    );
    // The same folder, seen from here.
    assert_eq!(
        trial.ok(&["ls", "crypt:vault"]),
        ["file\t0\te", "folder\t0\tsite", "file\t13\tsite/index.html"]
    );
    // A file there is no encrypted folder, to read or to write.
    for args in [
        ["ls", "crypt:server:site/empty", "--json"],
        ["cp", "site/index.html", "crypt:server:site/empty"],
    ] {
        let output = mux(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(said(&output).contains("is a file"), "{args:?}");
    }
    // Another password for the folder there, and one for all of home.
    for (password, vault) in [("tomato", &*vault), ("potato", "crypt:server:")] {
        let mut wrong = trial.command(&["cp", "site", vault]);
        wrong.env("MUX_SSH", &stand_in);
        let wrong = wrong.env("MUX_CRYPT_PASSWORD", password).output().unwrap();
        assert_eq!(wrong.status.code(), Some(2), "{}", said(&wrong));
        assert!(said(&wrong).contains("was encrypted with this password"));
    }
}

#[cfg(feature = "cloud")]
#[tokio::test(flavor = "multi_thread")]
async fn an_encrypted_folder_can_be_in_a_bucket() {
    let bucket = bucket::Bucket::start("box", 1000).await;
    let trial = Trial::new();
    let endpoint = bucket.endpoint();
    let mux = |args: &[&str]| {
        let mut command = trial.command(args);
        command
            .env("AWS_ENDPOINT_URL", &endpoint)
            .env("AWS_ACCESS_KEY_ID", "key")
            .env("AWS_SECRET_ACCESS_KEY", "secret")
            .env("AWS_SHARED_CREDENTIALS_FILE", trial.path("none"))
            .env("AWS_CONFIG_FILE", trial.path("none"));
        tokio::task::block_in_place(|| command.output().unwrap())
    };
    let vault = "crypt:s3://box/backup";
    assert_eq!(
        lines(&mux(&["sync", "site", vault])),
        ["add\tcss/main.css", "add\tempty", "add\tindex.html"]
    );
    let keys = bucket.keys();
    assert_eq!(keys.len(), 3, "{keys:?}");
    for key in &keys {
        assert!(key.starts_with("backup/"), "{key}");
        assert!(!key.contains("css") && !key.contains("index"), "{key}");
    }
    assert_eq!(lines(&mux(&["ls", vault])), SITE);
    assert_eq!(
        lines(&mux(&["cat", "crypt:s3://box/backup//index.html"])),
        ["<h1>mux</h1>"]
    );
    fs::remove_file(trial.path("site/empty")).unwrap();
    assert_eq!(
        lines(&mux(&["sync", "site", vault, "--delete"])),
        ["remove\tempty"]
    );
    assert_eq!(
        lines(&mux(&[
            "mv",
            "crypt:s3://box/backup//index.html",
            "crypt:s3://box/backup//page",
        ])),
        ["move\tcrypt:s3://box/backup//index.html\tcrypt:s3://box/backup//page"]
    );
    lines(&mux(&["cp", "crypt:s3://box/backup//css", "back/"]));
    assert_eq!(fs::read(trial.path("back/css/main.css")).unwrap(), styles());
}

/// Whether a password fits is seen from a few names, however many there
/// are.
#[cfg(feature = "cloud")]
#[tokio::test(flavor = "multi_thread")]
async fn a_large_bucket_is_not_listed_to_check_a_password() {
    let bucket = bucket::Bucket::start("box", 1000).await;
    for n in 0..3000 {
        bucket.put(&format!("photos/{n}.jpg"), b"");
    }
    let trial = Trial::new();
    let endpoint = bucket.endpoint();
    let mut command = trial.command(&["cp", "site/empty", "crypt:s3://box/photos"]);
    command
        .env("AWS_ENDPOINT_URL", &endpoint)
        .env("AWS_ACCESS_KEY_ID", "key")
        .env("AWS_SECRET_ACCESS_KEY", "secret");
    let refused = tokio::task::block_in_place(|| command.output().unwrap());
    assert_eq!(refused.status.code(), Some(2), "{}", said(&refused));
    let listings = bucket.asked();
    let listings: Vec<&str> = listings.iter().map(|asked| &*asked.target).collect();
    assert_eq!(listings.len(), 1, "{listings:?}");
}
