//! What every drive with folders of its own has to do, held against each of
//! them. A drive is a tree in memory here, and the service that speaks for
//! it is written out by hand in the tests of that drive.

use super::bucket::{decoded, read_head};
use super::{Asked, Hash, Objects, Sample, Store, Stored, Tree, check, check_source, kind, paths};
use crate::native::Native;
use engine::conformance::Memory;
use model::artifact::{MIN_CHUNK_SIZE, Timestamp};
use model::filter::{Action, Rules, Selection};
use model::location::Cloud;
use model::place::{Failure, Room, Sink, Source, Verification};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The time of what was not sent with one.
pub(crate) const THEN: &str = "2026-11-17T10:00:00Z";

/// A file, or a folder if it has no bytes.
#[derive(Clone)]
pub(crate) struct Node {
    pub(crate) path: String,
    pub(crate) id: String,
    pub(crate) bytes: Option<Vec<u8>>,
    pub(crate) modified: String,
    pub(crate) version: u64,
}

impl Node {
    pub(crate) fn name(&self) -> &str {
        crate::native::split(&self.path).1
    }
}

/// A file that arrives in parts.
pub(crate) struct Arriving {
    pub(crate) bytes: Vec<u8>,
    /// Where it goes and how, as the service was told.
    pub(crate) said: serde_json::Value,
}

/// What a drive holds. Two names that differ in the size of their letters
/// are one name, as both of these services have it.
#[derive(Default)]
pub(crate) struct World {
    nodes: BTreeMap<String, Node>,
    count: u64,
    /// The bytes of every version there ever was.
    pub(crate) versions: HashMap<u64, Vec<u8>>,
    pub(crate) arriving: HashMap<String, Arriving>,
    /// Each request, by its method and what it was for.
    pub(crate) asked: Vec<String>,
    /// How many more parts of files are taken before the drive is gone.
    pub(crate) parts: Option<usize>,
    /// Whether the digest that is said of a file is wrong.
    pub(crate) lies: bool,
    /// How many requests are answered with a wish to be left alone.
    pub(crate) busy: usize,
    /// How much room there is and how much of it is used, as the service
    /// says it.
    pub(crate) quota: serde_json::Value,
    /// When the link to each thing that has one ends, by the id of it.
    pub(crate) links: BTreeMap<String, Option<String>>,
    /// Whether no link ends, whatever is asked for.
    pub(crate) endless: bool,
}

impl World {
    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    pub(crate) fn find(&self, path: &str) -> Option<&Node> {
        self.nodes.get(&path.to_lowercase())
    }

    pub(crate) fn of_id(&self, id: &str) -> Option<&Node> {
        self.nodes.values().find(|node| node.id == id)
    }

    /// Puts a file or a folder, and the folders it is in.
    pub(crate) fn put(&mut self, path: &str, bytes: Option<&[u8]>, modified: &str) -> Node {
        let dir = crate::native::split(path).0;
        if self.find(dir).is_none() {
            self.put(dir, None, THEN);
        }
        let old = self
            .find(path)
            .map(|old| (old.id.clone(), old.path.clone()));
        let version = self.next();
        let (id, path) = old.unwrap_or_else(|| (format!("i{version}"), path.to_owned()));
        if let Some(bytes) = bytes {
            self.versions.insert(version, bytes.to_vec());
        }
        let node = Node {
            path: path.clone(),
            id,
            bytes: bytes.map(<[u8]>::to_vec),
            modified: modified.to_owned(),
            version,
        };
        self.nodes.insert(path.to_lowercase(), node.clone());
        node
    }

    pub(crate) fn inside(&self, path: &str) -> Vec<Node> {
        let dir = path.to_lowercase();
        let of = |key: &str| !key.is_empty() && crate::native::split(key).0 == dir;
        let inside = self.nodes.iter().filter(|(key, _)| of(key));
        inside.map(|(_, node)| node.clone()).collect()
    }

    /// Takes away what is at `path` and below it.
    pub(crate) fn take(&mut self, path: &str) -> Vec<Node> {
        let (path, below) = (path.to_lowercase(), format!("{}/", path.to_lowercase()));
        let gone = |key: &str| key == path || key.starts_with(&below);
        let keys: Vec<String> = self.nodes.keys().filter(|key| gone(key)).cloned().collect();
        keys.iter()
            .filter_map(|key| self.nodes.remove(key))
            .collect()
    }

