//! Files that are sent to a bucket as they arrive.

use super::bucket::{Bucket, Stumble};
use super::{at, kind, looked, naming};
use crate::reach::{self, Signing};
use crate::{Objects, Stored};
use engine::conformance::{Memory, Sample};
use engine::{Copied, Error};
use model::artifact::{DigestKind, FileDigest, Tree};
use model::place::{Description, Event, Failure, Pending, Reader, Sink, Source, Verification};
use std::path::PathBuf;
use std::sync::Arc;

const MIB: usize = 1024 * 1024;
const CHUNK: u32 = 1024 * 1024;

/// Two buckets to copy between, and a folder of this machine that nothing
/// is to be left in.
struct Between {
    from: Bucket,
    to: Bucket,
    tmp: tempfile::TempDir,
}

fn md5(bytes: &[u8]) -> String {
    let mut hasher = engine::digest::Hasher::new(DigestKind::Md5);
    hasher.update(bytes);
    model::hex::encode(hasher.finish().bytes())
}

/// Bytes that differ from one place to the next.
fn some(size: usize, seed: u8) -> Vec<u8> {
    let bytes = (0_u32..).map(|n| (n.wrapping_mul(2_654_435_761) >> 24) as u8 ^ seed);
    bytes.take(size).collect()
}

impl Between {
    async fn new() -> Self {
        let to = Bucket::start("box", 1000).await;
        to.tag_with(md5);
        Self {
            from: Bucket::start("box", 1000).await,
            to,
            tmp: tempfile::tempdir().unwrap(),
        }
    }

    fn staging(&self) -> PathBuf {
        self.tmp.path().join("staging/a-place")
    }

    /// What is in the folder for what is on its way.
    fn left(&self) -> Vec<String> {
        let Ok(found) = std::fs::read_dir(self.tmp.path().join("staging")) else {
            return Vec::new();
        };
        let names = found.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        names.collect()
    }

    async fn source(&self) -> Objects {
        looked(&self.from, "in", &[]).await.unwrap()
    }

    /// The place for `tree` in the folder `out` of the one bucket.
    async fn place(&self, tree: &Arc<Tree>) -> Stored {
        let said = naming(&self.to, &[]);
        let store = reach::store(&at(""), &said, Signing::IfAKeyIsSeen).await;
        Stored::inside(&store.unwrap(), tree.clone(), "out", &self.staging()).directly()
    }

    async fn copy_of(&self, source: Arc<dyn Source>) -> Result<Copied, Error> {
        let said = naming(&self.to, &[]);
        let store = reach::store(&at(""), &said, Signing::IfAKeyIsSeen).await;
        let (store, staging) = (store.unwrap(), self.staging());
        let within = staging.clone();
        engine::copy(
            vec![source],
            None,
            CHUNK,
            |tree: &Arc<Tree>| {
                Arc::new(Stored::inside(&store, tree.clone(), "out", &staging).directly())
            },
            engine::Options::default(),
            // No file is made whole here while the copy goes on.
            Arc::new(move |event| {
                if matches!(event, Event::Stored { .. }) {
                    assert!(!within.exists());
                }
            }),
        )
        .await
    }

    async fn copy(&self) -> Result<Copied, Error> {
        self.copy_of(Arc::new(self.source().await)).await
    }

    /// Copies until the bucket has taken `most` parts and takes no more.
    /// Gives why that ended, once nothing works on it any more.
    async fn cut_off(&self, most: usize) -> Failure {
        self.to.take_parts(most);
        let why = why(self.copy().await);
        self.to.take_all();
        let left = self.left();
        assert_eq!(left.len(), 1);
        let record = std::fs::File::open(self.record()).unwrap();
        while record.try_lock().is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        why
    }

    /// The record of what was sent of a file.
    fn record(&self) -> PathBuf {
        self.tmp.path().join("staging").join(&self.left()[0])
    }

