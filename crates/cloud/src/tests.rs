//! What a store holds, read as a source: from a store in memory, which
//! holds what it is given and nothing else.

mod bucket;
mod direct;
pub(crate) mod drives;
mod share;
mod webdav;

use crate::reach::{self, Signing};
use crate::{Asked, Objects, Store, Stored};
use bucket::{Bucket, Stumble};
use engine::conformance::{Memory, Sample, check, check_source};
use model::artifact::{EntryKind, FileDigest, Hash, MIN_CHUNK_SIZE, Tree};
use model::filter::Selection;
use model::location::Cloud;
use model::place::{Failure, Foreknown, Said, Source, Verification};
use opendal::{MetadataBuilder, Operator};
use std::sync::Arc;

/// What may be the MD5 of an object is taken from where each store says it,
/// and what cannot be one is not.
#[test]
fn a_store_hints_at_the_md5_of_an_object() {
    let md5 = "900150983cd24fb0d6963f7d28e17f72";
    let hint = |before: &str, tag: &str, md5: Option<&str>| {
        let mut said = MetadataBuilder::file(3);
        said.etag(tag);
        if let Some(md5) = md5 {
            said.content_md5(md5);
        }
        reach::hint(before, &said.build()).map(|digest| digest.to_string())
    };
    let (tag, base64) = (format!("\"{md5}\""), Some("kAFQmDzST7DWlj99KOF/cg=="));
    let expected = Some(format!("md5:{md5}"));
    assert_eq!(hint("s3://box", &tag, None), expected);
    assert_eq!(hint("gs://box", "CPjq", base64), expected);
    // An object that was put together of others has no MD5.
    assert_eq!(hint("gs://box", "CPjq", None), None);
    for before in ["az://box", "webdav://site"] {
        assert_eq!(hint(before, &tag, base64), None, "{before}");
    }
    // An object that was sent in parts, and the tags of other stores.
    for tag in [&format!("\"{md5}-3\""), "\"v1\"", "W/\"abc\""] {
        assert_eq!(hint("s3://box", tag, base64), None, "{tag}");
    }
}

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
        path: path.trim_end_matches('/').into(),
        folder: path.is_empty() || path.ends_with('/'),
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
    Objects::look(reached.operator, &at(path), asked).await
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

/// The tag of an object, which may be its MD5, is what the store says of
/// the bytes, wherever it is asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_says_what_may_be_the_md5_of_its_objects() {
    let bucket = Bucket::start("box", 1000).await;
    bucket.put("in/tagged", b"before");
    bucket.tag_with(|bytes| format!("{:032x}", bytes.len()));
    bucket.put("in/hinted", b"abc");
    let hint: FileDigest = format!("md5:{:032x}", 3).parse().unwrap();
    // One was sent in a part of the usual size, and nobody sends four bytes
    // in two.
    bucket.tag_with(|bytes| format!("{:032x}-{}", 0, bytes.len() - 2));
    bucket.put("in/part", b"abc");
    bucket.put("in/parts", b"abcd");
    let of_a_part = FileDigest::Md5OfParts {
        part: 8 << 20,
        md5: [0; 16],
    };

    let source = looked(&bucket, "in", &[]).await.unwrap();
    let known = source.describe().await.unwrap().known;
    let said: Vec<Said> = known.iter().map(Foreknown::said).collect();
    let (hint, of_a_part) = (Said::Hint(hint), Said::Hint(of_a_part));
    // The folder, `hinted`, `part`, `parts` and `tagged`.
    let nothing = Said::Nothing;
    assert_eq!(said, [nothing, hint, of_a_part, nothing, nothing]);

    let (place, naming) = (at("in"), naming(&bucket, &[]));
    let store = reach::store(&place, &naming, Signing::IfAKeyIsSeen).await;
    let listed = store.unwrap().inventory("in", "in").await.unwrap();
    assert_eq!(listed.said("hinted"), hint);
    assert_eq!(listed.said("part"), of_a_part);
    assert_eq!(listed.said("tagged"), Said::Nothing);
    assert_eq!(listed.said("none"), Said::Nothing);
    listed.remove("hinted", false, false).await.unwrap();
    assert_eq!(bucket.keys(), ["in/part", "in/parts", "in/tagged"]);
}