    /// Moves what is at `from` and below it, with the ids it has.
    pub(crate) fn rename(&mut self, from: &str, to: &str) {
        for mut node in self.take(from) {
            node.path = format!("{to}{}", &node.path[from.len()..]);
            node.version = self.next();
            if let Some(bytes) = &node.bytes {
                self.versions.insert(node.version, bytes.clone());
            }
            self.nodes.insert(node.path.to_lowercase(), node);
        }
    }

    pub(crate) fn set_time(&mut self, path: &str, modified: &str) {
        if let Some(node) = self.nodes.get_mut(&path.to_lowercase()) {
            modified.clone_into(&mut node.modified);
        }
    }

    /// Whether another part of a file is taken.
    pub(crate) fn takes_a_part(&mut self) -> bool {
        match &mut self.parts {
            Some(0) => false,
            Some(left) => {
                *left -= 1;
                true
            }
            None => true,
        }
    }

    fn files(&self) -> Vec<(&str, &[u8])> {
        let nodes = self.nodes.values();
        let files = nodes.filter_map(|node| Some((node.path.as_str(), node.bytes.as_deref()?)));
        files.collect()
    }
}

pub(crate) struct Request {
    pub(crate) method: String,
    /// The path that was asked for, as it was meant, and what followed it.
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) body: Vec<u8>,
}

impl Request {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    pub(crate) fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    /// The bytes that are asked for of `whole`, as an answer.
    pub(crate) fn part_of(&self, whole: &[u8]) -> Reply {
        let range = self.header("range").and_then(|r| r.strip_prefix("bytes="));
        let (from, to) = range.unwrap().split_once('-').unwrap();
        let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
        let range = format!("bytes {from}-{to}/{}", whole.len());
        Reply {
            status: 206,
            headers: vec![("Content-Range".into(), range)],
            body: whole[from..=to].to_vec(),
        }
    }
}

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    pub(crate) fn json(status: u16, body: &serde_json::Value) -> Self {
        Self::plain(status, &body.to_string())
    }

    pub(crate) fn plain(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }
}

/// How a service answers. It is given the address it is at.
pub(crate) type Answer = fn(&mut World, &Request, &str) -> Reply;

/// Starts a service, and says where it is.
pub(crate) async fn serve(answer: Answer) -> (String, Arc<Mutex<World>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let mut world = World::default();
    world.put_top();
    let world = Arc::new(Mutex::new(world));
    let (serving, at) = (world.clone(), host.clone());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (world, at) = (serving.clone(), at.clone());
            tokio::spawn(async move {
                while let Some(head) = read_head(&mut stream).await {
                    let mut lines = head.lines();
                    let mut words = lines.next().unwrap().split(' ');
                    let method = words.next().unwrap().to_owned();
                    let target = words.next().unwrap();
                    let (path, query) = target.split_once('?').unwrap_or((target, ""));
                    let headers: HashMap<String, String> = lines
                        .filter_map(|line| line.split_once(": "))
                        .map(|(name, value)| (name.to_ascii_lowercase(), value.to_owned()))
                        .collect();
                    let length = headers.get("content-length");
                    let mut body = vec![0; length.map_or(0, |n| n.parse().unwrap())];
                    stream.read_exact(&mut body).await.unwrap();
                    let request = Request {
                        method,
                        path: decoded(path),
                        query: decoded(query),
                        headers,
                        body,
                    };
                    let reply = {
                        let mut world = world.lock().unwrap();
                        let line = format!("{} {}", request.method, request.path);
                        world.asked.push(line);
                        if world.busy > 0 {
                            world.busy -= 1;
                            Reply {
                                headers: vec![("Retry-After".into(), "0".into())],
                                ..Reply::plain(429, "slow down")
                            }
                        } else {
                            answer(&mut world, &request, &at)
                        }
                    };
                    let mut text = format!("HTTP/1.1 {} Answer\r\n", reply.status);
                    for (name, value) in reply.headers {
                        write!(text, "{name}: {value}\r\n").unwrap();
                    }
                    if reply.status != 204 {
                        write!(text, "Content-Length: {}\r\n", reply.body.len()).unwrap();
                    }
                    text.push_str("\r\n");
                    stream.write_all(text.as_bytes()).await.unwrap();
                    stream.write_all(&reply.body).await.unwrap();
                }
            });
        }
    });
    (host, world)
}