    /// How many parts were sent since the first `before` requests.
    fn parts_since(&self, before: usize) -> usize {
        let asked = &self.to.asked()[before..];
        asked
            .iter()
            .filter(|asked| asked.target.contains("partNumber="))
            .count()
    }
}

fn why(copied: Result<Copied, Error>) -> Failure {
    match copied {
        Err(Error::Place(why)) => why,
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_to_a_bucket_without_being_made_whole_here() {
    let between = Between::new().await;
    let files = [
        ("empty", 0, 1),
        ("large", 20 * MIB + 7, 2),
        ("parts", 16 * MIB, 3),
        ("small", 9, 4),
        ("some", 3 * MIB + 1, 5),
    ];
    for (name, size, seed) in files {
        between.from.put(&format!("in/{name}"), &some(size, seed));
    }
    let copied = between.copy().await.unwrap();
    assert_eq!(copied.fetched, 39 * MIB as u64 + 17);
    for (name, size, seed) in files {
        let sent = between.to.object(&format!("out/in/{name}")).unwrap();
        assert!(sent == some(size, seed), "{name}");
        let kept = between.to.kept(&format!("out/in/{name}"));
        assert_eq!(kept.as_deref(), Some("1794909600.000000000"), "{name}");
    }
    let mut sizes: Vec<usize> = between
        .to
        .asked()
        .iter()
        .filter(|asked| asked.target.contains("partNumber="))
        .map(|asked| asked.sent)
        .collect();
    sizes.sort_unstable();
    let whole = 8 * MIB;
    assert_eq!(sizes, [4 * MIB + 7, whole, whole, whole, whole]);
    assert_eq!(between.to.arriving().len(), 0);
    assert_eq!(between.left(), [""; 0]);
}

/// What the store was sent before a copy was cut off is not sent again, nor
/// fetched.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_that_was_cut_off_sends_the_parts_that_are_missing() {
    let between = Between::new().await;
    let bytes = some(60 * MIB + 5, 1);
    between.from.put("in/large", &bytes);
    // Cut off after some of the parts, and before the store was to put
    // them together.
    for taken in [3, 8] {
        let why = between.cut_off(taken).await;
        assert_eq!(kind::<()>(&Err(why)), "fatal");
        assert_eq!(between.to.object("out/in/large"), None);
        let record = std::fs::read_to_string(between.record()).unwrap();
        let there = record.matches("{\"part\"").count();
        assert_eq!(there, taken);

        let before = between.to.asked().len();
        let copied = between.copy().await.unwrap();
        assert_eq!(between.parts_since(before), 8 - there);
        assert!(copied.fetched <= (8 - there as u64) * 8 * MIB as u64);
        assert!(between.to.object("out/in/large").unwrap() == bytes);
        assert_eq!(between.to.arriving().len(), 0);
        assert_eq!(between.left(), [""; 0]);
        between.to.remove("out/in/large");
    }
}

/// Parts of another version of a file, those a store has thrown away, and
/// those it was sent with something else in mind are not carried on with.
#[tokio::test(flavor = "multi_thread")]
async fn only_parts_of_the_same_file_that_are_still_there_are_carried_on_with() {
    let between = Between::new().await;
    let sent_whole = async |bytes: &[u8]| {
        let before = between.to.asked().len();
        between.copy().await.unwrap();
        assert_eq!(between.parts_since(before), 3);
        assert!(between.to.object("out/in/large").unwrap() == bytes);
        // Nothing of what was begun before is left there to be paid for.
        assert_eq!(between.to.arriving().len(), 0);
        assert_eq!(between.left(), [""; 0]);
        between.to.remove("out/in/large");
    };
    let (first, second) = (some(17 * MIB, 1), some(17 * MIB, 2));
    between.from.put("in/large", &first);
    between.cut_off(1).await;
    between.from.put("in/large", &second);
    sent_whole(&second).await;

    between.from.put("in/large", &first);
    between.cut_off(1).await;
    between.to.forget_parts();
    sent_whole(&first).await;

    // The record was damaged where the parts are.
    between.from.put("in/large", &second);
    between.cut_off(1).await;
    let record = between.record();
    let text = std::fs::read_to_string(&record).unwrap();
    let id = text
        .lines()
        .position(|line| line.contains("upload"))
        .unwrap();
    let kept: Vec<&str> = text.lines().take(id + 1).collect();
    std::fs::write(&record, kept.join("\n") + "\n{\"part\":[").unwrap();
    sent_whole(&second).await;
}

/// A part that is there under another tag than the one that was written
/// down is found out by the store, and the next copy starts over.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_that_is_not_the_one_that_was_sent_is_sent_again() {
    let between = Between::new().await;
    let bytes = some(17 * MIB, 1);
    between.from.put("in/large", &bytes);
    between.cut_off(3).await;
    let record = between.record();
    let text = std::fs::read_to_string(&record).unwrap();
    let tag = md5(&bytes[..8 * MIB]);
    assert!(text.contains(&tag));
    std::fs::write(&record, text.replace(&tag, &md5(b"other"))).unwrap();

    let why = why(between.copy().await);
    let Failure::Unreachable(said) = why else {
        panic!("{why:?}")
    };
    assert!(said.ends_with("Run the command again."), "{said}");
    assert!(between.to.object("out/in/large").is_none());
    assert_eq!((between.to.arriving().len(), between.left().len()), (0, 0));
    between.copy().await.unwrap();
    assert!(between.to.object("out/in/large").unwrap() == bytes);
}

