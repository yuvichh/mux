//! What a store holds, read as a source: from a store in memory, which
//! holds what it is given and nothing else.

mod bucket;

use crate::reach::{self, Signing};
use crate::{Asked, Objects};
use bucket::Bucket;
use engine::conformance::{Memory, Sample, check_source};
use model::artifact::{EntryKind, FileDigest, Hash, MIN_CHUNK_SIZE, Tree};
use model::location::Cloud;
use model::place::{Failure, Source, Verification};
use opendal::Operator;
use std::sync::Arc;

/// A store with nothing in it.
fn empty() -> Operator {
    Operator::new(opendal::services::Memory::default()).unwrap()
}

/// A store that holds `objects`, each a path and its bytes.
async fn holding(objects: &[(&str, &[u8])]) -> Operator {
    let store = empty();
    for (path, bytes) in objects {
        store.write(path, bytes.to_vec()).await.unwrap();
    }
    store
}

/// The place `path` in a bucket.
fn at(path: &str) -> Cloud {
    Cloud {
        scheme: "s3".into(),
        bucket: "box".into(),
        path: path.into(),
    }
}

async fn found(store: &Operator, path: &str) -> Result<Objects, Failure> {
    Objects::over(store.clone(), &at(path), Asked::default()).await
}

/// The paths of what a source describes, a folder with `/` at its end.
async fn paths(source: &Objects) -> Vec<String> {
    let described = source.describe().await.unwrap();
    let entries = described.entries.iter();
    entries
        .map(|(entry, _)| match entry.kind {
            EntryKind::Directory => format!("{}/", entry.path),
            _ => entry.path.clone(),
        })
        .collect()
}

/// The kind of a failure, to compare it by.
fn kind<T>(result: &Result<T, Failure>) -> &'static str {
    match result {
        Ok(_) => "fine",
        Err(Failure::Unreachable(_)) => "unreachable",
        Err(Failure::Absent(_)) => "absent",
        Err(Failure::Corrupt(_)) => "corrupt",
        Err(Failure::Changed(_)) => "changed",
        Err(Failure::Fatal(_)) => "fatal",
    }
}

/// A store that holds the files of the sample below `sample/`.
async fn with_the_sample(sample: &Sample) -> Operator {
    let store = empty();
    let entries = sample.artifact.tree().entries().iter();
    for (entry, bytes) in entries.zip(&sample.files) {
        if entry.is_file() {
            let path = format!("sample/{}", entry.path);
            store.write(&path, bytes.clone()).await.unwrap();
        }
    }
    store
}

#[tokio::test]
async fn what_is_below_a_path_is_a_source() {
    let sample = Sample::new().unwrap();
    let store = with_the_sample(&sample).await;
    let source = found(&store, "sample").await.unwrap();
    assert_eq!(check_source(&source, &sample).await, Ok(()));
    assert_eq!(source.left_out(), 0);
}

#[tokio::test]
async fn one_object_is_a_source_of_one_file() {
    let sample = Sample::of(&[("", Some(3 * MIN_CHUNK_SIZE as usize + 5))]).unwrap();
    let store = holding(&[("deep/in/sample", &sample.files[0])]).await;
    let source = found(&store, "deep/in/sample").await.unwrap();
    assert_eq!(check_source(&source, &sample).await, Ok(()));
}

#[tokio::test]
async fn a_folder_arrives_as_it_is_in_the_store() {
    let sample = Sample::new().unwrap();
    let store = with_the_sample(&sample).await;
    let source: Arc<dyn Source> = Arc::new(found(&store, "sample").await.unwrap());
    let made = std::sync::OnceLock::new();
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

    let place = made.get().unwrap();
    for (file, bytes) in sample.files.iter().enumerate() {
        if copied.tree.entries()[file].is_file() {
            assert_eq!(place.committed(file).as_ref(), Some(bytes), "file {file}");
        }
    }
    assert_eq!(copied.fetched, copied.tree.total_size());
    // Nothing says what the bytes have to be, so the copy is as good as
    // the store's word that no object changed while it was read.
    assert_eq!(copied.verification, Some(Verification::Consistent));
}

#[tokio::test]
async fn a_copy_takes_the_name_of_the_last_part_of_the_path() {
    let store = holding(&[("a/b/c.txt", b"c"), ("top.txt", b"t")]).await;
    let name = |source: Objects| async move { source.describe().await.unwrap().name };
    assert_eq!(
        name(found(&store, "a/b/c.txt").await.unwrap()).await,
        "c.txt"
    );
    assert_eq!(name(found(&store, "a/b").await.unwrap()).await, "b");
    assert_eq!(name(found(&store, "a").await.unwrap()).await, "a");
    // All of a bucket is called what the bucket is.
    let whole = found(&store, "").await.unwrap();
    assert_eq!(
        paths(&whole).await,
        ["/", "a/", "a/b/", "a/b/c.txt", "top.txt"]
    );
    assert_eq!(name(whole).await, "box");
}

