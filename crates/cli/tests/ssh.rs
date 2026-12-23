//! Drives the real binary against a machine reached by SSH. The machine is
//! this one: in place of `ssh`, a program runs the system's own SFTP
//! server, which speaks on its input and output as it does under `sshd`.
#![cfg(unix)]

// What two trees hold, compared: shared with the tests of the peer crate.
#[path = "../../peer/tests/common/mod.rs"]
mod common;
// Stopping a command dead: shared with the other tests of the binary,
// which use more of it.
#[allow(dead_code, reason = "one of the things in it is not used here")]
mod kills;

use common::assert_same_tree;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_mux");

/// Where systems keep the server that `sshd` runs for SFTP.
const SERVERS: [&str; 4] = [
    "/usr/libexec/sftp-server",
    "/usr/lib/openssh/sftp-server",
    "/usr/lib/ssh/sftp-server",
    "/usr/libexec/openssh/sftp-server",
];

/// A folder to work in, with a stand-in for `ssh` in it.
struct Trial {
    tmp: tempfile::TempDir,
}

impl Trial {
    /// `None` on a system that has no SFTP server to stand for the other
    /// machine: a Linux system without an SSH server. macOS always has one.
    fn new() -> Option<Self> {
        let server = SERVERS.iter().find(|path| Path::new(path).exists());
        #[cfg(target_os = "macos")]
        let server = Some(server.expect("macOS has an sftp-server"));
        let Some(server) = server else {
            eprintln!("no sftp-server on this system: nothing was run");
            return None;
        };
        let tmp = tempfile::tempdir().unwrap();
        // It notes how it was run, and then is the server.
        let noted = tmp.path().join("ran-as");
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$*\" in\n*'-- server sh') exec sh ;;\n\
             *) exec {server} ;;\nesac\n",
            noted.display()
        );
        let stand_in = tmp.path().join("ssh");
        std::fs::write(&stand_in, script).unwrap();
        std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).unwrap();
        Some(Self { tmp })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join(name)
    }

    /// `mux`, with the stand-in for `ssh`, run in the trial's folder.
    fn mux(&self, args: &[&str]) -> Output {
        let ran = Command::new(BIN)
            .args(args)
            .env("MUX_SSH", self.tmp.path().join("ssh"))
            .env("MUX_STAGING", self.tmp.path().join("staging"))
            .current_dir(self.tmp.path())
            .output();
        ran.unwrap()
    }

    /// How the stand-in was run, each time.
    fn ran_as(&self) -> Vec<String> {
        let noted = std::fs::read_to_string(self.tmp.path().join("ran-as")).unwrap_or_default();
        noted.lines().map(str::to_owned).collect()
    }

    /// A small site at `site` in the trial's folder, and where it is as the
    /// other machine has it.
    fn site(&self) -> String {
        let site = self.path("site");
        std::fs::create_dir_all(site.join("assets/empty")).unwrap();
        std::fs::write(site.join("index.html"), b"<h1>hello</h1>\n").unwrap();
        let bytes: Vec<u8> = (0..2_500_000u32)
            .map(|i| (i ^ (i >> 9)).to_le_bytes()[0])
            .collect();
        std::fs::write(site.join("assets/big.bin"), bytes).unwrap();
        std::fs::write(site.join("assets/note.txt"), b"a note").unwrap();
        std::os::unix::fs::symlink("assets/big.bin", site.join("latest")).unwrap();
        let private = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(site.join("assets/note.txt"), private).unwrap();
        on_the_second(&site);
        format!("server:{}", site.display())
    }
}

/// Sets when everything at and under `path` was last changed to a whole
/// second. SFTP carries times to the second and no finer, so a copy has
/// them so, and is the same as what it was copied from only if that has
/// them so too.
fn on_the_second(path: &Path) {
    let found = std::fs::symlink_metadata(path).unwrap();
    if found.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            on_the_second(&entry.unwrap().path());
        }
    }
    if !found.is_symlink() {
        let whole = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::open(path)
            .unwrap()
            .set_modified(whole)
            .unwrap();
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_folder_is_copied_from_a_machine_reached_by_ssh() {
    let Some(trial) = Trial::new() else { return };
    let site = trial.site();

    let copied = trial.mux(&["cp", &site, "out/"]);
    assert!(copied.status.success(), "{}", text(&copied.stderr));
    let line = text(&copied.stdout);
    assert!(line.trim_end().ends_with("\t2500021\tconsistent"), "{line}");
    assert_same_tree(&trial.path("site"), &trial.path("out/site"));
    // `ssh` was asked for the SFTP subsystem of that host, with nothing
    // after the host that it could take for an option.
    let ran = trial.ran_as();
    assert!(ran[0].ends_with("-s -- server sftp"), "{ran:?}");

    // Run again, nothing is read: every file is there with its size and
    // its time.
    let again = trial.mux(&["cp", &site, "out/"]);
    assert!(
        text(&again.stdout).trim_end().ends_with("\talready there"),
        "{}",
        text(&again.stdout)
    );

    // One file by itself, under a name of its own.
    let one = format!("{site}/assets/note.txt");
    let named = trial.mux(&["cp", &one, "mine.txt"]);
    assert!(named.status.success(), "{}", text(&named.stderr));
    assert_eq!(std::fs::read(trial.path("mine.txt")).unwrap(), b"a note");
}

#[test]
fn a_folder_is_synced_from_a_machine_reached_by_ssh() {
    let Some(trial) = Trial::new() else { return };
    let site = trial.site();
    let first = trial.mux(&["sync", &site, "mirror"]);
    assert!(first.status.success(), "{}", text(&first.stderr));
    assert_same_tree(&trial.path("site"), &trial.path("mirror"));

    // The other machine changes: a file is rewritten, one goes, one comes.
    std::fs::write(
        trial.path("site/index.html"),
        b"<h1>changed, and longer</h1>\n",
    )
    .unwrap();
    std::fs::remove_file(trial.path("site/assets/note.txt")).unwrap();
    std::fs::write(trial.path("site/assets/new.txt"), b"new").unwrap();
    on_the_second(&trial.path("site/assets"));
    // Its time is another, as that of a file that was rewritten is.
    let later = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_500);
    let rewritten = std::fs::File::open(trial.path("site/index.html")).unwrap();
    rewritten.set_modified(later).unwrap();
    let top = std::fs::File::open(trial.path("site")).unwrap();
    top.set_modified(later).unwrap();

    let planned = trial.mux(&["sync", &site, "mirror", "--delete", "--dry-run"]);
    let plan = text(&planned.stdout);
    for step in [
        "add\tassets/new.txt",
        "remove\tassets/note.txt",
        "replace\tindex.html",
    ] {
        assert!(plan.contains(step), "{plan}");
    }
    // The large file is as it was, and is not among what is fetched.
    assert!(!plan.contains("big.bin"), "{plan}");

    let synced = trial.mux(&["sync", &site, "mirror", "--delete", "--no-trash"]);
    assert!(synced.status.success(), "{}", text(&synced.stderr));
    assert_same_tree(&trial.path("site"), &trial.path("mirror"));
}