/// What is in the bucket already is left alone, and what an earlier copy
/// left half sent is thrown away.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_got_there_another_way_needs_no_parts() {
    let between = Between::new().await;
    between.from.put("in/large", &some(17 * MIB, 1));
    between.cut_off(1).await;
    let record = between.record();
    let aside = between.tmp.path().join("aside");
    std::fs::rename(&record, &aside).unwrap();
    between.copy().await.unwrap();
    assert_eq!(between.to.arriving().len(), 1);

    std::fs::rename(&aside, &record).unwrap();
    let before = between.to.asked().len();
    assert_eq!(between.copy().await.unwrap().fetched, 0);
    assert_eq!(between.parts_since(before), 0);
    assert_eq!((between.to.arriving().len(), between.left().len()), (0, 0));
}

/// Two copies of one file to one place at a time would each undo what the
/// other wrote down.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_sent_by_one_copy_at_a_time() {
    let between = Between::new().await;
    between.from.put("in/large", &some(17 * MIB, 1));
    let source = between.source().await;
    let described = source.describe().await.unwrap();
    let tree = Arc::new(Tree::new("in", CHUNK, described.entries).unwrap());
    let first = between.place(&tree).await;
    first.note(1, 0, b"noted").unwrap();
    let why = why(between.copy().await).to_string();
    assert!(why.starts_with("Another mux is sending this file"), "{why}");
    drop(first);
    between.copy().await.unwrap();
}

/// A source that gives the digest of its one file beforehand.
#[derive(Debug)]
struct Vouched(Memory, FileDigest);

impl Source for Vouched {
    fn capabilities(&self) -> model::place::Capabilities {
        Source::capabilities(&self.0)
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(async move {
            let mut described = self.0.describe().await?;
            for known in &mut described.known {
                known.digest = Some(self.1);
            }
            Ok(described)
        })
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        self.0.open(file, offset, len)
    }
}