impl World {
    fn put_top(&mut self) {
        let version = self.next();
        let top = Node {
            path: String::new(),
            id: format!("i{version}"),
            bytes: None,
            modified: THEN.into(),
            version,
        };
        self.nodes.insert(String::new(), top);
    }
}

/// One drive of the tests, and what it holds.
struct Held {
    native: Arc<dyn Native>,
    world: Arc<Mutex<World>>,
}

/// Each drive, empty.
async fn all() -> [Held; 2] {
    let (host, world) = serve(crate::dropbox::tests::answer).await;
    let dropbox = Held {
        native: Arc::new(crate::dropbox::tests::at(&host)),
        world,
    };
    let (host, world) = serve(crate::onedrive::tests::answer).await;
    let onedrive = Held {
        native: Arc::new(crate::onedrive::tests::at(&host)),
        world,
    };
    [dropbox, onedrive]
}

impl Held {
    fn place(&self, path: &str) -> Cloud {
        Cloud {
            scheme: self.native.scheme().into(),
            bucket: String::new(),
            ..super::at(path)
        }
    }

    fn store(&self) -> Store {
        let mut store = Store::over(super::empty(), &self.place(""));
        store.native = Some(self.native.clone());
        store
    }

    fn put(&self, path: &str, bytes: &[u8]) {
        self.world.lock().unwrap().put(path, Some(bytes), THEN);
    }

    fn bytes(&self, path: &str) -> Option<Vec<u8>> {
        self.world.lock().unwrap().find(path)?.bytes.clone()
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.world.lock().unwrap().asked)
    }

    fn holds(&self) -> Vec<String> {
        let world = self.world.lock().unwrap();
        let files = world.files();
        files.into_iter().map(|(path, _)| path.to_owned()).collect()
    }

    async fn look(&self, path: &str) -> Result<Objects, Failure> {
        self.look_for(path, &mut Selection::default()).await
    }

    async fn look_for(&self, path: &str, selection: &mut Selection) -> Result<Objects, Failure> {
        let (native, place) = (self.native.clone(), self.place(path));
        Objects::from_drive(super::empty(), native, &place, Asked::default(), selection).await
    }

    /// Copies what `source` holds into the folder `out`.
    async fn copy(
        &self,
        source: Arc<dyn Source>,
        staging: &Path,
    ) -> Result<engine::Copied, engine::Error> {
        let store = self.store();
        engine::copy(
            vec![source],
            None,
            MIN_CHUNK_SIZE,
            |tree: &Arc<Tree>| Arc::new(Stored::inside(&store, tree.clone(), "out", staging)),
            engine::Options::default(),
            Arc::new(|_| {}),
        )
        .await
    }
}

fn why(failed: Result<engine::Copied, engine::Error>) -> Failure {
    match failed {
        Err(engine::Error::Place(why)) => why,
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("it went through"),
    }
}

/// One file of `size` bytes called `sample`, in memory.
fn one(size: usize) -> (Sample, Arc<Memory>) {
    let sample = Sample::of(&[("", Some(size))]).unwrap();
    let tree = sample.artifact.tree().clone();
    let held = Arc::new(Memory::holding(tree, &sample.files).unwrap());
    (sample, held)
}

