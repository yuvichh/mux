//! Drives the real binary against a container registry of the tests.
#![cfg(feature = "web")]

#[allow(
    dead_code,
    reason = "the web crate changes what the registry holds while it is read"
)]
#[path = "../../web/tests/oci/server.rs"]
mod server;

use server::{LOGIN, Registry, Shelf, sha};
use std::path::Path;
use std::process::{Command, Output};

struct Trial {
    registry: Registry,
    tmp: tempfile::TempDir,
}

impl Trial {
    async fn new(fill: impl FnOnce(&mut Shelf)) -> Self {
        let mut shelf = Shelf::default();
        fill(&mut shelf);
        let trial = Self {
            registry: Registry::start(shelf).await,
            tmp: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(trial.tmp.path().join("docker")).unwrap();
        trial
    }

    fn place(&self, rest: &str) -> String {
        format!("oci://{}/org/sample{rest}", self.registry.host)
    }

    /// Runs `mux` with no login but what is in the trial's own folder.
    async fn mux(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mux"));
        command
            .args(args)
            .current_dir(self.tmp.path())
            .env("DOCKER_CONFIG", self.tmp.path().join("docker"))
            .env_remove("REGISTRY_AUTH_FILE")
            .env_remove("XDG_RUNTIME_DIR");
        tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap()
    }

    async fn runs(&self, args: &[&str]) -> Vec<u8> {
        let output = self.mux(args).await;
        assert!(output.status.success(), "{args:?}: {}", said(&output));
        output.stdout
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_image_is_copied_synced_listed_and_read() {
    let trial = Trial::new(|shelf| {
        shelf.image("v1", &["linux/amd64", "linux/arm64"]);
    })
    .await;
    let image = trial.place(":v1?platform=linux/arm64");
    let copied = trial.runs(&["get", &image]).await;
    let copied = String::from_utf8(copied).unwrap();
    assert!(copied.trim_end().ends_with("verified"), "{copied}");
    let layout = trial.tmp.path().join("sample");
    let blobs: Vec<_> = std::fs::read_dir(layout.join("blobs/sha256"))
        .unwrap()
        .collect();
    assert_eq!(blobs.len(), 4, "a manifest, a config and two layers");
    for blob in blobs {
        let path = blob.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(sha(&read(&path)), format!("sha256:{name}"));
    }
    // A second run reads no blob, by a copy and by a sync.
    let before = trial.registry.asked("/blobs/");
    trial.runs(&["sync", &image, "sample"]).await;
    assert_eq!(trial.registry.asked("/blobs/"), before);

    let listed = trial.runs(&["ls", &trial.place(":v1/")]).await;
    assert!(String::from_utf8(listed).unwrap().contains("index.json"));
    let index = trial.runs(&["cat", &trial.place(":v1/index.json")]).await;
    assert!(index.starts_with(b"{"));

    for refused in [
        &["cp", "sample", &image][..],
        &["sync", &image, "sample", "--two-way"],
        &["cp", &image, "x", "--mirror", "https://example.org/a"],
    ] {
        assert_eq!(
            trial.mux(refused).await.status.code(),
            Some(2),
            "{refused:?}"
        );
    }
    let missing = trial.mux(&["get", &trial.place(":v2")]).await;
    assert_eq!(missing.status.code(), Some(3), "{}", said(&missing));
}

/// Bytes that are not the ones the registry named reach neither the disk
/// nor standard output.
#[tokio::test(flavor = "multi_thread")]
async fn a_blob_with_other_bytes_is_not_kept() {
    let trial = Trial::new(|shelf| {
        shelf.artifact("v1", &[("weights.bin", b"right")]);
        shelf.blobs.insert(sha(b"right"), b"wrong".to_vec());
    })
    .await;
    let file = trial.place(":v1/weights.bin");
    for to in ["-", "out.bin"] {
        let refused = trial.mux(&["cp", &file, to]).await;
        assert!(!refused.status.success());
        assert_eq!(refused.stdout, b"");
        assert!(!trial.tmp.path().join("out.bin").exists());
    }
}

/// What `docker login` leaves lets mux in, and no message shows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_docker_left_is_used() {
    let trial = Trial::new(|shelf| {
        shelf.artifact("v1", &[("notes.txt", b"for members")]);
        shelf.locked = true;
    })
    .await;
    let file = trial.place(":v1/notes.txt");
    let refused = trial.mux(&["cat", &file]).await;
    assert!(!refused.status.success());
    assert!(
        said(&refused).contains("docker login"),
        "{}",
        said(&refused)
    );

    let login = |auth: &str| {
        let host = &trial.registry.host;
        let text = format!(r#"{{"auths":{{"{host}":{{"auth":"{auth}"}}}}}}"#);
        std::fs::write(trial.tmp.path().join("docker/config.json"), text).unwrap();
    };
    // `me:wrong-word`
    login("bWU6d3Jvbmctd29yZA==");
    let wrong = trial.mux(&["cat", &file]).await;
    assert!(!wrong.status.success());
    for secret in ["wrong-word", "bWU6", "private-"] {
        assert!(!said(&wrong).contains(secret), "{}", said(&wrong));
    }
    login(LOGIN);
    assert_eq!(trial.runs(&["cat", &file]).await, b"for members");
}

/// A program that keeps logins is asked for the one of this registry.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_keeps_logins_is_asked() {
    use std::os::unix::fs::PermissionsExt;
    let trial = Trial::new(|shelf| {
        shelf.artifact("v1", &[("notes.txt", b"for members")]);
        shelf.locked = true;
    })
    .await;
    let bin = trial.tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let program = bin.join("docker-credential-of-tests");
    let host = &trial.registry.host;
    let text = format!(
        "#!/bin/sh\n[ \"$1\" = get ] && [ \"$(cat)\" = '{host}' ] || exit 1\n\
         echo '{{\"ServerURL\":\"{host}\",\"Username\":\"me\",\"Secret\":\"secret-word\"}}'\n"
    );
    std::fs::write(&program, text).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = r#"{"credsStore":"of-tests"}"#;
    std::fs::write(trial.tmp.path().join("docker/config.json"), config).unwrap();

    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut command = Command::new(env!("CARGO_BIN_EXE_mux"));
    command
        .args(["cat", &trial.place(":v1/notes.txt")])
        .env("DOCKER_CONFIG", trial.tmp.path().join("docker"))
        .env_remove("REGISTRY_AUTH_FILE")
        .env("PATH", path);
    let output = tokio::task::spawn_blocking(move || command.output().unwrap());
    let output = output.await.unwrap();
    assert!(output.status.success(), "{}", said(&output));
    assert_eq!(output.stdout, b"for members");
}