/// A file whose digest was given is in the bucket only if it has it: also
/// one that is too large to be held until it was checked.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_to_have_a_digest_is_checked_before_it_is_there() {
    for size in [3 * MIB + 1, 9 * MIB] {
        let sample = Sample::of(&[("", Some(size))]).unwrap();
        for right in [true, false] {
            let between = Between::new().await;
            let held = Memory::holding(sample.artifact.tree().clone(), &sample.files).unwrap();
            let digest = md5(if right { &sample.files[0] } else { b"other" });
            let digest = format!("md5:{digest}").parse().unwrap();
            let said = naming(&between.to, &[]);
            let store = reach::store(&at(""), &said, Signing::IfAKeyIsSeen).await;
            let (store, staging) = (store.unwrap(), between.staging());
            let copied = engine::copy(
                vec![Arc::new(Vouched(held, digest))],
                None,
                CHUNK,
                |tree: &Arc<Tree>| {
                    Arc::new(Stored::inside(&store, tree.clone(), "out", &staging).directly())
                },
                engine::Options::default(),
                Arc::new(|_| {}),
            )
            .await;
            let there = between.to.object("out/sample");
            if right {
                let checked = copied.unwrap().verification;
                assert_eq!(checked, Some(Verification::Verified));
                assert!(there.is_some_and(|there| there == sample.files[0]));
            } else {
                assert_eq!(kind::<()>(&Err(why(copied))), "corrupt");
                assert_eq!(there, None);
            }
        }
    }
}

/// A source that changes while it is read is not carried on with, and what
/// was sent of it is thrown away in the store too.
#[tokio::test(flavor = "multi_thread")]
async fn parts_of_a_file_that_changed_meanwhile_are_thrown_away() {
    let between = Between::new().await;
    between.from.put("in/large", &some(17 * MIB, 1));
    let source = between.source().await;
    // Of the first version, one part is there. The second is met with when
    // the rest is asked for.
    between.cut_off(1).await;
    between.from.put("in/large", &some(17 * MIB, 2));
    let copied = between.copy_of(Arc::new(source)).await;
    assert!(matches!(copied, Err(Error::Changed(_))), "{copied:?}");
    assert_eq!((between.to.arriving().len(), between.left().len()), (0, 0));
    assert!(between.to.object("out/in/large").is_none());
}

/// A store that refuses says so, and what to do, as it does of a file that
/// is sent whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_refuses_parts_ends_the_copy() {
    let between = Between::new().await;
    between.from.put("in/large", &some(17 * MIB, 1));
    between.to.refuse(Some(403));
    let Failure::Fatal(said) = why(between.copy().await) else {
        panic!("it was refused")
    };
    let expected = "s3://box/out/in/large cannot be written: the store refuses access. Keys are";
    assert!(said.starts_with(expected), "{said}");
}

/// Keys sign what is sent in parts too, and Google's stores are told the
/// time of a file under the name they have for it.
#[tokio::test(flavor = "multi_thread")]
async fn parts_are_signed_and_the_time_is_kept() {
    let between = Between::new().await;
    between.from.put("in/large", &some(9 * MIB, 1));
    between.to.lock();
    let keys = [
        ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        ),
        ("AWS_SESSION_TOKEN", "a token"),
    ];
    let said = naming(&between.to, &keys);
    let store = reach::store(&at(""), &said, Signing::IfAKeyIsSeen).await;
    let store = store.unwrap();
    engine::copy(
        vec![Arc::new(between.source().await)],
        None,
        CHUNK,
        |tree: &Arc<Tree>| {
            let place = Stored::inside(&store, tree.clone(), "out", &between.staging());
            Arc::new(place.directly())
        },
        engine::Options::default(),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    assert!(between.to.asked().iter().all(|asked| asked.signed));
    let kept = between.to.kept("out/in/large");
    assert_eq!(kept.as_deref(), Some("1794909600.000000000"));
}

/// Every request goes wrong the first time it is made. See
/// [`super::what_goes_wrong_once_in_a_store_is_done_again`].
pub(super) async fn stumbles(sample: &Sample, how: Stumble) {
    let between = Between::new().await;
    let held = Memory::holding(sample.artifact.tree().clone(), &sample.files).unwrap();
    let store = reach::store(&at(""), &naming(&between.to, &[]), Signing::IfAKeyIsSeen).await;
    assert_eq!(store.unwrap().is_folder("out").await, Ok(false));
    between.to.stumble(Some(how));
    let copied = between.copy_of(Arc::new(held)).await;
    assert!(copied.is_ok(), "{how:?}: {:?}", copied.err());
    let sent = between.to.object("out/sample/large");
    assert_eq!(sent.as_ref(), Some(&sample.files[1]), "{how:?}");
    assert_eq!(between.left(), [""; 0]);
}