#[tokio::test]
async fn a_folder_and_a_file_of_a_drive_are_sources() {
    let folder = Sample::new().unwrap();
    let file = Sample::of(&[("", Some(3 * MIN_CHUNK_SIZE as usize + 5))]).unwrap();
    for drive in all().await {
        for (entry, bytes) in folder.artifact.tree().entries().iter().zip(&folder.files) {
            let path = format!("in/sample/{}", entry.path);
            let path = path.trim_end_matches('/');
            let bytes = entry.is_file().then_some(&bytes[..]);
            drive.world.lock().unwrap().put(path, bytes, THEN);
        }
        let source = drive.look("in/sample").await.unwrap();
        assert_eq!(check_source(&source, &folder).await, Ok(()), "{drive:?}");
        drive.put("Größe 1#?%/sample", &file.files[0]);
        let source = drive.look("Größe 1#?%/sample").await.unwrap();
        assert_eq!(check_source(&source, &file).await, Ok(()), "{drive:?}");

        assert_eq!(kind(&drive.look("in/none").await), "absent");
        assert_eq!(kind(&drive.look("in/sample/a.bin/").await), "fatal");
        let top = drive.look("").await.unwrap();
        assert_eq!(top.describe().await.unwrap().name, drive.native.scheme());
        assert!(paths(&top).await.contains(&"in/sample/sub/b.bin".into()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drive_is_a_place_to_write_to() {
    for drive in all().await {
        let tmp = tempfile::tempdir().unwrap();
        let place = |tree: &Arc<Tree>, name: &str| {
            let (dir, staging) = (format!("new/{name}"), tmp.path().join(name));
            let store = drive.store();
            Arc::new(Stored::inside(&store, tree.clone(), &dir, &staging))
        };
        assert_eq!(check(place).await, Ok(()), "{drive:?}");
    }
}

/// A file goes with its time, to the second, and one that is there with it
/// is not sent again. A folder is asked once for all that is in it.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_in_a_drive_with_its_time_is_not_sent_again() {
    for drive in all().await {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("in");
        std::fs::create_dir_all(from.join("empty")).unwrap();
        let at = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 999_999_999);
        for name in ["a", "b", "c"] {
            let file = std::fs::File::create(from.join(name)).unwrap();
            std::io::Write::write_all(&mut &file, name.as_bytes()).unwrap();
            file.set_modified(at).unwrap();
        }
        let source = || {
            let scanned = fs::scan(&from, MIN_CHUNK_SIZE).unwrap();
            Arc::new(fs::Folder::whole(Arc::new(scanned.tree), scanned.root))
        };
        let staging = tmp.path().join("staging");
        let first = drive.copy(source(), &staging).await.unwrap();
        assert_eq!(first.fetched, 3);
        assert_eq!(drive.bytes("out/in/b").unwrap(), b"b");
        {
            let world = drive.world.lock().unwrap();
            assert_eq!(
                world.find("out/in/a").unwrap().modified,
                "2023-11-14T22:13:20Z"
            );
            assert!(world.find("out/in/empty").unwrap().bytes.is_none());
        }
        assert!(!staging.exists());

        drive.asked();
        let again = drive.copy(source(), &staging).await.unwrap();
        assert_eq!((again.fetched, again.verification), (0, None));
        let asked = drive.asked();
        assert!(asked.len() <= 8, "{asked:#?}");

        std::fs::write(from.join("b"), b"another").unwrap();
        drive.copy(source(), &staging).await.unwrap();
        assert_eq!(drive.bytes("out/in/b").unwrap(), b"another");
        let files = ["out/in/a", "out/in/b", "out/in/c"];
        assert_eq!(drive.holds(), files);
    }
}

/// A large file goes in parts, and a copy that was cut off sends only those
/// the drive does not have.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_that_was_cut_off_is_carried_on() {
    let (sample, held) = one(25 * 1024 * 1024 + 7);
    for drive in all().await {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        drive.world.lock().unwrap().parts = Some(2);
        let cut_off = why(drive.copy(held.clone(), &staging).await);
        assert_eq!(kind::<()>(&Err(cut_off)), "unreachable");
        assert_eq!(drive.holds(), [""; 0]);

        // Two parts of it are there, and one or two are left.
        drive.world.lock().unwrap().parts = Some(2);
        drive.copy(held.clone(), &staging).await.unwrap();
        assert_eq!(drive.bytes("out/sample").as_ref(), Some(&sample.files[0]));
        let left: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

/// What a drive has forgotten of an upload is sent again from the start.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_the_drive_forgot_begins_again() {
    let (sample, held) = one(25 * 1024 * 1024 + 7);
    for drive in all().await {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        drive.world.lock().unwrap().parts = Some(1);
        why(drive.copy(held.clone(), &staging).await);
        {
            let mut world = drive.world.lock().unwrap();
            world.arriving.clear();
            world.parts = None;
        }
        drive.copy(held.clone(), &staging).await.unwrap();
        assert_eq!(drive.bytes("out/sample").as_ref(), Some(&sample.files[0]));
    }
}

/// Nothing is replaced but the version that was seen, and a drive that says
/// another digest than the bytes have is not believed.
#[tokio::test(flavor = "multi_thread")]
async fn only_what_was_seen_is_replaced_and_what_is_said_is_checked() {
    let (_, large) = one(25 * 1024 * 1024 + 7);
    let (_, small) = one(100);
    for drive in all().await {
        let native = &drive.native;
        drive.put("out/sample", b"first");
        let seen = native.file("out/sample").await.unwrap().unwrap();
        drive.put("out/sample", b"second");
        for held in [&large, &small] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("sample");
            let size = held.describe().await.unwrap().entries[0].0.size();
            let bytes = held.read(0, 0, u32::try_from(size).unwrap());
            std::fs::write(&path, bytes.await.unwrap()).unwrap();
            let scanned = fs::scan(&path, MIN_CHUNK_SIZE).unwrap();
            let folder = fs::Folder::whole(Arc::new(scanned.tree), scanned.root);
            for old in [Some(&seen), None] {
                let upload = crate::upload::Upload {
                    key: "out/sample",
                    place: "the place",
                    folder: Some(&folder),
                    file: 0,
                    size,
                    modified: None,
                    staging: &tmp.path().join("staging"),
                    progress: &Arc::default(),
                };
                let sent = native.put(upload, old).await;
                assert_eq!(kind(&sent), "changed", "{sent:?} {drive:?}");
            }
        }
        assert_eq!(drive.bytes("out/sample").unwrap(), b"second");
        let gone = native.delete(&seen, "out/sample", true).await;
        assert_eq!(kind(&gone), "changed", "{gone:?}");

        drive.world.lock().unwrap().lies = true;
        for held in [large.clone(), small.clone()] {
            let tmp = tempfile::tempdir().unwrap();
            let sent = why(drive.copy(held, &tmp.path().join("staging")).await);
            assert!(matches!(sent, Failure::Corrupt(_)), "{sent:?}");
        }
    }
}

/// Folders are walked one by one, so that one that is left out is not
/// opened at all.
#[tokio::test]
async fn filters_open_only_the_folders_that_are_wanted() {
    for drive in all().await {
        for path in ["src/main", "src/cache/data", "src/deeper/keep", "build/log"] {
            drive.put(&format!("root/{path}"), b"x");
        }
        let rules: Rules = ["cache/", "/build/"]
            .map(|p| (Action::Exclude, p.parse().unwrap()))
            .into_iter()
            .collect();
        let mut selection = Selection::new(&rules);
        drive.asked();
        let source = drive.look_for("root/", &mut selection).await.unwrap();
        assert_eq!(
            paths(&source).await,
            ["/", "src/", "src/deeper/", "src/deeper/keep", "src/main"]
        );
        let excluded: Vec<_> = selection.excluded.into_iter().collect();
        assert_eq!(excluded, ["build", "src/cache"]);
        // The folder itself, and three listings of at most two pages.
        assert!(drive.asked().len() <= 7);
    }
}

#[tokio::test]
async fn no_folder_is_opened_that_lies_too_deep() {
    for drive in all().await {
        for path in ["top", "a/one", "a/b/two", "a/b/c/three", "d/four"] {
            drive.put(&format!("root/{path}"), b"x");
        }
        let expected = [
            (1, vec!["/", "a/", "d/", "top"]),
            (2, vec!["/", "a/", "a/b/", "a/one", "d/", "d/four", "top"]),
        ];
        for (depth, expected) in expected {
            let mut selection = Selection {
                depth: Some(depth),
                ..Selection::default()
            };
            drive.asked();
            let source = drive.look_for("root/", &mut selection).await.unwrap();
            assert_eq!(paths(&source).await, expected);
            // The folder itself, then it, and then `a` and `d`. Each is
            // listed in one page or two.
            assert!(drive.asked().len() <= [3, 7][depth - 1]);
        }
    }
}

#[tokio::test]
async fn folders_are_made_moved_and_removed_only_when_empty() {
    for drive in all().await {
        let store = drive.store();
        store.mkdir("a/b/c").await.unwrap();
        store.mkdir("a/b/c").await.unwrap();
        assert!(store.is_folder("a/b/c").await.unwrap());
        assert!(!store.is_folder("a/x").await.unwrap());
        drive.put("a/b/file", b"bytes");
        assert_eq!(kind(&store.mkdir("a/b/file").await), "fatal");
        assert_eq!(kind(&store.mkdir("a/b/file/in").await), "fatal");
        assert_eq!(kind(&store.rmdir("a/b").await), "fatal");
        assert_eq!(kind(&store.rmdir("a/b/file").await), "fatal");
        assert_eq!(kind(&store.rmdir("a/none").await), "absent");
        store.rmdir("a/b/c").await.unwrap();
        assert!(!store.is_folder("a/b/c").await.unwrap());

        assert_eq!(kind(&store.move_path("a/none", "b", false).await), "absent");
        assert_eq!(kind(&store.move_path("a", "a/b/in", false).await), "fatal");
        store.move_path("a", "new/a", true).await.unwrap();
        assert!(!store.is_folder("new").await.unwrap());
        store.move_path("a", "new/a", false).await.unwrap();
        assert_eq!(drive.bytes("new/a/b/file").unwrap(), b"bytes");
        assert!(!store.is_folder("a").await.unwrap());

        // A file takes the place of a file, and never of a folder.
        drive.put("other", b"replaced");
        let onto = store.move_path("new/a/b/file", "other", false).await;
        onto.unwrap();
        assert_eq!(drive.bytes("other").unwrap(), b"bytes");
        let onto = store.move_path("other", "new/a", false).await;
        assert_eq!(kind(&onto), "fatal");
    }
}

/// `A` and `a` are one name to these drives. What is written under one is
/// not put in the place of the other, and one can become the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_in_other_letters_is_not_taken_for_another_file() {
    let (_, held) = one(10);
    for drive in all().await {
        drive.put("out/Sample", b"another");
        let tmp = tempfile::tempdir().unwrap();
        let refused = why(drive.copy(held.clone(), tmp.path()).await);
        assert!(refused.to_string().contains("\"Sample\""), "{refused}");
        assert_eq!(drive.bytes("out/Sample").unwrap(), b"another");
        assert_eq!(kind(&drive.store().mkdir("OUT").await), "fatal");

        let store = drive.store();
        store
            .move_path("out/Sample", "out/sample", false)
            .await
            .unwrap();
        assert_eq!(drive.holds(), ["out/sample"]);
        assert_eq!(drive.bytes("out/sample").unwrap(), b"another");
    }
}

