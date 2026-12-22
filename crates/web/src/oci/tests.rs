//! A registry read as a source, from one that behaves and from one that
//! does not.

use super::*;
use engine::conformance::{Memory, Sample, check_source};
use model::artifact::{EntryKind, MIN_CHUNK_SIZE, Tree};
use model::location::Location;
use model::place::Verification;
use server::{LOGIN, MANIFEST, Registry as Server, Shelf, sha};

#[path = "../../tests/oci/server.rs"]
mod server;

fn place(text: &str) -> Image {
    let Location::Image(image) = Location::parse(text, &crate::PROTOCOLS).unwrap() else {
        panic!("not a place in a registry")
    };
    image
}

fn nobody(_: &str) -> Option<Login> {
    None
}

fn me() -> Login {
    Login::Basic(LOGIN.into())
}

async fn pulled(server: &Server, rest: &str) -> Result<Pulled, Failure> {
    let place = place(&format!("oci://{}/org/sample{rest}", server.host));
    let registry = Registry::new(&place, nobody)?;
    Pulled::at(registry, &place, None, &mut Selection::default()).await
}

async fn paths(source: &Pulled) -> Vec<String> {
    let described = source.describe().await.unwrap();
    let files = described
        .entries
        .into_iter()
        .filter(|(entry, _)| entry.is_file());
    files.map(|(entry, _)| entry.path).collect()
}

/// The sample of the conformance suite, as an artifact of named files.
fn shelf_of(sample: &Sample) -> Shelf {
    let entries = sample.artifact.entries().iter().zip(&sample.files);
    let files: Vec<(&str, &[u8])> = entries
        .filter(|(entry, _)| entry.is_file())
        .map(|(entry, bytes)| (entry.path.as_str(), bytes.as_slice()))
        .collect();
    let mut shelf = Shelf::default();
    shelf.artifact("v1", &files);
    shelf
}

#[tokio::test]
async fn an_artifact_of_files_passes_the_checks_of_a_source() {
    let sample = Sample::new().unwrap();
    let server = Server::start(shelf_of(&sample)).await;
    let source = pulled(&server, ":v1").await.unwrap();
    check_source(&source, &sample).await.unwrap();
    let shown = format!("{source:?}");
    assert!(!shown.contains("private"), "{shown}");
}

/// A token that is good for two requests is made again as often as it has
/// to be, and a registry that sends whole blobs is read as one stream.
#[tokio::test]
async fn a_token_runs_out_and_a_registry_may_not_send_parts() {
    let sample = Sample::new().unwrap();
    let mut shelf = shelf_of(&sample);
    shelf.uses = Some(2);
    shelf.whole_blobs = true;
    let server = Server::start(shelf).await;
    let source = pulled(&server, ":v1").await.unwrap();
    check_source(&source, &sample).await.unwrap();
    assert!(server.asked("/token?") > 2);
}

