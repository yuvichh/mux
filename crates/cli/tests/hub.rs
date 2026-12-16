#![cfg(feature = "web")]

#[path = "../../web/tests/hub/server.rs"]
mod server;

use server::{File, SHA, TOKEN};
use std::process::{Command, Output};

fn mux(endpoint: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mux"))
        .args(args)
        .env("HF_ENDPOINT", endpoint)
        .env("HF_TOKEN", TOKEN)
        .output()
        .unwrap()
}

fn success(endpoint: &str, args: &[&str]) -> Vec<u8> {
    let output = mux(endpoint, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[tokio::test(flavor = "multi_thread")]
async fn hub_files_folders_and_filters_use_the_same_snapshot() {
    let endpoint = server::start(vec![
        File {
            path: "nested/a #.bin".into(),
            bytes: b"abc".to_vec(),
            digest: Some(SHA.into()),
        },
        File {
            path: "nested/config.json".into(),
            bytes: b"{}".to_vec(),
            digest: None,
        },
        File {
            path: "other".into(),
            bytes: b"else".to_vec(),
            digest: None,
        },
    ])
    .await;
    let file = "hf://datasets/org/sample@v1/nested/a #.bin";
    let folder = "hf://datasets/org/sample@v1/nested/";
    let probe = success(&endpoint, &["probe", file, "--json"]);
    let probe: serde_json::Value = serde_json::from_slice(&probe).unwrap();
    assert_eq!(probe["checked"], "verified");
    assert_eq!(probe["digests"][0]["digest"], format!("sha256:{SHA}"));
    assert_eq!(success(&endpoint, &["get", file, "-"]), b"abc");
    let destination = tempfile::tempdir().unwrap();
    let dir = destination.path().join("copy");
    let to = dir.to_str().unwrap();
    success(&endpoint, &["cp", folder, to, "--exclude", "*.json"]);
    assert_eq!(std::fs::read(dir.join("a #.bin")).unwrap(), b"abc");
    assert!(!dir.join("config.json").exists());
    assert!(!dir.join("other").exists());
    std::fs::write(dir.join("a #.bin"), b"bad").unwrap();
    success(&endpoint, &["sync", folder, to]);
    assert_eq!(std::fs::read(dir.join("a #.bin")).unwrap(), b"abc");
    assert_eq!(std::fs::read(dir.join("config.json")).unwrap(), b"{}");
    assert_eq!(success(&endpoint, &["sync", folder, to]), b"");
    assert!(!mux(&endpoint, &["cp", to, folder]).status.success());
    assert!(
        !mux(&endpoint, &["sync", folder, to, "--two-way"])
            .status
            .success()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_lfs_bytes_and_denied_access_reach_neither_stdout_nor_disk() {
    let endpoint = server::start(vec![File {
        path: "file".into(),
        bytes: b"bad".to_vec(),
        digest: Some(SHA.into()),
    }])
    .await;
    let file = "hf://org/sample/file";
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("output");
    for to in ["-", path.to_str().unwrap()] {
        let result = mux(&endpoint, &["cp", file, to]);
        assert!(!result.status.success());
        assert_eq!(result.stdout, b"");
        assert!(!path.exists());
    }
    let denied = Command::new(env!("CARGO_BIN_EXE_mux"))
        .args(["probe", file])
        .env("HF_ENDPOINT", endpoint)
        .env("HF_TOKEN", "wrong-secret")
        .output()
        .unwrap();
    assert!(!denied.status.success());
    let message = String::from_utf8_lossy(&denied.stderr);
    assert!(
        message.contains("HF_TOKEN")
            && !message.contains("wrong-secret")
            && !message.contains("private-error"),
        "{message}"
    );
}