#[tokio::test]
async fn a_sync_keeps_what_it_replaces_and_removes_only_what_it_saw() {
    for drive in all().await {
        for path in ["to/keep", "to/sub/old", "to/changing", ".mux-trash/1/x"] {
            drive.put(path, path.as_bytes());
        }
        drive.world.lock().unwrap().put("to/empty", None, THEN);
        let store = drive.store();
        let listed = store.inventory("to", "to").await.unwrap();
        assert!(listed.directories());
        assert_eq!(listed.precision(), model::place::Precision::Seconds);
        let entries = listed.tree().unwrap().entries().iter();
        let there: Vec<_> = entries.map(|entry| entry.path.as_str()).collect();
        assert_eq!(there, ["", "changing", "empty", "keep", "sub", "sub/old"]);
        assert_eq!(listed.read("keep", 3, 4).await.unwrap(), b"keep");
        assert_eq!(listed.read("keep", 0, 0).await.unwrap(), b"");

        listed.make_folder_at(".mux-trash/2/sub").await.unwrap();
        listed
            .backup("sub/old", ".mux-trash/2/sub/old")
            .await
            .unwrap();
        assert_eq!(drive.bytes(".mux-trash/2/sub/old").unwrap(), b"to/sub/old");
        assert_eq!(kind(&listed.remove("sub", true, true).await), "fatal");
        listed.remove("sub/old", false, true).await.unwrap();
        listed.remove("sub", true, true).await.unwrap();
        assert!(!store.is_folder("to/sub").await.unwrap());

        drive.put("to/changing", b"since");
        assert_eq!(
            kind(&listed.remove("changing", false, true).await),
            "changed"
        );
        assert_eq!(
            kind(&listed.backup("changing", ".mux-trash/2/c").await),
            "changed"
        );
        assert_eq!(drive.bytes("to/changing").unwrap(), b"since");

        // The trash of an earlier sync is not a part of the whole drive,
        // unless that is to be removed.
        let whole = store.inventory("", "root").await.unwrap();
        let entries = whole.tree().unwrap().entries().iter();
        assert!(entries.map(|e| &e.path).all(|path| !path.contains("trash")));
        let all = &mut Selection::of_all(&Rules::default());
        let whole = store.inventory_filtered("", "root", all).await.unwrap();
        let mut entries = whole.tree().unwrap().entries().iter();
        assert!(entries.any(|entry| entry.path == ".mux-trash/2/sub/old"));
        assert!(
            store
                .inventory("none", "none")
                .await
                .unwrap()
                .tree()
                .is_none()
        );
    }
}