/// An image is copied as a layout: a file that says where it begins, and
/// everything else once, under its digest and checked against it.
#[tokio::test]
async fn an_image_is_copied_whole_as_a_layout() {
    let mut shelf = Shelf::default();
    let root = shelf.image("v1", &["linux/amd64", "linux/arm64/v8", "windows/amd64"]);
    let blobs = shelf.blobs.clone();
    let server = Server::start(shelf).await;
    let source = pulled(&server, ":v1").await.unwrap();
    let there = paths(&source).await;
    // The index, a manifest, a config and a layer for each platform, one
    // layer they share, and the two files of the layout itself.
    assert_eq!(there.len(), 1 + 3 * 3 + 1 + 2, "{there:?}");
    for digest in blobs.keys() {
        let path = format!("blobs/{}", digest.replace(':', "/"));
        assert!(there.contains(&path), "{path}");
    }

    let made = std::sync::OnceLock::new();
    let source: Arc<dyn Source> = Arc::new(source);
    let copied = engine::copy(
        vec![source],
        None,
        MIN_CHUNK_SIZE,
        |tree: &Arc<Tree>| {
            made.get_or_init(|| Arc::new(Memory::new(tree.clone())))
                .clone()
        },
        engine::Options::default(),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    assert_eq!(copied.verification, Some(Verification::Verified));
    let place = made.get().unwrap();
    let file = |path: &str| {
        let at = copied
            .tree
            .entries()
            .iter()
            .position(|entry| entry.path == path);
        at.map_or_else(|| panic!("no {path}"), |at| place.committed(at).unwrap())
    };
    for (at, entry) in copied.tree.entries().iter().enumerate() {
        if let (EntryKind::File { .. }, Some(hex)) =
            (&entry.kind, entry.path.strip_prefix("blobs/sha256/"))
        {
            let bytes = place.committed(at).unwrap();
            assert_eq!(sha(&bytes), format!("sha256:{hex}"));
        }
    }
    let index: serde_json::Value = serde_json::from_slice(&file("index.json")).unwrap();
    let first = &index["manifests"][0];
    assert_eq!(
        (&first["digest"], &first["size"]),
        (&root["digest"], &root["size"])
    );
    let names = &first["annotations"];
    assert_eq!(names["org.opencontainers.image.ref.name"], "v1");
    assert_eq!(
        names["io.containerd.image.name"],
        format!("{}/org/sample:v1", server.host)
    );
    assert_eq!(file("oci-layout"), br#"{"imageLayoutVersion":"1.0.0"}"#);
}

#[tokio::test]
async fn one_platform_one_file_or_one_digest_is_all_that_is_asked_for() {
    let mut shelf = Shelf::default();
    let root = shelf.image("v1", &["linux/amd64", "linux/arm/v6", "linux/arm/v7"]);
    let server = Server::start(shelf).await;
    let one = pulled(&server, ":v1?platform=linux/arm/v7").await.unwrap();
    assert_eq!(
        paths(&one).await.len(),
        4 + 2,
        "one manifest, its config and layers"
    );
    assert_eq!(
        server.asked("/manifests/"),
        3,
        "a refusal, the index and one manifest"
    );
    // Without a variant the first is taken, as Docker does.
    assert!(pulled(&server, ":v1?platform=linux/arm").await.is_ok());
    let Err(Failure::Absent(why)) = pulled(&server, ":v1?platform=linux/riscv64").await else {
        panic!("it is not there")
    };
    assert!(
        why.contains("linux/amd64, linux/arm/v6, linux/arm/v7"),
        "{why}"
    );

    let digest = root["digest"].as_str().unwrap();
    let by_digest = pulled(&server, &format!("@{digest}")).await.unwrap();
    assert_eq!(paths(&by_digest).await.len(), 1 + 9 + 1 + 2);
    let index = pulled(&server, ":v1/index.json").await.unwrap();
    assert_eq!(index.description.name, "index.json");
    let len = u32::try_from(index.description.entries[0].0.size()).unwrap();
    let text = index.read(0, 0, len).await.unwrap();
    assert!(text.starts_with(b"{"));
    let blobs = pulled(&server, ":v1/blobs").await.unwrap();
    assert_eq!(paths(&blobs).await.len(), 1 + 9 + 1);
    for (rest, absent) in [
        (":v2", true),
        (":v1/nothing", true),
        (":v1/index.json/", false),
    ] {
        let refused = pulled(&server, rest).await.unwrap_err();
        assert_eq!(
            matches!(refused, Failure::Absent(_)),
            absent,
            "{rest}: {refused}"
        );
    }
}

#[tokio::test]
async fn a_chart_is_the_file_that_helm_pull_leaves() {
    let mut shelf = Shelf::default();
    let config = shelf.blob("application/vnd.cncf.helm.config.v1+json", b"{}");
    let chart = shelf.blob(
        "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
        b"chart",
    );
    let signed = shelf.blob(
        "application/vnd.cncf.helm.chart.provenance.v1.prov",
        b"signed",
    );
    let body = serde_json::json!({"schemaVersion": 2, "config": config, "layers": [chart, signed]});
    // It says its kind only in the header of the answer.
    shelf.manifest(Some("1.2.3"), MANIFEST, &body);
    let server = Server::start(shelf).await;
    let source = pulled(&server, ":1.2.3").await.unwrap();
    assert_eq!(
        paths(&source).await,
        ["sample-1.2.3.tgz", "sample-1.2.3.tgz.prov"]
    );
}

#[tokio::test]
async fn a_manifest_that_is_not_the_one_named_is_refused() {
    let mut shelf = Shelf::default();
    let root = shelf.image("v1", &["linux/amd64"]);
    let digest = root["digest"].as_str().unwrap().to_owned();
    let child = shelf
        .manifests
        .keys()
        .find(|name| *name != "v1" && **name != digest);
    let child = child.unwrap().clone();
    let server = Server::start(shelf).await;
    let mut kept = None;
    for name in [child, digest.clone()] {
        server.change(|shelf| {
            let held = shelf.manifests.get_mut(&name).unwrap();
            kept = Some(held.1.clone());
            held.1.push(b' ');
        });
        let refused = pulled(&server, &format!("@{digest}")).await.unwrap_err();
        assert!(matches!(refused, Failure::Corrupt(_)), "{refused}");
        server.change(|shelf| shelf.manifests.get_mut(&name).unwrap().1 = kept.take().unwrap());
        assert!(pulled(&server, &format!("@{digest}")).await.is_ok());
    }
}

#[tokio::test]
async fn what_is_no_manifest_or_names_files_badly_is_refused() {
    let mut shelf = Shelf::default();
    let config = shelf.blob("application/json", b"{}");
    let several = serde_json::json!([]);
    for (tag, body) in [
        ("text", serde_json::json!("no")),
        ("neither", serde_json::json!({"schemaVersion": 2})),
        (
            "both",
            serde_json::json!({"manifests": several, "config": config, "layers": []}),
        ),
        (
            "old",
            serde_json::json!({"schemaVersion": 1, "fsLayers": []}),
        ),
    ] {
        shelf.manifest(Some(tag), MANIFEST, &body);
    }
    let odd = serde_json::json!({"mediaType": "text/html", "config": config, "layers": []});
    shelf.manifest(Some("kind"), MANIFEST, &odd);
    for (tag, names) in [
        ("up", ["../a", "b"]),
        ("twice", ["a", "a"]),
        ("under", ["a", "a/b"]),
    ] {
        shelf.artifact(tag, &[(names[0], b"1"), (names[1], b"2")]);
    }
    let server = Server::start(shelf).await;
    for tag in [
        "text", "neither", "both", "old", "kind", "up", "twice", "under",
    ] {
        let refused = pulled(&server, &format!(":{tag}")).await.unwrap_err();
        assert!(matches!(refused, Failure::Corrupt(_)), "{tag}: {refused}");
    }
}

#[tokio::test]
async fn a_locked_registry_is_shown_a_login_and_no_message_shows_a_secret() {
    let sample = Sample::new().unwrap();
    let mut shelf = shelf_of(&sample);
    shelf.locked = true;
    let server = Server::start(shelf).await;
    let refused = pulled(&server, ":v1").await.unwrap_err();
    let Failure::Fatal(why) = refused else {
        panic!("{refused:?}")
    };
    assert!(
        why.contains(&format!("docker login {}", server.host)),
        "{why}"
    );
    assert!(!why.contains("private-"), "{why}");

    let place = place(&format!("oci://{}/org/sample:v1", server.host));
    let registry = Registry::new(&place, |_| Some(me())).unwrap();
    let source = Pulled::at(registry, &place, None, &mut Selection::default()).await;
    check_source(&source.unwrap(), &sample).await.unwrap();
}

#[test]
fn a_challenge_is_read_with_the_commas_in_it() {
    let read =
        Challenge::read(r#"Bearer realm="https://a.io/t",service="a, b",scope="x:y:pull,push""#);
    let expected = Challenge::Bearer {
        realm: "https://a.io/t".into(),
        service: Some("a, b".into()),
        scope: Some("x:y:pull,push".into()),
    };
    assert_eq!(read, Some(expected));
    assert_eq!(Challenge::read("Basic realm=\"x\""), Some(Challenge::Basic));
    assert_eq!(Challenge::read("Basic"), Some(Challenge::Basic));
    for odd in ["", "Bearer", "Bearer service=\"x\"", "Digest realm=\"x\""] {
        assert_eq!(Challenge::read(odd), None, "{odd}");
    }
}

#[tokio::test]
async fn a_token_is_asked_for_only_where_a_login_may_be_shown() {
    let registry = Registry::new(&place("oci://ghcr.io/org/app:v1"), nobody).unwrap();
    // In the clear, to another machine or to this one, and with a login in
    // the address.
    for realm in [
        "http://a.io/t",
        "http://127.0.0.1:1/t",
        "https://u:p@a.io/t",
        "ftp://a.io",
        "x",
    ] {
        let asked = registry.token(realm, None, "s", Some(me())).await;
        let Err(Failure::Fatal(why)) = asked else {
            panic!("{realm}: {asked:?}")
        };
        assert_eq!(why, ASTRAY, "{realm}");
    }
}
