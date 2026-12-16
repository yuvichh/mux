use super::*;
use engine::conformance::{Sample, check_source};
use model::location::Location;
use server::{COMMIT, File, SHA, TOKEN};

#[path = "../../tests/hub/server.rs"]
mod server;

fn place(text: &str) -> Hub {
    let Location::Hub(hub) = Location::parse(text, &crate::PROTOCOLS).unwrap() else {
        panic!("not a Hub location")
    };
    hub
}

async fn snapshot(endpoint: &str, path: &str) -> Result<Snapshot, Failure> {
    let hub = Connection::new(endpoint, Some(TOKEN))?;
    Snapshot::at(hub, &place(path), None, &mut Selection::default()).await
}

#[tokio::test]
async fn pinned_snapshots_pass_shared_source_checks_through_a_signed_redirect() {
    let sample = Sample::new().unwrap();
    let files = sample
        .artifact
        .entries()
        .iter()
        .zip(&sample.files)
        .filter(|(entry, _)| entry.is_file())
        .map(|(entry, bytes)| File {
            path: entry.path.clone(),
            bytes: bytes.clone(),
            digest: Some(model::hex::encode(
                ring::digest::digest(&ring::digest::SHA256, bytes).as_ref(),
            )),
        })
        .collect();
    let endpoint = server::start(files).await;
    let source = snapshot(&endpoint, "hf://org/sample@refs%2Fpr%2F8")
        .await
        .unwrap();
    assert!(!format!("{source:?}").contains(TOKEN));
    check_source(&source, &sample).await.unwrap();
    for (known, data) in source.description.known.iter().zip(&sample.files) {
        if !data.is_empty() {
            assert_eq!(
                known.digest.unwrap().bytes(),
                ring::digest::digest(&ring::digest::SHA256, data).as_ref()
            );
        }
    }
}

#[tokio::test]
async fn a_changed_commit_wrong_range_or_missing_body_is_not_a_download() {
    let endpoint = server::start(
        ["changed", "wrong-range", "missing"]
            .map(|name| File {
                path: name.to_owned(),
                bytes: b"abc".to_vec(),
                digest: Some(SHA.into()),
            })
            .into(),
    )
    .await;
    for name in ["changed", "wrong-range", "missing"] {
        let source = snapshot(&endpoint, &format!("hf://spaces/org/sample/{name}"))
            .await
            .unwrap();
        let error = source.read(0, 1, 1).await.unwrap_err().to_string();
        assert!(!error.contains("private-link"), "{error}");
    }
}

#[test]
fn invalid_or_ambiguous_metadata_is_never_a_partial_snapshot() {
    let check = |revision: &Revision| {
        revision.describe(&place("hf://org/sample"), None, &mut Selection::default())
    };
    let blob = |name: &str| Blob {
        rfilename: name.into(),
        size: 3,
        id: COMMIT.into(),
        lfs: None,
    };
    for names in [
        vec![],
        vec!["../outside"],
        vec!["a", "a"],
        vec!["a", "a/b"],
        vec!["a/../b"],
    ] {
        let revision = Revision {
            sha: COMMIT.into(),
            siblings: names.into_iter().map(blob).collect(),
        };
        assert!(check(&revision).is_err());
    }
    let mut revision = Revision {
        sha: COMMIT.into(),
        siblings: vec![blob("file")],
    };
    for (size, sha256) in [(4, SHA), (3, "bad")] {
        revision.siblings[0].lfs = Some(Lfs {
            sha256: sha256.into(),
            size,
        });
        assert!(check(&revision).is_err());
    }
    for url in [
        "file:///tmp",
        "https://secret@example.org",
        "https://example.org/?secret",
        "http://example.org",
    ] {
        assert!(
            !Connection::new(url, Some(TOKEN))
                .unwrap_err()
                .to_string()
                .contains("secret")
        );
    }
}