/// The first thing below a path makes a folder of it, so nothing after that
/// is listed, however much the folder holds.
#[tokio::test]
async fn a_folder_in_a_bucket_is_known_by_one_request() {
    let bucket = Bucket::start("box", 2).await;
    for number in 0..9 {
        bucket.put(&format!("in/{number}"), b"abc");
    }
    let (place, naming) = (at("in"), naming(&bucket, &[]));
    let store = reach::store(&place, &naming, Signing::IfAKeyIsSeen).await;
    let store = store.unwrap();
    for (path, folder) in [("in", true), ("in/3", false), ("none", false)] {
        let before = bucket.asked().len();
        assert_eq!(store.is_folder(path).await, Ok(folder), "{path}");
        assert_eq!(bucket.asked().len() - before, 1, "{path}");
    }
}

/// A folder of a bucket is only part of the names of what is in it, or an
/// object of its own whose name ends in a slash. Either is listed once.
#[tokio::test]
async fn a_bucket_is_asked_only_for_what_does_not_lie_too_deep() {
    let bucket = Bucket::start("box", 2).await;
    for key in [
        "in/top",
        "in/a/one",
        "in/a/b/two",
        "in/a/b/c/three",
        "in/d/",
        "in/e//odd",
        "in/e/even",
    ] {
        bucket.put(key, b"x");
    }
    for n in 0..100 {
        bucket.put(&format!("in/a/b/c/{n}"), b"x");
        bucket.put(&format!("in/many/{n}"), b"x");
    }
    let naming = naming(&bucket, &[]);
    let reached = reach::store(&at("in"), &naming, Signing::IfAKeyIsSeen).await;
    let store = reached.unwrap().operator;
    let look = async |depth| {
        let mut selection = Selection {
            depth,
            ..Selection::default()
        };
        let before = bucket.asked().len();
        let place = Cloud {
            folder: true,
            ..at("in")
        };
        let looked =
            Objects::look_filtered(store.clone(), &place, Asked::default(), &mut selection).await;
        (paths(&looked.unwrap()).await, bucket.asked().len() - before)
    };
    let (all, _) = look(None).await;
    for depth in 0..6 {
        let is_shown = |path: &&String| {
            path.as_str() == "/" || path.trim_end_matches('/').split('/').count() <= depth
        };
        let expected: Vec<_> = all.iter().filter(is_shown).cloned().collect();
        let (mut listed, asked) = look(Some(depth)).await;
        listed.retain(|path| is_shown(&path));
        assert_eq!(listed, expected, "{depth} deep");
        if depth == 1 {
            // Five names, two to an answer.
            assert_eq!(asked, 3);
        }
    }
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
    let looked = Objects::over(reached.operator, &elsewhere, Asked::default()).await;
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
            folder: false,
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

/// A store in memory for each name it is asked for, the same one each time,
/// and a folder of this machine for what is on its way there.
struct Stores {
    tmp: tempfile::TempDir,
    by_name: std::sync::Mutex<std::collections::HashMap<String, Operator>>,
}

impl Stores {
    fn new() -> Self {
        Self {
            tmp: tempfile::tempdir().unwrap(),
            by_name: std::sync::Mutex::default(),
        }
    }

    fn store(&self, name: &str) -> Operator {
        let mut by_name = self.by_name.lock().unwrap();
        by_name.entry(name.to_owned()).or_insert_with(empty).clone()
    }

    /// The place for `tree` in the folder `in` of the store called `name`.
    fn place(&self, tree: &Arc<Tree>, name: &str) -> Arc<Stored> {
        let store = Store::over(self.store(name), &at(""));
        let staging = self.tmp.path().join(name);
        Arc::new(Stored::inside(&store, tree.clone(), "in", &staging))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_is_a_place_to_write_to() {
    let stores = Stores::new();
    let checked = check(|tree: &Arc<Tree>, name: &str| stores.place(tree, name)).await;
    assert_eq!(checked, Ok(()));
}

/// Copies what `source` holds into the folder `out` of `bucket`, by way of
/// a folder of this machine in `tmp`.
async fn copy_into(
    source: Arc<dyn Source>,
    bucket: &Bucket,
    tmp: &std::path::Path,
) -> Result<engine::Copied, engine::Error> {
    let said = naming(bucket, &[]);
    let reached = reach::store(&at(""), &said, Signing::IfAKeyIsSeen).await;
    let (store, staging) = (reached.unwrap(), tmp.join("staging"));
    engine::copy(
        vec![source],
        None,
        MIN_CHUNK_SIZE,
        |tree: &Arc<Tree>| Arc::new(Stored::inside(&store, tree.clone(), "out", &staging)),
        engine::Options::default(),
        Arc::new(|_| {}),
    )
    .await
}

/// A tree is sent to a store that speaks as S3 does: each file under the
/// key its path makes, whole, and a file with no bytes as an object with
/// none. Nothing is left on this machine when it is done.
#[tokio::test(flavor = "multi_thread")]
async fn a_tree_is_sent_to_a_bucket() {
    let sample = Sample::new().unwrap();
    let held = Memory::holding(sample.artifact.tree().clone(), &sample.files).unwrap();
    let (bucket, tmp) = (
        Bucket::start("box", 1000).await,
        tempfile::tempdir().unwrap(),
    );
    let copied = copy_into(Arc::new(held), &bucket, tmp.path())
        .await
        .unwrap();
    assert_eq!(copied.fetched, copied.tree.total_size());

    let keys = ["a.bin", "empty", "sub/b.bin", "sub/c"].map(|path| format!("out/sample/{path}"));
    assert_eq!(bucket.keys(), keys);
    let entries = sample.artifact.tree().entries().iter();
    for (entry, bytes) in entries.zip(&sample.files).filter(|(e, _)| e.is_file()) {
        let key = format!("out/sample/{}", entry.path);
        assert_eq!(bucket.object(&key).as_ref(), Some(bytes), "{key}");
    }
    assert!(!tmp.path().join("staging").exists());
    // The sample records no time for a file, so none was sent with one.
    assert_eq!(bucket.kept("out/sample/a.bin"), None);
}

/// A file larger than one part goes in parts, each as large as a store
/// asks but the last, and is one object when the last has come.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_is_sent_in_parts() {
    let size = 20 * 1024 * 1024 + 7;
    let sample = Sample::of(&[("", Some(size))]).unwrap();
    let held = Memory::holding(sample.artifact.tree().clone(), &sample.files).unwrap();
    let (bucket, tmp) = (
        Bucket::start("box", 1000).await,
        tempfile::tempdir().unwrap(),
    );
    copy_into(Arc::new(held), &bucket, tmp.path())
        .await
        .unwrap();

    assert_eq!(bucket.object("out/sample").as_ref(), Some(&sample.files[0]));
    let asked = bucket.asked();
    let parts: Vec<usize> = asked
        .iter()
        .filter(|asked| asked.target.contains("partNumber="))
        .map(|asked| asked.sent)
        .collect();
    let mut sizes = parts.clone();
    sizes.sort_unstable();
    assert_eq!(
        sizes,
        [4 * 1024 * 1024 + 7, 8 * 1024 * 1024, 8 * 1024 * 1024]
    );
    assert!(asked.iter().any(|asked| asked.target.ends_with("?uploads")));
}

/// A file is sent with the time it was last changed, and one that is there
/// with its size and that time is not sent again, nor read.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_in_the_bucket_with_its_time_is_not_sent_again() {
    let (bucket, tmp) = (
        Bucket::start("box", 1000).await,
        tempfile::tempdir().unwrap(),
    );
    bucket.put("in/a", b"one");
    bucket.put("in/sub/b", b"another");
    let source = || async { Arc::new(looked(&bucket, "in", &[]).await.unwrap()) };

    let first = copy_into(source().await, &bucket, tmp.path())
        .await
        .unwrap();
    assert_eq!(first.fetched, 10);
    assert_eq!(bucket.object("out/in/sub/b").unwrap(), b"another");
    // The time of the listing, to the thousandth of a second it gives.
    let kept = bucket.kept("out/in/a").unwrap();
    assert_eq!(kept, "1794909600.000000000");

    let reads = |bucket: &Bucket| {
        let asked = bucket.asked();
        asked.iter().filter(|asked| asked.range.is_some()).count()
    };
    let (read_before, asked_before) = (reads(&bucket), bucket.asked().len());
    let again = copy_into(source().await, &bucket, tmp.path())
        .await
        .unwrap();
    assert_eq!((again.fetched, again.verification), (0, None));
    assert_eq!(reads(&bucket), read_before);
    let since = &bucket.asked()[asked_before..];
    assert!(since.iter().all(|asked| asked.sent == 0), "{since:#?}");

    // One that has changed since is sent, and the other is not.
    bucket.put("in/a", b"one, changed");
    copy_into(source().await, &bucket, tmp.path())
        .await
        .unwrap();
    assert_eq!(bucket.object("out/in/a").unwrap(), b"one, changed");
    let since = &bucket.asked()[asked_before..];
    let sent: Vec<&str> = since
        .iter()
        .filter(|asked| asked.sent > 0)
        .map(|asked| asked.target.as_str())
        .collect();
    assert_eq!(sent, ["/box/out/in/a"]);
}

/// A request that a store did not take, or did not answer, is made again.
/// Here each goes wrong the first time.
#[tokio::test(flavor = "multi_thread")]
async fn what_goes_wrong_once_in_a_store_is_done_again() {
    let size = 9 * 1024 * 1024;
    let sample = Sample::of(&[("", None), ("large", Some(size)), ("small", Some(9))]).unwrap();
    for how in [
        Stumble::Status(429),
        Stumble::Status(500),
        Stumble::Status(503),
        Stumble::HangUp,
        Stumble::HalfAnswer,
    ] {
        let held = Memory::holding(sample.artifact.tree().clone(), &sample.files).unwrap();
        let (bucket, tmp) = (Bucket::start("box", 2).await, tempfile::tempdir().unwrap());
        let (place, naming) = (at("out"), naming(&bucket, &[]));
        let store = reach::store(&place, &naming, Signing::IfAKeyIsSeen).await;
        let store = store.unwrap();
        // It has answered once, so it is there.
        assert_eq!(store.is_folder("out").await, Ok(false));

        bucket.stumble(Some(how));
        let copied = copy_into(Arc::new(held), &bucket, tmp.path()).await;
        assert!(copied.is_ok(), "{how:?}: {:?}", copied.err());
        assert_eq!(bucket.keys(), ["out/sample/large", "out/sample/small"]);
        let sent = bucket.object("out/sample/large");
        assert_eq!(sent.as_ref(), Some(&sample.files[1]), "{how:?}");
        direct::stumbles(&sample, how).await;

        bucket.stumble(Some(how));
        assert_eq!(store.is_folder("out/sample").await, Ok(true), "{how:?}");
        let moved = store.move_path("out/sample", "in", false).await;
        assert_eq!(moved.map(|moved| moved.len()), Ok(2), "{how:?}");
        assert_eq!(bucket.keys(), ["in/large", "in/small"], "{how:?}");
        assert_eq!(kind(&store.rmdir("in").await), "fatal", "{how:?}");
    }
}

/// A store that is reached and takes nothing ends the copy as one to run
/// again, with nothing of the file to be seen there. Run again when the
/// store takes what it is sent, the copy puts the file there whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_cannot_be_sent_is_not_in_the_bucket_until_it_can() {
    let sample = Sample::of(&[("", Some(MIN_CHUNK_SIZE as usize + 9))]).unwrap();
    let held = || {
        let tree = sample.artifact.tree().clone();
        Arc::new(Memory::holding(tree, &sample.files).unwrap())
    };
    let (bucket, tmp) = (
        Bucket::start("box", 1000).await,
        tempfile::tempdir().unwrap(),
    );
    bucket.refuse(Some(503));
    let cut_off = copy_into(held(), &bucket, tmp.path()).await;
    let Err(engine::Error::Place(why)) = cut_off else {
        panic!("a copy to a store that takes nothing went through")
    };
    assert_eq!(kind::<()>(&Err(why)), "unreachable");
    assert_eq!(bucket.object("out/sample"), None);

    bucket.refuse(None);
    copy_into(held(), &bucket, tmp.path()).await.unwrap();
    assert_eq!(bucket.object("out/sample").as_ref(), Some(&sample.files[0]));
    assert!(!tmp.path().join("staging").exists());
}