#[tokio::test]
async fn a_path_is_a_folder_only_at_a_slash() {
    let store = holding(&[("logs/a", b"1"), ("logs-old/b", b"2"), ("logsmith", b"3")]).await;
    let source = found(&store, "logs").await.unwrap();
    assert_eq!(paths(&source).await, ["/", "a"]);
}

#[tokio::test]
async fn nothing_at_a_path_is_said_and_an_empty_bucket_is_an_empty_folder() {
    let store = holding(&[("here", b"1")]).await;
    let missing = found(&store, "there").await;
    assert_eq!(
        missing.unwrap_err(),
        Failure::Absent("nothing is at s3://box/there".into())
    );
    let nothing = found(&empty(), "").await.unwrap();
    assert_eq!(paths(&nothing).await, ["/"]);
}

#[tokio::test]
async fn names_no_folder_could_hold_are_left_out_and_counted() {
    let store = holding(&[
        ("in/fine", b"1"),
        ("in/../up", b"2"),
        ("in/c:d", b"4"),
        ("in/both", b"5"),
        ("in/both/inside", b"6"),
    ])
    .await;
    let source = found(&store, "in").await.unwrap();
    assert_eq!(paths(&source).await, ["/", "both/", "both/inside", "fine"]);
    assert_eq!(source.left_out(), 3);
}

#[tokio::test]
async fn an_object_that_changes_after_it_was_found_ends_the_read() {
    let store = holding(&[("in/grows", b"before"), ("in/goes", b"here")]).await;
    let source = found(&store, "in").await.unwrap();
    assert_eq!(paths(&source).await, ["/", "goes", "grows"]);

    store
        .write("in/grows", b"and after".to_vec())
        .await
        .unwrap();
    store.delete("in/goes").await.unwrap();
    assert_eq!(kind(&source.open(1, 0, 4).await), "changed");
    assert_eq!(kind(&source.open(2, 0, 6).await), "changed");
}

#[tokio::test]
async fn only_a_file_is_opened_and_only_for_bytes_it_has() {
    let store = holding(&[("in/sub/file", b"12345")]).await;
    let source = found(&store, "in").await.unwrap();
    assert_eq!(paths(&source).await, ["/", "sub/", "sub/file"]);
    assert_eq!(kind(&source.open(1, 0, 1).await), "absent");
    assert_eq!(kind(&source.open(9, 0, 1).await), "absent");
    assert_eq!(kind(&source.open(2, 3, 3).await), "absent");
    assert_eq!(kind(&source.open(2, u64::MAX, 2).await), "absent");
    assert_eq!(source.read(2, 3, 2).await.unwrap(), b"45");
}

#[tokio::test]
async fn a_digest_is_said_of_one_object_and_not_of_a_folder() {
    let store = holding(&[("in/file", b"12345")]).await;
    let digest = FileDigest::Blake3(Hash::of(b"12345"));
    let asked = Asked {
        digest: Some(digest),
        ..Asked::default()
    };
    let one = Objects::over(store.clone(), &at("in/file"), asked).await;
    let described = one.unwrap().describe().await.unwrap();
    assert_eq!(described.known[0].digest, Some(digest));

    let folder = Objects::over(store, &at("in"), asked).await;
    assert_eq!(
        folder.unwrap_err(),
        Failure::Fatal(
            "s3://box/in is not one object, and a digest can be given of one object only".into()
        )
    );
}

/// What the environment says to reach `bucket`, and `more` besides.
fn naming<'a>(
    bucket: &Bucket,
    more: &'a [(&'a str, &'a str)],
) -> impl Fn(&str) -> Option<String> + Sync + 'a {
    let endpoint = bucket.endpoint();
    move |name: &str| match name {
        "AWS_ENDPOINT_URL" => Some(endpoint.clone()),
        name => more
            .iter()
            .find(|(named, _)| *named == name)
            .map(|(_, value)| (*value).to_owned()),
    }
}

/// Looks at `path` in `bucket`, reached as the environment `more` says.
async fn looked(
    bucket: &Bucket,
    path: &str,
    more: &[(&str, &str)],
) -> Result<Objects, crate::objects::Stopped> {
    let said = naming(bucket, more);
    let reached = reach::store(&at(path), &said, Signing::IfAKeyIsSeen)
        .await
        .unwrap();
    let asked = Asked {
        digest: None,
        refused: reached.refused,
    };
    Objects::look(reached.store, &at(path), asked).await
}

/// A store that speaks as S3 does is read as S3 is: listed a page at a
/// time, and each object asked for in parts, on condition that it is still
/// the version that was listed.
#[tokio::test]
async fn a_bucket_that_speaks_as_s3_does_is_a_source() {
    let sample = Sample::new().unwrap();
    let bucket = Bucket::start("box", 2).await;
    let entries = sample.artifact.tree().entries().iter();
    for (entry, bytes) in entries.zip(&sample.files) {
        if entry.is_file() {
            bucket.put(&format!("sample/{}", entry.path), bytes);
        }
    }
    // What is beside the path is not below it.
    bucket.put("sample-of-another-kind", b"no");
    bucket.put("sam", b"no");

    let source = looked(&bucket, "sample", &[]).await.unwrap();
    assert_eq!(check_source(&source, &sample).await, Ok(()));

    let asked = bucket.asked();
    let lists = asked.iter().filter(|a| a.target.contains("list-type=2"));
    assert_eq!(lists.count(), 2, "four keys, two at a time: {asked:#?}");
    let reads: Vec<_> = asked.iter().filter(|a| a.range.is_some()).collect();
    assert!(!reads.is_empty());
    for read in reads {
        assert_eq!(read.if_match.as_deref(), Some("\"v1\""), "{read:?}");
    }
    assert!(asked.iter().all(|a| !a.signed), "no key was given");
}