#[test]
fn a_place_on_another_machine_is_looked_at_and_its_port_is_passed_on() {
    let Some(trial) = Trial::new() else { return };
    let site = trial.site();
    let path = site.strip_prefix("server:").unwrap();
    let probed = trial.mux(&["probe", &format!("ssh://me@server:2222{path}")]);
    assert!(probed.status.success(), "{}", text(&probed.stderr));
    let said = text(&probed.stdout);
    for line in [
        "name     site",
        "kind     folder",
        "files    3",
        "parts    read several at once",
    ] {
        assert!(said.contains(line), "{said}");
    }
    let ran = trial.ran_as();
    assert!(ran[0].ends_with("-p 2222 -s -- me@server sftp"), "{ran:?}");
}

#[test]
fn what_cannot_be_copied_from_another_machine_says_why() {
    let Some(trial) = Trial::new() else { return };
    let site = trial.site();

    // Nothing is at the path.
    let absent = trial.mux(&["cp", "server:/no/such/place", "out/"]);
    assert_eq!(absent.status.code(), Some(3), "{}", text(&absent.stderr));
    assert!(text(&absent.stderr).contains("nothing is at server:/no/such/place"));

    // Only a copy held on this machine can be offered here.
    let reached = trial.ran_as().len();
    let offered = trial.mux(&["cp", "ssh", "server:/tmp/", "--seed"]);
    assert_eq!(offered.status.code(), Some(2), "{}", text(&offered.stderr));
    assert_eq!(trial.ran_as().len(), reached, "{:?}", trial.ran_as());

    // A digest is for a source on the web.
    let hash = format!("sha256:{}", "ab".repeat(32));
    let hashed = trial.mux(&["cp", &site, "out/", "--hash", &hash]);
    assert_eq!(hashed.status.code(), Some(2), "{}", text(&hashed.stderr));

    // The machine cannot be reached: what `ssh` said is passed on, and the
    // command ends as one that is worth running again.
    let refuses =
        "#!/bin/sh\necho 'ssh: connect to host server port 22: Connection refused' >&2\nexit 255\n";
    std::fs::write(trial.tmp.path().join("ssh"), refuses).unwrap();
    let unreachable = trial.mux(&["cp", &site, "out/"]);
    let why = text(&unreachable.stderr);
    assert_eq!(unreachable.status.code(), Some(4), "{why}");
    assert!(
        why.contains(
            "cannot reach server: ssh: connect to host server port 22: Connection refused"
        ),
        "{why}"
    );
    assert!(!trial.path("out").exists());
}

/// A folder is copied to a machine reached by SSH as it is copied into a
/// folder of this one: everything in it, with times and permissions, under
/// part names until each file is whole. Run again it sends nothing, and
/// after a file is lost there it sends that file.
#[test]
fn a_folder_is_copied_to_a_machine_reached_by_ssh() {
    let Some(trial) = Trial::new() else { return };
    trial.site();
    // A folder that is not there yet, written as one: it is made.
    let there = trial.path("there/inbox");
    let to = format!("server:{}/", there.display());

    let copied = trial.mux(&["cp", "site", &to]);
    assert!(copied.status.success(), "{}", text(&copied.stderr));
    let line = text(&copied.stdout);
    assert_eq!(line.trim_end(), format!("{to}site\t2500021\tconsistent"));
    assert_same_tree(&trial.path("site"), &there.join("site"));
    let ran = trial.ran_as();
    assert!(ran[0].ends_with("-s -- server sftp"), "{ran:?}");

    let again = trial.mux(&["cp", "site", &to]);
    assert!(
        text(&again.stdout).trim_end().ends_with("\talready there"),
        "{}",
        text(&again.stdout)
    );

    // One file is lost there, and what an earlier try might have left is
    // beside another. A program is told of the one file that is sent.
    std::fs::remove_file(there.join("site/assets/note.txt")).unwrap();
    let stale = there.join("site/index.html.mux-part");
    std::fs::write(&stale, b"left by an earlier try").unwrap();
    let mended = trial.mux(&["cp", "--json", "site", &to]);
    assert!(mended.status.success(), "{}", text(&mended.stderr));
    let said = text(&mended.stdout);
    let lines: Vec<serde_json::Value> = said
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let named: Vec<&str> = lines
        .iter()
        .filter(|line| line["event"] == "file")
        .map(|line| line["path"].as_str().unwrap())
        .collect();
    assert_eq!(named, [format!("{to}site/assets/note.txt")]);
    let done = lines.last().unwrap();
    assert_eq!(
        (&done["fetched"], &done["kept"]),
        (&6.into(), &2_500_015.into())
    );
    assert_same_tree(&trial.path("site"), &there.join("site"));
    assert!(!stale.exists(), "what an earlier try left was kept");

    // Under a name of its own, where nothing has that name. And one file,
    // into a folder that is there.
    let renamed = format!("server:{}", there.join("copy").display());
    let named = trial.mux(&["cp", "site", &renamed]);
    assert!(named.status.success(), "{}", text(&named.stderr));
    assert_same_tree(&trial.path("site"), &there.join("copy"));
    let one = trial.mux(&["cp", "site/assets/note.txt", &renamed]);
    assert!(one.status.success(), "{}", text(&one.stderr));
    assert_eq!(
        std::fs::read(there.join("copy/note.txt")).unwrap(),
        b"a note"
    );

    // A dry run says what would be sent, and makes nothing there.
    let new = format!("server:{}/", trial.path("there/other").display());
    let dry = trial.mux(&["cp", "--dry-run", "site", &new]);
    assert!(dry.status.success(), "{}", text(&dry.stderr));
    assert_eq!(
        text(&dry.stdout).trim_end(),
        format!("{new}site\t2500021\tconsistent")
    );
    assert!(!trial.path("there/other").exists());
}