/// One file, in chunks of 1 MiB.
fn one(size: usize) -> (Arc<Tree>, Vec<u8>) {
    let mut sample = Sample::with_chunks(&[("", Some(size))], CHUNK).unwrap();
    (sample.artifact.tree().clone(), sample.files.remove(0))
}

/// The first bytes of a part are on their way before the last are here. If
/// the rest does not come for a while the store is not left waiting: the
/// part is sent again when it is whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_is_on_its_way_before_it_is_whole() {
    for (pause, requests) in [(0, 2), (900, 3)] {
        let between = Between::new().await;
        let (tree, bytes) = one(16 * MIB);
        let place = between.place(&tree).await;
        let to = Arc::new(between.to);
        let bucket = Arc::clone(&to);
        let sent = tokio::task::spawn_blocking(move || {
            let write = |chunk: usize| {
                let at = chunk * MIB;
                place.write(0, at as u64, &bytes[at..at + MIB]).unwrap();
            };
            place.begin(&|_| None, &|_| {}).unwrap();
            // The first is enough, on a machine that is not busy.
            let mut next = 0;
            while bucket.parts_begun() == 0 {
                assert!(next < 7, "no part was sent before it was whole");
                write(next);
                next += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            std::thread::sleep(std::time::Duration::from_millis(pause));
            (next..16).for_each(write);
            place.commit(0).map(|_| bytes)
        });
        let bytes = sent.await.unwrap().unwrap();
        assert!(to.object("out/sample").unwrap() == bytes);
        assert_eq!(to.parts_begun(), requests);
    }
}

/// A source that answers only once this many are asking.
#[derive(Debug)]
struct Crowd(Memory, tokio::sync::Barrier);

impl Source for Crowd {
    fn capabilities(&self) -> model::place::Capabilities {
        Source::capabilities(&self.0)
    }

    fn describe(&self) -> Pending<'_, Description> {
        self.0.describe()
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        Box::pin(async move {
            self.1.wait().await;
            self.0.open(file, offset, len).await
        })
    }
}

/// Of small files, more are on their way at a time than there are requests
/// for a large one. Whoever copies does not have to say so.
#[tokio::test(flavor = "multi_thread")]
async fn many_small_files_are_sent_at_a_time() {
    let between = Between::new().await;
    let names: Vec<String> = (0..60).map(|name| format!("file{name:02}")).collect();
    let files = names.iter().map(|name| (name.as_str(), Some(100)));
    let files: Vec<_> = std::iter::once(("", None)).chain(files).collect();
    let sample = Sample::of(&files).unwrap();
    let held = Memory::holding(sample.artifact.tree().clone(), &sample.files).unwrap();
    let crowd = Crowd(held, tokio::sync::Barrier::new(30));
    let copied = between.copy_of(Arc::new(crowd));
    let copied = tokio::time::timeout(std::time::Duration::from_secs(20), copied).await;
    copied.expect("fewer than 30 were asked for").unwrap();
    assert_eq!(between.to.keys().len(), 60);
}

/// Chunks that do not fit in memory are sent all the same.
#[tokio::test(flavor = "multi_thread")]
async fn chunks_that_do_not_fit_in_memory_are_sent_too() {
    let between = Between::new().await;
    let (tree, bytes) = one(24 * MIB);
    let place = between.place(&tree).await.with_room_for(5 * MIB as u64);
    let sent = tokio::task::spawn_blocking(move || {
        place.begin(&|_| None, &|_| {}).unwrap();
        // The first chunk of every part, then the second of every one.
        for chunk in (0..8).flat_map(|nth| [nth, nth + 8, nth + 16]) {
            let at = chunk * MIB;
            place.write(0, at as u64, &bytes[at..at + MIB]).unwrap();
        }
        place.commit(0).map(|_| bytes)
    });
    let bytes = sent.await.unwrap().unwrap();
    assert!(between.to.object("out/sample").unwrap() == bytes);
}