/// A drive says what digest the bytes of a file have. A copy is held to it,
/// and a file with other bytes does not get its name.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_from_a_drive_is_checked_against_the_digest_it_gives() {
    for drive in all().await {
        // More than one piece of 4 MiB, of which Dropbox makes its digest.
        let large: Vec<u8> = (0..9_000_000_u32).map(|n| (n % 253) as u8).collect();
        for (path, bytes) in [("in/large", &large[..]), ("in/a", b"small"), ("in/no", b"")] {
            drive.put(path, bytes);
        }
        let copy = async |into: &Path| {
            let source: Arc<dyn Source> = Arc::new(drive.look("in").await.unwrap());
            engine::copy(
                vec![source],
                None,
                MIN_CHUNK_SIZE,
                |tree: &Arc<Tree>| Arc::new(fs::Folder::inside(tree.clone(), into)),
                engine::Options::default(),
                Arc::new(|_| {}),
            )
            .await
        };
        let tmp = tempfile::tempdir().unwrap();
        let copied = copy(tmp.path()).await.unwrap();
        assert_eq!(copied.verification, Some(Verification::Verified));
        assert_eq!(std::fs::read(tmp.path().join("in/large")).unwrap(), large);

        drive.world.lock().unwrap().lies = true;
        let tmp = tempfile::tempdir().unwrap();
        let failed = why(copy(tmp.path()).await);
        assert!(matches!(failed, Failure::Corrupt(_)), "{failed:?}");
        assert!(!tmp.path().join("in/large").exists());
        assert!(!tmp.path().join("in/a").exists());
    }
}