/// A copy to another machine that is stopped dead at random moments, twice
/// over, leaves no file with holes under a final name there, and the copy
/// that is then let finish leaves what the source holds.
#[test]
fn a_copy_to_another_machine_killed_at_any_moment_leaves_whole_files_and_can_be_finished() {
    const ROUNDS: usize = 4;
    let Some(trial) = Trial::new() else { return };
    let tree = trial.path("tree");
    let mut wanted: Vec<(String, Vec<u8>)> = Vec::new();
    for number in 0..24u32 {
        // A few large files among many small ones, so that a copy is
        // stopped both in the middle of a file and between files.
        let len = if number % 6 == 0 { 2_300_000 } else { 9_000 } + number;
        let bytes: Vec<u8> = (0..len)
            .map(|i| {
                (i.wrapping_mul(2_654_435_761) >> 13).to_le_bytes()[0] ^ number.to_le_bytes()[0]
            })
            .collect();
        let path = format!("d{}/f{number}", number % 4);
        std::fs::create_dir_all(tree.join(&path).parent().unwrap()).unwrap();
        std::fs::write(tree.join(&path), &bytes).unwrap();
        wanted.push((path, bytes));
    }
    on_the_second(&tree);
    let to = |name: &str| format!("server:{}/", trial.path(name).display());

    // How long an undisturbed copy takes here: the second one, which does
    // not pay for reading the program from disk.
    let mut whole = std::time::Duration::ZERO;
    for name in ["warm", "timed"] {
        let started = std::time::Instant::now();
        let done = trial.mux(&["cp", "tree", &to(name)]);
        assert!(done.status.success(), "{}", text(&done.stderr));
        whole = started.elapsed();
    }

    let mut moments = kills::Moments::new(ROUNDS, whole);
    while let Some(round) = moments.round() {
        let name = format!("there-{round}");
        let there = trial.path(&name).join("tree");
        for kill in 0..2 {
            let after = moments.next();
            let mut copy = Command::new(BIN);
            copy.args(["cp", "tree", &to(&name)])
                .env("MUX_SSH", trial.tmp.path().join("ssh"))
                .current_dir(trial.tmp.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            kills::kill(&mut copy, after);
            let mut all = true;
            for (path, bytes) in &wanted {
                match std::fs::read(there.join(path)) {
                    Ok(found) => assert!(
                        found == *bytes,
                        "round {round}, killed after {after:?}: {path} has its name and is not whole"
                    ),
                    Err(_) => all = false,
                }
            }
            if kill == 0 {
                moments.first_kill(!all);
            }
        }
        let finished = trial.mux(&["cp", "tree", &to(&name)]);
        assert!(
            finished.status.success(),
            "round {round}: {}",
            text(&finished.stderr)
        );
        assert_same_tree(&tree, &there);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_to_ssh_verifies_what_the_peer_offers() {
    let Some(trial) = Trial::new() else {
        return;
    };
    let node = common::node().await;
    std::fs::write(trial.path("file"), b"ticket").unwrap();
    let (artifact, ticket) = common::seed(&node, &trial.path("file"));
    let share = node.share(artifact.content_id()).unwrap();
    let ticket = ticket.to_string();
    let to = format!("server:{}/", trial.path("out").display());
    let run = |path: &str, options: &[&str]| {
        trial.mux(
            &[
                &[
                    "cp",
                    &ticket,
                    path,
                    "--no-relay",
                    "--listen",
                    "127.0.0.1:0",
                    "--key",
                    "reader.key",
                ][..],
                options,
            ]
            .concat(),
        )
    };
    let renamed = run(to.trim_end_matches('/'), &[]);
    assert_eq!(renamed.status.code(), Some(2), "{}", text(&renamed.stderr));
    assert!(!trial.path("reader.key").exists());
    assert!(!trial.path("out").exists());
    let dry = run(&to, &["--dry-run"]);
    assert!(dry.status.success(), "{}", text(&dry.stderr));
    assert!(text(&dry.stdout).starts_with(&format!("{to}file\t")));
    assert!(!trial.path("out").exists());
    assert_eq!(share.uploaded_bytes(), 0);
    let copied = run(&to, &[]);
    assert!(copied.status.success(), "{}", text(&copied.stderr));
    assert_eq!(text(&copied.stdout), format!("{to}file\t6\tverified\n"));
    assert_eq!(std::fs::read(trial.path("out/file")).unwrap(), b"ticket");
    let sent = share.uploaded_bytes();
    let again = run(to.trim_end_matches('/'), &["--json"]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    let output = text(&again.stdout);
    let done: serde_json::Value = serde_json::from_str(output.lines().last().unwrap()).unwrap();
    assert_eq!(done["event"], "done");
    assert_eq!(done["path"], format!("{to}file"));
    assert_eq!(done["kept"], 6);
    assert_eq!(done["fetched"], 0);
    assert_eq!(share.uploaded_bytes(), sent);
    std::fs::write(trial.path("out/file"), b"broken").unwrap();
    let fixed = run(&to, &[]);
    assert!(fixed.status.success(), "{}", text(&fixed.stderr));
    assert_eq!(std::fs::read(trial.path("out/file")).unwrap(), b"ticket");
    let home = run("ssh://server:2222", &["--dry-run"]);
    assert!(home.status.success(), "{}", text(&home.stderr));
    assert_eq!(
        text(&home.stdout),
        "ssh://server:2222/~/file\t6\tverified\n"
    );
}

#[test]
fn ssh_sync_refuses_a_trash_link_before_replacing_any_file() {
    let Some(trial) = Trial::new() else { return };
    for root in ["from", "dest", "outside"] {
        std::fs::create_dir(trial.path(root)).unwrap();
    }
    std::fs::write(trial.path("from/file"), b"new bytes").unwrap();
    std::fs::write(trial.path("dest/file"), b"old").unwrap();
    std::os::unix::fs::symlink(trial.path("outside"), trial.path("dest/.mux-trash")).unwrap();
    let to = format!("server:{}", trial.path("dest").display());
    let out = trial.mux(&["sync", "from", &to]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains(".mux-trash\" is not a directory"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(std::fs::read(trial.path("dest/file")).unwrap(), b"old");
    assert_eq!(std::fs::read_dir(trial.path("outside")).unwrap().count(), 0);
}

/// The home folder or `/tmp` may be a link. Only what lies in the destination
/// may not lead out of it.
#[test]
fn ssh_sync_keeps_what_it_replaces_in_a_folder_below_a_link() {
    let Some(trial) = Trial::new() else { return };
    for folder in ["from", "real/dest"] {
        std::fs::create_dir_all(trial.path(folder)).unwrap();
    }
    std::os::unix::fs::symlink("real", trial.path("link")).unwrap();
    std::fs::write(trial.path("from/file"), b"new bytes").unwrap();
    std::fs::write(trial.path("real/dest/file"), b"old").unwrap();
    let to = format!("server:{}", trial.path("link/dest").display());
    let out = trial.mux(&["sync", "from", &to]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let file = std::fs::read(trial.path("real/dest/file")).unwrap();
    assert_eq!(file, b"new bytes");
    let mut kept = std::fs::read_dir(trial.path("real/dest/.mux-trash")).unwrap();
    let kept = kept.next().unwrap().unwrap().path().join("file");
    assert_eq!(std::fs::read(kept).unwrap(), b"old");
}

#[test]
fn sync_to_ssh_preserves_replacements_and_removes_only_after_copy() {
    let Some(trial) = Trial::new() else {
        return;
    };
    std::fs::create_dir_all(trial.path("from/docs")).unwrap();
    std::fs::write(trial.path("from/docs/notes"), b"initial").unwrap();
    std::fs::write(trial.path("from/stays"), b"keep").unwrap();
    let to = format!("server:{}/", trial.path("other").display());
    let first = trial.mux(&["sync", "from", &to]);
    assert!(first.status.success(), "{}", text(&first.stderr));
    assert_eq!(
        std::fs::read(trial.path("other/docs/notes")).unwrap(),
        b"initial"
    );
    std::fs::write(trial.path("from/docs/notes"), b"revised notes").unwrap();
    std::fs::create_dir(trial.path("other/extra")).unwrap();
    std::fs::write(trial.path("other/extra/old"), b"old").unwrap();
    let dry = trial.mux(&["sync", "from", &to, "--delete", "--dry-run"]);
    assert!(dry.status.success(), "{}", text(&dry.stderr));
    assert!(text(&dry.stdout).contains("remove\textra/old"));
    assert!(!trial.path("other/.mux-trash").exists());
    let done = trial.mux(&["sync", "from", &to, "--delete"]);
    assert!(done.status.success(), "{}", text(&done.stderr));
    assert!(!trial.path("other/extra").exists());
    assert_eq!(
        std::fs::read(trial.path("other/docs/notes")).unwrap(),
        b"revised notes"
    );
    let saved = std::fs::read_dir(trial.path("other/.mux-trash"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(std::fs::read(saved.join("docs/notes")).unwrap(), b"initial");
    assert_eq!(std::fs::read(saved.join("extra/old")).unwrap(), b"old");
    let again = trial.mux(&["sync", "from", &to, "--delete"]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert_eq!(again.stdout, b"");
}

#[test]
fn two_way_ssh_merges_independent_edits_and_refuses_a_trash_link() {
    let Some(trial) = Trial::new() else {
        return;
    };
    for root in ["left", "right", "elsewhere"] {
        std::fs::create_dir(trial.path(root)).unwrap();
    }
    std::fs::write(trial.path("left/a"), b"a").unwrap();
    std::fs::write(trial.path("right/b"), b"b").unwrap();
    let to = format!("server:{}", trial.path("right").display());
    std::fs::write(trial.path("left/b.mux-part"), b"interrupted").unwrap();
    std::fs::write(trial.path("right/a.mux-part"), b"interrupted").unwrap();
    let args = ["sync", "left", &to, "--two-way"];
    let first = trial.mux(&args);
    assert!(first.status.success(), "{}", text(&first.stderr));
    assert_eq!(std::fs::read(trial.path("right/a")).unwrap(), b"a");
    assert_eq!(std::fs::read(trial.path("left/b")).unwrap(), b"b");
    std::fs::write(trial.path("left/a"), b"c").unwrap();
    std::os::unix::fs::symlink(trial.path("elsewhere"), trial.path("right/.mux-trash")).unwrap();
    let refused = trial.mux(&args);
    assert!(!refused.status.success());
    assert_eq!(std::fs::read(trial.path("right/a")).unwrap(), b"a");
    assert!(
        std::fs::read_dir(trial.path("elsewhere"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn inspection_reads_sftp_files_and_compares_link_targets() {
    let Some(trial) = Trial::new() else { return };
    let remote = trial.site();
    let path = format!("{remote}/assets/note.txt");
    let listed = trial.mux(&["ls", &remote]);
    assert!(listed.status.success(), "{}", text(&listed.stderr));
    assert!(text(&listed.stdout).contains("file\t6\tassets/note.txt"));
    assert!(text(&listed.stdout).contains("link\t0\tlatest"));
    let cat = trial.mux(&["cat", &path]);
    assert_eq!(cat.stdout, b"a note");
    let hash = trial.mux(&["hash", &path, "--json"]);
    let local = trial.mux(&["hash", "site/assets/note.txt", "--json"]);
    assert!(hash.status.success(), "{}", text(&hash.stderr));
    assert_eq!(hash.stdout, local.stdout);
    let check = trial.mux(&["check", "site", &remote]);
    assert!(check.status.success(), "{}", text(&check.stderr));
    let copy = trial.path("other");
    std::fs::create_dir(&copy).unwrap();
    std::os::unix::fs::symlink("assets/note.txt", copy.join("latest")).unwrap();
    let mismatch = trial.mux(&["check", "other", &remote]);
    assert_eq!(mismatch.status.code(), Some(1));
    assert!(text(&mismatch.stdout).contains("different\tlatest"));
}

#[test]
fn filters_skip_ssh_folders_and_protect_local_and_remote_files() {
    let Some(trial) = Trial::new() else { return };
    let remote = format!("server:{}/", trial.path("other").display());
    std::fs::create_dir_all(trial.path("other/dir/cache")).unwrap();
    std::fs::write(trial.path("other/dir/cache/x"), b"original").unwrap();
    std::fs::write(trial.path("other/dir/old"), b"remove").unwrap();
    std::fs::create_dir(trial.path("from")).unwrap();
    std::fs::write(trial.path("from/keep"), b"yes").unwrap();
    let synced = trial.mux(&[
        "sync",
        "from",
        &remote,
        "--delete",
        "--force",
        "--exclude",
        "cache/",
    ]);
    assert!(synced.status.success(), "{}", text(&synced.stderr));
    assert_eq!(
        std::fs::read(trial.path("other/dir/cache/x")).unwrap(),
        b"original"
    );
    assert!(!trial.path("other/dir/old").exists());
    let copied = trial.mux(&["cp", &remote, "local/", "--exclude", "cache/"]);
    assert!(copied.status.success(), "{}", text(&copied.stderr));
    assert_eq!(
        std::fs::read(trial.path("local/other/keep")).unwrap(),
        b"yes"
    );
    assert!(!trial.path("local/other/dir/cache").exists());
}

#[test]
fn two_way_delete_and_keep_both_work_over_ssh() {
    let Some(trial) = Trial::new() else { return };
    for root in ["left", "right"] {
        std::fs::create_dir(trial.path(root)).unwrap();
        std::fs::write(trial.path(&format!("{root}/keep")), b"stay").unwrap();
        std::fs::write(trial.path(&format!("{root}/gone")), b"bye").unwrap();
    }
    let to = format!("server:{}", trial.path("right").display());
    let first = trial.mux(&["sync", "left", &to, "--two-way"]);
    assert!(first.status.success(), "{}", text(&first.stderr));

    std::fs::remove_file(trial.path("left/gone")).unwrap();
    let del = trial.mux(&["sync", "left", &to, "--two-way", "--delete"]);
    assert!(del.status.success(), "{}", text(&del.stderr));
    assert!(!trial.path("right/gone").exists());

    std::fs::write(trial.path("left/keep"), b"ssh-left").unwrap();
    std::fs::write(trial.path("right/keep"), b"ssh-right").unwrap();
    let both = trial.mux(&[
        "sync",
        "left",
        &to,
        "--two-way",
        "--delete",
        "--conflict",
        "keep-both",
    ]);
    assert!(both.status.success(), "{}", text(&both.stderr));
    assert_eq!(
        std::fs::read(trial.path("left/keep")).unwrap(),
        std::fs::read(trial.path("right/keep")).unwrap()
    );
    let conflict = std::fs::read_dir(trial.path("left"))
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .find(|n| n.starts_with("keep.conflict-"))
        .expect("conflict copy on left");
    assert_eq!(
        std::fs::read(trial.path("left").join(&conflict)).unwrap(),
        std::fs::read(trial.path("right").join(&conflict)).unwrap()
    );
}

#[test]
fn ssh_sync_and_cp_support_checksum_and_ignore_existing() {
    let Some(trial) = Trial::new() else { return };
    std::fs::create_dir_all(trial.path("src")).unwrap();
    std::fs::create_dir_all(trial.path("dst")).unwrap();
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_101);
    std::fs::write(trial.path("src/data.bin"), b"1111").unwrap();
    std::fs::write(trial.path("dst/data.bin"), b"2222").unwrap();
    for p in [trial.path("src/data.bin"), trial.path("dst/data.bin")] {
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }
    let to = format!("server:{}", trial.path("dst").display());

    // --ignore-existing leaves destination untouched.
    let ign = trial.mux(&["sync", "--ignore-existing", "--no-trash", "src", &to]);
    assert!(ign.status.success(), "{}", text(&ign.stderr));
    assert_eq!(std::fs::read(trial.path("dst/data.bin")).unwrap(), b"2222");

    // --checksum replaces despite identical size and mtime.
    let chk = trial.mux(&["sync", "--checksum", "--no-trash", "src", &to]);
    assert!(chk.status.success(), "{}", text(&chk.stderr));
    assert_eq!(std::fs::read(trial.path("dst/data.bin")).unwrap(), b"1111");
}

/// The other machine works out the digest of a large file itself. If it cannot,
/// the file is read, and the answer is the same.
#[test]
fn a_large_file_on_another_machine_is_not_fetched_to_be_compared() {
    let Some(trial) = Trial::new() else { return };
    let remote = trial.site();
    let big = format!("{remote}/assets/big.bin");
    let shells = || {
        let ran = trial.ran_as();
        ran.iter()
            .filter(|ran| ran.ends_with("-- server sh"))
            .count()
    };
    let here = trial.mux(&["hash", "site/assets/big.bin"]);
    let [has_a_shell, has_none] = [true, false].map(|has_a_shell| {
        if !has_a_shell {
            let script = std::fs::read_to_string(trial.path("ssh")).unwrap();
            let without = script.replace("exec sh ;;", "exit 1 ;;");
            assert_ne!(script, without);
            std::fs::write(trial.path("ssh"), without).unwrap();
        }
        let before = shells();
        let hash = trial.mux(&["hash", &big]);
        assert!(hash.status.success(), "{}", text(&hash.stderr));
        let digest = |of: &Output| {
            text(&of.stdout)
                .split_whitespace()
                .next()
                .map(str::to_owned)
        };
        assert_eq!(digest(&hash), digest(&here));
        // There is one connection for it, however many files are compared.
        assert_eq!(shells() - before, 1);
        let check = trial.mux(&["check", "site", &remote]);
        assert!(check.status.success(), "{}", text(&check.stderr));
        assert_eq!(shells() - before, 2);

        // What is there already is not sent again, and what only looks the
        // same is.
        for (command, to) in [("cp", "there/"), ("sync", "there/site")] {
            let to = format!("server:{}/{to}", trial.path("").display());
            let copy = || trial.mux(&[command, "--checksum", "site", &to, "--copy-links"]);
            assert!(copy().status.success());
            let there = trial.path("there/site/assets/big.bin");
            let mut bytes = std::fs::read(&there).unwrap();
            bytes[2_000_000] ^= 1;
            std::fs::write(&there, bytes).unwrap();
            on_the_second(&there);
            let before = shells();
            let again = copy();
            assert!(again.status.success(), "{}", text(&again.stderr));
            assert_eq!(shells() - before, 1, "{command}");
            assert_same_tree(&trial.path("site/assets"), &trial.path("there/site/assets"));
        }
        (hash.stdout, check.stdout)
    });
    assert_eq!(has_a_shell, has_none);
}

/// The other machine says that a file is the one that was moved, and moves it.
/// A large one is sent if it does not say so.
#[test]
fn what_was_moved_in_the_source_is_moved_on_another_machine() {
    let Some(trial) = Trial::new() else { return };
    let to = format!("server:{}", trial.path("there").display());
    trial.site();
    std::fs::remove_file(trial.path("site/latest")).unwrap();
    let sync = |more: &[&str]| {
        let output = trial.mux(&[&["sync", "site", &to, "--delete"], more].concat());
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    };
    let number = |path: &str| {
        let found = std::fs::metadata(trial.path("there").join(path)).unwrap();
        std::os::unix::fs::MetadataExt::ino(&found)
    };
    let rename = |from: &str, to: &str| {
        std::fs::rename(trial.path("site").join(from), trial.path("site").join(to)).unwrap();
        on_the_second(&trial.path("site"));
    };
    sync(&[]);
    let (big, note) = (number("assets/big.bin"), number("assets/note.txt"));

    std::fs::create_dir_all(trial.path("site/a/b")).unwrap();
    rename("assets/big.bin", "a/b/large.bin");
    rename("assets/note.txt", "a/note.txt");
    let steps = [
        "move\ta/b/large.bin\tfrom assets/big.bin",
        "move\ta/note.txt\tfrom assets/note.txt",
    ];
    let moves = |told: &str| -> Vec<String> {
        let lines = told.lines().filter(|line| line.starts_with("move"));
        lines.map(str::to_owned).collect()
    };
    let planned = sync(&["--dry-run"]);
    assert_eq!(moves(&planned), steps);
    assert_eq!(number("assets/big.bin"), big);
    assert_eq!(sync(&[]), planned);
    assert_eq!((number("a/b/large.bin"), number("a/note.txt")), (big, note));
    assert_same_tree(&trial.path("site"), &trial.path("there"));
    assert!(!trial.path("there/.mux-trash").exists());
    assert_eq!(sync(&[]), "");

    // A name that differs only in its letters may be the same name there.
    rename("a/note.txt", "a/Note.txt");
    assert_eq!(moves(&sync(&[])), ["move\ta/Note.txt\tfrom a/note.txt"]);
    assert_eq!(number("a/Note.txt"), note);

    let script = std::fs::read_to_string(trial.path("ssh")).unwrap();
    std::fs::write(trial.path("ssh"), script.replace("exec sh ;;", "exit 1 ;;")).unwrap();
    rename("a/b/large.bin", "a/b/big.bin");
    rename("a/Note.txt", "a/b/Note.txt");
    let told = sync(&["--no-trash"]);
    assert_eq!(moves(&told), ["move\ta/b/Note.txt\tfrom a/Note.txt"]);
    assert!(told.contains("add\ta/b/big.bin\n"), "{told}");
    assert_ne!(number("a/b/big.bin"), big);
    let [here, there] = ["site", "there"].map(|at| trial.path(at).join("a/b/big.bin"));
    assert_eq!(std::fs::read(here).unwrap(), std::fs::read(there).unwrap());
}

#[test]
fn ssh_file_management_commands_and_moves_work() {
    let Some(trial) = Trial::new() else { return };
    let r = |rel: &str| format!("server:{}", trial.path(rel).display());

    // mkdir, touch, du, tree over SFTP.
    assert!(trial.mux(&["mkdir", &r("box/sub")]).status.success());
    assert!(trial.path("box/sub").is_dir());
    assert!(trial.mux(&["touch", &r("box/sub/a.txt")]).status.success());
    std::fs::write(trial.path("box/sub/a.txt"), b"hello").unwrap();
    assert!(trial.mux(&["touch", &r("box/sub/a.txt")]).status.success());
    assert_eq!(
        std::fs::read(trial.path("box/sub/a.txt")).unwrap(),
        b"hello"
    );

    let du = trial.mux(&["du", &r("box"), "--json"]);
    assert!(du.status.success(), "{}", text(&du.stderr));
    let sz: serde_json::Value = serde_json::from_slice(&du.stdout).unwrap();
    assert_eq!(sz["bytes"], 5);
    assert_eq!(sz["files"], 1);

    // Same-host server-side rename over SFTP.
    let mv = trial.mux(&["mv", &r("box/sub/a.txt"), &r("box/moved.txt")]);
    assert!(mv.status.success(), "{}", text(&mv.stderr));
    assert!(!trial.path("box/sub/a.txt").exists());
    assert_eq!(
        std::fs::read(trial.path("box/moved.txt")).unwrap(),
        b"hello"
    );

    // rmdir removes now-empty sub dir; rm -r --exclude keeps excluded file.
    assert!(trial.mux(&["rmdir", &r("box/sub")]).status.success());
    assert!(!trial.path("box/sub").exists());
    std::fs::write(trial.path("box/drop.log"), b"x").unwrap();
    let rm = trial.mux(&["rm", "-r", &r("box"), "--exclude", "*.txt"]);
    assert!(rm.status.success(), "{}", text(&rm.stderr));
    assert!(!trial.path("box/drop.log").exists());
    assert!(trial.path("box/moved.txt").exists());

    // Cross-place mv from SSH to local moves the file and removes remote source.
    let pull = trial.mux(&["mv", &r("box/moved.txt"), "pulled.txt"]);
    assert!(pull.status.success(), "{}", text(&pull.stderr));
    assert!(!trial.path("box/moved.txt").exists());
    assert_eq!(std::fs::read(trial.path("pulled.txt")).unwrap(), b"hello");
}

/// What no copy can hold, and what syncs took away, is removed with the rest
/// of a folder. What a link leads to is not.
#[test]
fn rm_leaves_nothing_of_a_folder_on_another_machine() {
    let Some(trial) = Trial::new() else { return };
    let r = |path: &str| format!("server:{}", trial.path(path).display());
    let run = |args: &[&str]| {
        let output = trial.mux(args);
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    };
    for folder in ["full/sub", "full/.mux-trash/1.0/sub", "outside"] {
        std::fs::create_dir_all(trial.path(folder)).unwrap();
    }
    for file in [
        "full/sub/file",
        "full/sub/late.mux-part",
        "full/.mux-trash/1.0/sub/old",
        "outside/file",
    ] {
        std::fs::write(trial.path(file), b"x").unwrap();
    }
    let link = |target: &str, path: &str| {
        std::os::unix::fs::symlink(target, trial.path(path)).unwrap();
    };
    link("../outside", "full/out");
    link("sub", "full/in");
    link("gone", "full/sub/lost");
    link("outside", "alone");
    std::os::unix::net::UnixListener::bind(trial.path("full/sub/socket")).unwrap();

    let planned = run(&["rm", "-r", &r("full"), "--dry-run"]);
    assert!(trial.path("full/sub/socket").exists());
    assert_eq!(run(&["rm", "-r", &r("full")]), planned);
    assert_eq!(planned.lines().count(), 12, "{planned}");
    assert!(trial.path("full").symlink_metadata().is_err());

    run(&["rm", &r("alone")]);
    assert!(trial.path("alone").symlink_metadata().is_err());
    assert_eq!(std::fs::read(trial.path("outside/file")).unwrap(), b"x");

    // A move takes the links along that it can, and leaves none behind.
    std::fs::create_dir(trial.path("moved")).unwrap();
    std::fs::write(trial.path("moved/file"), b"x").unwrap();
    link("file", "moved/link");
    run(&["mv", &r("moved"), "here"]);
    assert!(trial.path("moved").symlink_metadata().is_err());
    let link = std::fs::read_link(trial.path("here/link")).unwrap();
    assert_eq!(link, std::path::Path::new("file"));
}

/// A link to a folder is a way to that folder, there as here. One to a file
/// or to nothing is in the way.
#[test]
fn ssh_folders_are_made_and_moved_into_through_a_link() {
    let Some(trial) = Trial::new() else { return };
    std::fs::create_dir(trial.path("release")).unwrap();
    std::fs::write(trial.path("a.txt"), b"hello").unwrap();
    for (target, link) in [("release", "current"), ("a.txt", "file"), ("gone", "lost")] {
        std::os::unix::fs::symlink(target, trial.path(link)).unwrap();
    }
    let at = |path: &str| format!("server:{}", trial.path(path).display());
    for args in [
        vec!["mkdir".to_owned(), at("current")],
        vec!["mkdir".to_owned(), at("current/new/deep")],
        vec!["mv".to_owned(), at("a.txt"), at("current/b.txt")],
        vec![
            "mv".to_owned(),
            at("current/b.txt"),
            at("current/new/a.txt"),
        ],
    ] {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = trial.mux(&args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            text(&output.stderr)
        );
    }
    assert!(trial.path("release/new/deep").is_dir());
    let moved = trial.path("release/new/a.txt");
    assert_eq!(std::fs::read(&moved).unwrap(), b"hello");
    // The link is still one, and leads to where it did.
    let current = std::fs::read_link(trial.path("current")).unwrap();
    assert_eq!(current, Path::new("release"));

    std::fs::copy(&moved, trial.path("a.txt")).unwrap();
    for link in ["file", "file/new", "lost", "lost/new"] {
        let output = trial.mux(&["mkdir", &at(link)]);
        assert!(!output.status.success(), "{link}");
        assert!(!trial.path("gone").exists(), "{link}");
    }
}

#[test]
fn ssh_backup_rejects_an_absolute_alias_of_a_relative_destination() {
    let Some(trial) = Trial::new() else { return };
    std::fs::create_dir(trial.path("local")).unwrap();
    std::fs::create_dir(trial.path("remote")).unwrap();
    std::fs::write(trial.path("remote/file"), b"keep").unwrap();
    let backup = format!("server:{}", trial.path("remote").display());
    let result = trial.mux(&[
        "sync",
        "local",
        "server:remote",
        "--delete",
        "--force",
        "--backup-dir",
        &backup,
    ]);
    assert!(!result.status.success(), "{result:?}");
    assert_eq!(std::fs::read(trial.path("remote/file")).unwrap(), b"keep");
}

#[test]
fn pipes_round_trip_an_ssh_file() {
    use std::io::Write;
    use std::process::Stdio;
    let Some(trial) = Trial::new() else { return };
    let remote = format!("server:{}", trial.path("remote").display());
    let mut child = Command::new(BIN)
        .args(["cp", "-", &remote])
        .env("MUX_SSH", trial.path("ssh"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"abc\0\xff").unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    let received = trial.mux(&["cp", &remote, "-"]);
    assert_eq!(received.stdout, b"abc\0\xff", "{received:?}");
}

#[test]
fn ssh_copy_links_filters_and_backup_dir_work() {
    let Some(trial) = Trial::new() else { return };
    let r = |rel: &str| format!("server:{}", trial.path(rel).display());

    // Set up remote folder with external symlink + files of different sizes.
    std::fs::create_dir_all(trial.path("ext")).unwrap();
    std::fs::write(trial.path("ext/real.txt"), b"external-ssh").unwrap();
    std::fs::create_dir_all(trial.path("remote_src")).unwrap();
    std::fs::write(trial.path("remote_src/small.txt"), b"x").unwrap();
    std::fs::write(trial.path("remote_src/large.bin"), vec![b'q'; 2048]).unwrap();
    std::os::unix::fs::symlink(
        trial.path("ext/real.txt"),
        trial.path("remote_src/link.txt"),
    )
    .unwrap();

    // --min-size filters over SFTP.
    let ls = trial.mux(&["ls", &r("remote_src"), "--min-size", "1K"]);
    assert!(ls.status.success(), "{}", text(&ls.stderr));
    let listed = text(&ls.stdout);
    assert!(listed.contains("large.bin"), "{listed}");
    assert!(!listed.contains("small.txt"), "{listed}");

    // -L follows the external symlink over SFTP and copies its target bytes.
    let copied = trial.mux(&["cp", "-L", &r("remote_src"), "fetched"]);
    assert!(copied.status.success(), "{}", text(&copied.stderr));
    assert!(
        !trial
            .path("fetched/link.txt")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read(trial.path("fetched/link.txt")).unwrap(),
        b"external-ssh"
    );

    // Symlink loop on SFTP host is caught with -L.
    std::fs::create_dir_all(trial.path("loop_ssh")).unwrap();
    std::os::unix::fs::symlink(trial.path("loop_ssh"), trial.path("loop_ssh/again")).unwrap();
    let looped = trial.mux(&["ls", "-L", &r("loop_ssh")]);
    assert!(!looped.status.success());
    assert!(
        text(&looped.stderr).contains("loop"),
        "{}",
        text(&looped.stderr)
    );

    // --backup-dir and --suffix on SSH sync --delete.
    std::fs::create_dir_all(trial.path("local_v2")).unwrap();
    std::fs::write(trial.path("local_v2/keep.txt"), b"version-2").unwrap();
    std::fs::create_dir_all(trial.path("remote_dst")).unwrap();
    std::fs::write(trial.path("remote_dst/keep.txt"), b"v1").unwrap();
    std::fs::write(trial.path("remote_dst/extra.txt"), b"old-extra").unwrap();
    let synced = trial.mux(&[
        "sync",
        "local_v2",
        &r("remote_dst"),
        "--delete",
        "--force",
        "--backup-dir",
        &r("remote_bak"),
        "--suffix",
        ".bak",
    ]);
    assert!(synced.status.success(), "{}", text(&synced.stderr));
    assert_eq!(
        std::fs::read(trial.path("remote_dst/keep.txt")).unwrap(),
        b"version-2"
    );
    assert!(!trial.path("remote_dst/extra.txt").exists());
    assert_eq!(
        std::fs::read(trial.path("remote_bak/keep.txt.bak")).unwrap(),
        b"v1"
    );
    assert_eq!(
        std::fs::read(trial.path("remote_bak/extra.txt.bak")).unwrap(),
        b"old-extra"
    );
    std::fs::write(trial.path("local_v2/keep.txt"), b"third").unwrap();
    let again = trial.mux(&[
        "sync",
        "local_v2",
        &r("remote_dst"),
        "--backup-dir",
        &r("remote_bak"),
        "--suffix",
        ".bak",
    ]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert_eq!(
        std::fs::read(trial.path("remote_bak/keep.txt.bak")).unwrap(),
        b"version-2"
    );
}

/// The other machine is this one, so it has the same disk, and says as much
/// of it.
#[test]
fn a_machine_has_as_much_room_as_it_says_itself() {
    let Some(trial) = Trial::new() else { return };
    let site = trial.site();
    let said = trial.mux(&["df", "site", &site, "--json"]);
    assert!(said.status.success(), "{}", text(&said.stderr));
    let lines: Vec<serde_json::Value> = text(&said.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    for (line, place) in lines.iter().zip(["site", &site]) {
        assert_eq!(
            (&line["event"], &line["place"]),
            (&"room".into(), &place.into())
        );
        assert!(line["total"].as_u64().unwrap() > 0);
        assert_eq!(line["total"], lines[0]["total"]);
        assert!(line["free"].as_u64() <= line["total"].as_u64());
    }
    let shown = trial.mux(&["df", &site]);
    let fields: Vec<_> = text(&shown.stdout)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(fields[0], lines[0]["total"].to_string());
    assert_eq!(fields[3], site);
    assert!(
        text(&shown.stderr).contains(" free of "),
        "{}",
        text(&shown.stderr)
    );
}