#[tokio::test]
async fn one_object_in_a_bucket_is_read_in_the_parts_asked_for() {
    let bytes: Vec<u8> = (0..=255).cycle().take(70_000).collect();
    let bucket = Bucket::start("box", 1000).await;
    bucket.put("deep/in/file.bin", &bytes);
    let source = looked(&bucket, "deep/in/file.bin", &[]).await.unwrap();
    let described = source.describe().await.unwrap();
    assert_eq!(described.name, "file.bin");
    assert_eq!(described.known[0].validator, b"\"v1\"");

    assert_eq!(
        source.read(0, 60_000, 10_000).await.unwrap(),
        bytes[60_000..]
    );
    let asked = bucket.asked();
    // It was found by asking what it is, and not by reading it.
    assert_eq!(asked[0].method, "HEAD");
    let last = asked.last().unwrap();
    assert_eq!(last.method, "GET");
    assert_eq!(last.range.as_deref(), Some("bytes=60000-69999"));
    assert_eq!(last.target, "/box/deep/in/file.bin");
}

#[tokio::test]
async fn the_store_itself_refuses_to_send_another_version() {
    let bucket = Bucket::start("box", 1000).await;
    bucket.put("in/file", b"as it was found");
    let source = looked(&bucket, "in", &[]).await.unwrap();
    bucket.put("in/file", b"as it is now!!!");
    assert_eq!(kind(&source.read(1, 0, 15).await), "changed");
    let last = bucket.asked().pop().unwrap();
    assert_eq!(last.if_match.as_deref(), Some("\"v1\""));
}

#[tokio::test]
async fn keys_in_the_environment_sign_every_request() {
    let bucket = Bucket::start("box", 1000).await;
    bucket.put("in/file", b"12345");
    bucket.lock();
    let keys = [
        ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        ),
    ];
    let source = looked(&bucket, "in", &keys).await.unwrap();
    assert_eq!(source.read(1, 0, 5).await.unwrap(), b"12345");
    let asked = bucket.asked();
    assert!(
        asked.len() >= 3 && asked.iter().all(|a| a.signed),
        "{asked:#?}"
    );
}

#[tokio::test]
async fn a_bucket_that_refuses_says_where_keys_are_read_from() {
    let bucket = Bucket::start("box", 1000).await;
    bucket.put("in/file", b"12345");
    bucket.lock();
    let stopped = looked(&bucket, "in", &[]).await.unwrap_err();
    assert!(stopped.refused);
    let Failure::Fatal(said) = stopped.why else {
        panic!("{:?}", stopped.why)
    };
    assert!(
        said.starts_with("s3://box/in cannot be read: the store refuses access. Keys are read from AWS_ACCESS_KEY_ID"),
        "{said}"
    );
}

#[tokio::test]
async fn a_bucket_that_is_not_there_is_said_plainly() {
    let bucket = Bucket::start("box", 1000).await;
    let said = naming(&bucket, &[]);
    let elsewhere = Cloud {
        bucket: "other".into(),
        ..at("in")
    };
    let reached = reach::store(&elsewhere, &said, Signing::IfAKeyIsSeen)
        .await
        .unwrap();
    let looked = Objects::over(reached.store, &elsewhere, Asked::default()).await;
    let Err(Failure::Fatal(said)) = looked else {
        panic!("{looked:?}")
    };
    assert!(
        said.contains("The specified bucket does not exist"),
        "{said}"
    );
}

/// What a store needs to be told and was not is asked for by name, before
/// anything is sent anywhere.
#[tokio::test]
async fn what_the_environment_has_to_say_is_asked_for_by_name() {
    let nothing = |_: &str| None;
    let reach = |scheme: &str| {
        let place = Cloud {
            scheme: scheme.into(),
            bucket: if scheme == "gdrive" { "" } else { "box" }.into(),
            path: "in".into(),
        };
        async move {
            let reached = reach::store(&place, &nothing, Signing::IfAKeyIsSeen).await;
            reached.map(|reached| reached.unsigned)
        }
    };
    // A bucket of Google's is read as anyone reads it until a key is seen.
    assert_eq!(reach("gs").await, Ok(true));
    let Err(Failure::Fatal(azure)) = reach("az").await else {
        panic!("no account is named")
    };
    assert!(azure.contains("AZURE_STORAGE_ACCOUNT"), "{azure}");
    let Err(Failure::Fatal(drive)) = reach("gdrive").await else {
        panic!("no token is given")
    };
    assert!(drive.contains("MUX_GDRIVE_ACCESS_TOKEN"), "{drive}");
}