/// Two files are compared by the digest the drive gives, and the drive is
/// not asked for a byte.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_is_compared_with_a_drive_without_reading_the_drive() {
    for drive in all().await {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("in");
        std::fs::create_dir(&from).unwrap();
        for (name, bytes) in [("same", b"the same"), ("other", b"over it ")] {
            std::fs::write(from.join(name), bytes).unwrap();
            drive.put(&format!("in/{name}"), b"the same");
        }
        let here = fs::scan(&from, MIN_CHUNK_SIZE).unwrap();
        let here = fs::Folder::whole(Arc::new(here.tree), here.root);
        let there = drive.look("in").await.unwrap();
        let plan = async |source: Arc<dyn Source>| {
            engine::plan(&[source], None, MIN_CHUNK_SIZE).await.unwrap()
        };
        let ours = plan(Arc::new(here.clone())).await;
        let theirs = plan(Arc::new(there.clone())).await;
        drive.asked();
        let mut found = Vec::new();
        for (left, right) in [
            (
                (&here as &dyn Source, &ours),
                (&there as &dyn Source, &theirs),
            ),
            ((&there, &theirs), (&here, &ours)),
            ((&there, &theirs), (&there, &theirs)),
        ] {
            engine::inspect::compare_with(
                (left.0, &left.1.tree, left.1.known()),
                (right.0, &right.1.tree, right.1.known()),
                false,
                |path, same| {
                    found.push((path.to_owned(), same));
                    Ok(())
                },
            )
            .await
            .unwrap();
        }
        let said: Vec<_> = found
            .iter()
            .filter(|(path, _)| !path.is_empty())
            .map(|(path, same)| (path.as_str(), *same))
            .collect();
        let differs = [("other", false), ("same", true)];
        let equal = [("other", true), ("same", true)];
        assert_eq!(said, [differs, differs, equal].concat());
        assert_eq!(drive.asked(), [""; 0]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drive_that_asks_to_wait_is_waited_for_and_a_token_is_not_shown() {
    for drive in all().await {
        drive.put("a", b"bytes");
        drive.world.lock().unwrap().busy = 3;
        assert!(drive.native.file("a").await.unwrap().is_some());
        drive.world.lock().unwrap().busy = 100;
        assert_eq!(kind(&drive.native.file("a").await), "unreachable");
        drive.world.lock().unwrap().busy = 0;
        assert!(!format!("{:?}", drive.native).contains("test"));
        let account = drive.native.account().await.unwrap();
        assert_eq!(account, "whose");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drive_says_how_much_room_it_has() {
    let some = |total, used, free| Room { total, used, free };
    let whole = some(Some(100), Some(30), Some(70));
    let [dropbox, onedrive] = all().await;
    let asked = async |drive: &Held, quota: serde_json::Value| {
        drive.world.lock().unwrap().quota = quota;
        drive.store().room("any/where").await
    };

    let alone = json!({"used": 30, "allocation": {".tag": "individual", "allocated": 100}});
    assert_eq!(asked(&dropbox, alone).await, Ok(Some(whole)));
    // One of a team can fill what the others left.
    let team = json!({"used": 5, "allocation": {".tag": "team", "used": 30, "allocated": 100}});
    assert_eq!(asked(&dropbox, team).await, Ok(Some(whole)));
    let other = json!({"used": 5, "allocation": {".tag": "other"}});
    assert_eq!(
        asked(&dropbox, other).await,
        Ok(Some(some(None, Some(5), None)))
    );

    let quota = json!({"total": 100, "used": 30, "remaining": 70, "state": "normal"});
    assert_eq!(asked(&onedrive, quota).await, Ok(Some(whole)));
    let no_limit = json!({"total": 0, "used": 30, "remaining": 0});
    assert_eq!(
        asked(&onedrive, no_limit).await,
        Ok(Some(some(None, Some(30), None)))
    );
    let nothing = asked(&onedrive, json!(null)).await.unwrap_err();
    assert!(nothing.to_string().contains("does not say"), "{nothing}");
}

/// A link lasts until it is taken back, or until it ends if that was asked
/// for, and there is one of each thing.
#[tokio::test(flavor = "multi_thread")]
async fn a_drive_gives_a_link_and_takes_it_back() {
    let hour = Some(std::time::Duration::from_hours(1));
    for drive in all().await {
        drive.put("in/a file", b"bytes");
        let store = drive.store();
        assert_eq!(kind(&store.share("in/none", None).await), "absent");
        assert_eq!(kind(&store.unshare("in/none").await), "absent");
        assert_eq!(kind(&store.unshare("in/a file").await), "absent");

        let link = store.share("in/a file", None).await.unwrap();
        assert_eq!(link.until, None);
        assert_eq!(store.share("in/a file", None).await.unwrap(), link);
        let ends = store.share("in/a file", hour).await.unwrap();
        assert_eq!(ends.url, link.url);
        assert!(ends.until.is_some());
        {
            let world = drive.world.lock().unwrap();
            assert_eq!(world.links.values().collect::<Vec<_>>(), [&ends.until]);
        }

        // The folder has its own, and keeps it.
        let folder = store.share("in", None).await.unwrap();
        assert_ne!(folder.url, link.url);
        store.unshare("in/a file").await.unwrap();
        assert_eq!(drive.world.lock().unwrap().links.len(), 1);
        assert_eq!(kind(&store.unshare("in/a file").await), "absent");
    }
}

/// Whoever wants a link to end is not given one that does not.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_would_not_end_is_not_given_for_one_that_does() {
    for drive in all().await {
        drive.put("file", b"bytes");
        drive.world.lock().unwrap().endless = true;
        let hour = Some(std::time::Duration::from_hours(1));
        let Err(Failure::Fatal(why)) = drive.store().share("file", hour).await else {
            panic!("{drive:?} gave a link");
        };
        let back = format!("`mux link --remove {}://file`", drive.native.scheme());
        assert!(why.contains(&back), "{why}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_file_is_made_with_its_time() {
    let at = Timestamp {
        seconds: 1_700_000_000,
        nanos: 5,
    };
    for drive in all().await {
        drive.store().touch("new/file", at).await.unwrap();
        let world = drive.world.lock().unwrap();
        let made = world.find("new/file").unwrap();
        assert_eq!(made.bytes.as_deref(), Some(&[][..]));
        assert_eq!(made.modified, "2023-11-14T22:13:20Z");
    }
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.native.scheme())
    }
}

/// What is in the drive is what a digest is of.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_there_and_right_is_found_by_reading_it() {
    let (sample, _) = one(2 * MIN_CHUNK_SIZE as usize + 1);
    for drive in all().await {
        drive.put("out/sample", &sample.files[0]);
        let tree = sample.artifact.tree().clone();
        let tmp = tempfile::tempdir().unwrap();
        let store = drive.store();
        let place = Arc::new(Stored::inside(&store, tree.clone(), "out", tmp.path()));
        let expected = |index: u64| Some(Hash::of(&sample.chunk(index)));
        let count = tree.file_chunks(0).count();
        let begun = tokio::task::spawn_blocking({
            let digests: Vec<_> = (0..count as u64).map(expected).collect();
            let place = place.clone();
            move || {
                let at = |index: u64| digests[usize::try_from(index).unwrap()];
                Sink::begin(&*place, &at, &|_| {}).unwrap()
            }
        });
        let begun = begun.await.unwrap();
        assert!((0..count as u64).all(|index| begun.held.get(index)));
    }
}
