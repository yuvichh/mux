//! A mount without a system that asks it.

mod looks;

use super::files::{Files, Kind};
use super::*;
use crate::Disk;
use model::artifact::{EntryMetadata, PART_SUFFIX};
use model::keeper::{Inside, Manner};
use model::listing::numbered::ROOT;
use model::place::{Capabilities, Description, Failure, Pending, Reader, Source};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// The files of a mount that nothing can be changed in.
async fn mounted(root: &Path) -> Arc<Files> {
    let disk = Arc::new(Disk::new(root));
    let mounted = Mounted {
        shown: disk.look_into("").await.unwrap().shown,
        looker: Some(disk),
        keeper: None,
    };
    View::new(mounted, Arc::default()).unwrap().files
}

async fn find(files: &Arc<Files>, path: &str) -> Done<Facts> {
    let mut found = files.facts(ROOT);
    for name in path.split('/') {
        found = files.find_now(found?.number, name).await;
    }
    found
}

#[tokio::test]
async fn the_mount_looks_up_children_and_reads_just_the_requested_range() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub/data"), b"abcdef").unwrap();
    let files = mounted(tmp.path()).await;
    let sub = files.find(ROOT, "sub").unwrap();
    // Nobody has looked into it yet.
    assert_eq!(files.find(sub.number, "data"), Err(Errno::ENOENT));
    let data = files.find_now(sub.number, "data").await.unwrap();
    assert_eq!((sub.kind, data.kind), (Kind::Folder, Kind::File));
    assert_eq!(files.find(ROOT, "data"), Err(Errno::ENOENT));
    assert_eq!(files.read(data.number, 1, 3).await.unwrap(), b"bcd");
    assert_eq!(files.read(data.number, 4, 8).await.unwrap(), b"ef");
    assert_eq!(files.read(data.number, 8, 1).await.unwrap(), b"");
    assert_eq!(files.read(sub.number, 0, 1).await, Err(Errno::EISDIR));
    assert_eq!(files.read(99, 0, 1).await, Err(Errno::ENOENT));
    assert_eq!(number(INodeNo(0)), Err(Errno::ENOENT));
    assert_eq!(number(inode(data.number)), Ok(data.number));

    // Nothing is changed where nobody is there to do it.
    assert!(!files.changes());
    assert_eq!(files.create(ROOT, "new", 0o644), Err(Errno::EROFS));
    assert_eq!(files.write(data.number, 0, b"x").await, Err(Errno::EROFS));
    assert_eq!(
        files.remove(sub.number, "data", false).await,
        Err(Errno::EROFS)
    );
}

#[tokio::test]
async fn link_chains_cannot_lead_a_reader_out_of_the_mount() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("source");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("data"), b"inside").unwrap();
    symlink("..", root.join("sub/up")).unwrap();
    symlink("sub/up/data", root.join("safe")).unwrap();
    let files = mounted(&root).await;
    let safe = files.find(ROOT, "safe").unwrap();
    assert_eq!((safe.kind, safe.size), (Kind::Link, 11));
    assert_eq!(files.target(safe.number).unwrap(), "sub/up/data");
    assert_eq!(files.target(ROOT), Err(Errno::EINVAL));
    let up = find(&files, "sub/up").await.unwrap();
    assert_eq!(files.target(up.number).unwrap(), "..");
    // The rest is there as before.
    symlink("sub/up/../outside", root.join("escape")).unwrap();
    symlink("loop", root.join("loop")).unwrap();
    let files = mounted(&root).await;
    let escape = files.find(ROOT, "escape").unwrap();
    assert_eq!(files.target(escape.number), Err(Errno::EACCES));
    // The system gives up on this one.
    let circle = files.find(ROOT, "loop").unwrap();
    assert_eq!(files.target(circle.number).unwrap(), "loop");
    assert!(find(&files, "data").await.is_ok());
}

#[tokio::test]
async fn a_directory_changed_to_a_link_cannot_redirect_mounted_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("source");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/data"), b"inside").unwrap();
    let files = mounted(&root).await;
    let file = find(&files, "sub/data").await.unwrap().number;
    let outside = tmp.path().join("unrelated");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("data"), b"secret").unwrap();
    std::fs::rename(root.join("sub"), root.join("saved")).unwrap();
    symlink(&outside, root.join("sub")).unwrap();
    assert_eq!(files.read(file, 0, 6).await, Err(Errno::ESTALE));
}

/// A folder of this machine that can be told to act like a store far away:
/// it takes copies of files, and sometimes none.
struct Place {
    disk: Disk,
    /// A folder for files on their way, if they do not go where they are to
    /// be saved.
    rooms: Option<PathBuf>,
    next: AtomicUsize,
    /// How many files are not taken before one is.
    refuses: Mutex<usize>,
    /// What was done, in the order it was.
    done: Mutex<Vec<String>>,
    /// The folders that were looked into, likewise.
    looks: Mutex<Vec<String>>,
    /// Nothing is listed while this is held.
    listing: tokio::sync::RwLock<()>,
    /// How many milliseconds that takes at the least.
    takes: AtomicU64,
    /// Why nothing can be listed.
    failure: Mutex<Option<Failure>>,
    /// It has no empty folders, as a bucket has none.
    is_bucket: bool,
    /// Whether the connection was cut over which files are read. There is a
    /// new one then for what is listed from then on.
    is_cut: Mutex<Arc<AtomicBool>>,
}

/// What is read over a connection.
#[derive(Debug)]
struct Line {
    source: Arc<dyn Source>,
    is_cut: Arc<AtomicBool>,
}

impl Source for Line {
    fn capabilities(&self) -> Capabilities {
        self.source.capabilities()
    }

    fn describe(&self) -> Pending<'_, Description> {
        self.source.describe()
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        if self.is_cut.load(Ordering::Relaxed) {
            let why = Failure::Unreachable("the connection was cut".into());
            return Box::pin(std::future::ready(Err(why)));
        }
        self.source.open(file, offset, len)
    }
}

impl Place {
    fn note(&self, what: &str, path: &str) {
        self.done.lock().unwrap().push(format!("{what} {path}"));
    }

    /// What was done since this was asked.
    fn done(&self) -> Vec<String> {
        std::mem::take(&mut self.done.lock().unwrap())
    }
}

impl Looker for Place {
    fn manner(&self) -> Manner {
        Manner {
            in_place: self.rooms.is_none(),
            has_folders: !self.is_bucket,
        }
    }

    fn look_into<'a>(&'a self, path: &'a str) -> Pending<'a, Inside> {
        self.looks.lock().unwrap().push(path.to_owned());
        Box::pin(async move {
            let found = self.disk.look_into(path).await;
            let takes = self.takes.load(Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(takes)).await;
            drop(self.listing.read().await);
            if let Some(failure) = self.failure.lock().unwrap().clone() {
                return Err(failure);
            }
            found.map(|mut inside| {
                inside.shown.source = Arc::new(Line {
                    source: inside.shown.source,
                    is_cut: self.is_cut.lock().unwrap().clone(),
                });
                inside
            })
        })
    }
}

impl Keeper for Place {
    fn room(&self, path: &str) -> Result<String, Failure> {
        let Some(rooms) = &self.rooms else {
            return self.disk.room(path);
        };
        let next = self.next.fetch_add(1, Ordering::Relaxed);
        Ok(rooms.join(next.to_string()).to_str().unwrap().to_owned())
    }

    fn put_aside(&self, room: &str, path: &str) -> String {
        self.note("aside", path);
        room.to_owned()
    }

    fn fetch<'a>(&'a self, path: &'a str, room: &'a str) -> Pending<'a, ()> {
        self.note("fetch", path);
        self.disk.fetch(path, room)
    }

    fn save<'a>(&'a self, room: &'a str, path: &'a str) -> Pending<'a, ()> {
        let refused = {
            let mut left = self.refuses.lock().unwrap();
            let refused = *left > 0;
            *left = left.saturating_sub(1);
            refused
        };
        if refused {
            self.note("refuse", path);
            let why = Failure::Unreachable("the store is away".into());
            return Box::pin(std::future::ready(Err(why)));
        }
        self.note("save", path);
        Box::pin(async move {
            if self.rooms.is_none() {
                return self.disk.save(room, path).await;
            }
            let arrived = self.disk.room(path)?;
            // Whoever writes meanwhile would write into what is saved.
            tokio::task::yield_now().await;
            std::fs::copy(room, &arrived).unwrap();
            // Not every system copies the time too.
            let time = std::fs::metadata(room).unwrap().modified().unwrap();
            let copied = std::fs::File::open(&arrived).unwrap();
            copied.set_modified(time).unwrap();
            self.disk.save(&arrived, path).await
        })
    }

    fn make_folder<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        self.note("make", path);
        self.disk.make_folder(path)
    }

    fn remove<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, ()> {
        assert!(!is_folder, "a folder is only removed when it is empty");
        self.note("remove", path);
        Box::pin(async move {
            self.disk.remove(path, is_folder).await?;
            let folder = path.rsplit_once('/').map(|(folder, _)| folder);
            if let Some(folder) = folder.filter(|_| self.is_bucket) {
                // There was never more of it than what lay in it.
                let _ = self.disk.remove_empty(folder).await;
            }
            Ok(())
        })
    }

    fn remove_empty<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        self.note("remove", path);
        self.disk.remove_empty(path)
    }

    fn rename<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()> {
        self.note("rename", from);
        self.disk.rename(from, to, is_folder)
    }

    fn copy<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()> {
        self.disk.copy(from, to, is_folder)
    }

    fn record<'a>(&'a self, path: &'a str, metadata: EntryMetadata) -> Pending<'a, ()> {
        self.note("record", path);
        self.disk.record(path, metadata)
    }

    fn look<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, Shown> {
        self.disk.look(path, is_folder)
    }
}

/// What a place does not say of its room is no reason not to write to it.
#[test]
fn a_mount_has_the_room_of_the_place() {
    let room = |total, used, free| Some(Room { total, used, free });
    let (block, plenty) = (u64::from(BLOCK), ROOM / u64::from(BLOCK));
    let of = |blocks: u64| Some(blocks * block);
    assert_eq!(blocks(room(of(100), of(40), of(50))), (100, 50));
    assert_eq!(blocks(room(of(100), of(40), None)), (100, 60));
    assert_eq!(blocks(room(None, None, of(50))), (50, 50));
    assert_eq!(blocks(room(None, None, None)), (plenty, plenty));
    // A drive without a limit.
    assert_eq!(blocks(room(None, of(40), None)), (plenty + 40, plenty));
    assert_eq!(blocks(room(None, Some(u64::MAX), None)).1, plenty);
    // Nothing is written to it.
    assert_eq!(blocks(None), (0, 0));
}

/// A mount of a folder with `a/x`, `a/sub/y` and `b` in it, each with its
/// own path as its bytes.
struct Trial {
    tmp: tempfile::TempDir,
    place: Arc<Place>,
    files: Arc<Files>,
}

impl Trial {
    async fn new(far_away: bool) -> Self {
        Self::of(far_away, false).await
    }

    async fn of(far_away: bool, is_bucket: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (root, rooms) = (tmp.path().join("place"), tmp.path().join("rooms"));
        std::fs::create_dir_all(root.join("a/sub")).unwrap();
        std::fs::create_dir(&rooms).unwrap();
        for path in ["a/x", "a/sub/y", "b"] {
            std::fs::write(root.join(path), path).unwrap();
        }
        let place = Arc::new(Place {
            disk: Disk::new(&root),
            rooms: far_away.then_some(rooms),
            next: AtomicUsize::new(0),
            refuses: Mutex::default(),
            done: Mutex::default(),
            looks: Mutex::default(),
            listing: tokio::sync::RwLock::default(),
            takes: AtomicU64::new(0),
            failure: Mutex::default(),
            is_bucket,
            is_cut: Mutex::default(),
        });
        let mounted = Mounted {
            shown: place.look_into("").await.unwrap().shown,
            looker: Some(place.clone()),
            keeper: Some(place.clone()),
        };
        let files = View::new(mounted, Arc::default()).unwrap().files;
        Self { tmp, place, files }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.tmp.path().join("place").join(path)
    }

    fn in_place(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.at(path)).ok()
    }

    async fn number(&self, path: &str) -> usize {
        find(&self.files, path).await.unwrap().number
    }

    /// The folder `path` lies in, and its name.
    async fn split<'a>(&self, path: &'a str) -> (usize, &'a str) {
        match path.rsplit_once('/') {
            Some((folder, name)) => (self.number(folder).await, name),
            None => (ROOT, path),
        }
    }

    async fn create(&self, path: &str) -> usize {
        let (folder, name) = self.split(path).await;
        self.files.create(folder, name, 0o644).unwrap().number
    }

    async fn open(&self, path: &str) -> usize {
        let number = self.number(path).await;
        self.files.open(number, true).unwrap();
        number
    }

    async fn write(&self, number: usize, offset: u64, data: &str) {
        if let Some(done) = self.files.write_now(number, offset, data.as_bytes()) {
            return done.unwrap();
        }
        let written = self.files.write(number, offset, data.as_bytes());
        written.await.unwrap();
    }

    /// Closes a file as a system does: it asks whether it is saved, and then
    /// lets go of it.
    async fn close(&self, number: usize) -> Done<()> {
        let saved = self.files.finish(number, Moment::Closed).await;
        self.leave(number).await;
        saved
    }

    async fn leave(&self, number: usize) {
        if self.files.close(number, true) {
            self.files.let_go(number).await;
        }
    }

    async fn rename(&self, from: &str, to: &str) -> Done<()> {
        let (from, to) = (self.split(from).await, self.split(to).await);
        self.files.rename(from, to, false).await
    }

    async fn remove(&self, path: &str) -> Done<()> {
        let is_folder = find(&self.files, path).await?.kind == Kind::Folder;
        let (folder, name) = self.split(path).await;
        self.files.remove(folder, name, is_folder).await
    }

    /// What is read at `path` through the mount.
    async fn read(&self, path: &str) -> Done<String> {
        let facts = find(&self.files, path).await?;
        let read = self.files.read(facts.number, 0, 1 << 20).await?;
        assert_eq!(read.len() as u64, facts.size, "{path}");
        Ok(String::from_utf8(read).unwrap())
    }

    /// All that is in the mount, and nothing that the place does not have.
    async fn paths(&self) -> Vec<String> {
        let mut all = Vec::new();
        let mut ahead = vec![(ROOT, String::new())];
        while let Some((folder, path)) = ahead.pop() {
            let handle = self.files.open_folder(folder).await.unwrap();
            let mut take = |at, number, kind, name: &str| {
                if at > 2 {
                    let path = format!("{path}{name}");
                    if kind == Kind::Folder {
                        ahead.push((number, format!("{path}/")));
                    }
                    all.push(path);
                }
                false
            };
            self.files.read_folder(handle, 0, &mut take).unwrap();
            self.files.close_folder(handle);
        }
        all.sort();
        assert!(all.iter().all(|path| self.at(path).exists()), "{all:?}");
        all
    }

    /// How many files on their way are left, here and in the place.
    fn rooms(&self) -> usize {
        let mut folders = vec![self.tmp.path().join("rooms"), self.at("")];
        let mut left = 0;
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if folder.ends_with("rooms") || path.to_str().unwrap().ends_with(PART_SUFFIX)
                {
                    left += 1;
                }
            }
        }
        left
    }
}

/// Both of a place on this machine, which takes the file itself, and of one
/// that is sent a copy of it.
const BOTH: [bool; 2] = [false, true];

#[tokio::test]
async fn a_file_is_saved_when_it_is_closed_and_not_before() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        let new = trial.create("a/new").await;
        trial.write(new, 0, "first").await;
        trial.write(new, 5, ", second").await;
        assert_eq!(trial.in_place("a/new"), None);
        assert_eq!(trial.read("a/new").await.unwrap(), "first, second");
        trial.close(new).await.unwrap();
        assert_eq!(trial.in_place("a/new").unwrap(), "first, second");
        assert_eq!(trial.place.done(), ["save a/new"]);
        assert_eq!(trial.rooms(), 0);
        assert_eq!(trial.read("a/new").await.unwrap(), "first, second");
        assert_eq!(trial.number("a/new").await, new);

        // Whoever writes to a part of a file has all of it.
        let x = trial.open("a/x").await;
        trial.write(x, 1, "+").await;
        assert_eq!(trial.in_place("a/x").unwrap(), "a/x");
        assert_eq!(trial.read("a/x").await.unwrap(), "a+x");
        trial.close(x).await.unwrap();
        assert_eq!(trial.in_place("a/x").unwrap(), "a+x");
        assert_eq!(trial.place.done(), ["fetch a/x", "save a/x"]);

        // Reading it saves nothing, and neither does opening it to write.
        let b = trial.open("b").await;
        assert_eq!(trial.files.read(b, 0, 9).await.unwrap(), b"b");
        trial.close(b).await.unwrap();
        assert_eq!(trial.place.done(), [""; 0]);
        assert_eq!(trial.rooms(), 0);
        assert_eq!(
            trial.paths().await,
            ["a", "a/new", "a/sub", "a/sub/y", "a/x", "b"]
        );
    }
}

#[tokio::test]
async fn a_new_file_that_is_closed_before_it_is_written_to_is_saved_once() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        // As a shell does it: the file is opened, given to a program under
        // another handle, and closed. The system tells of each close.
        let out = trial.create("out").await;
        trial.files.finish(out, Moment::Closed).await.unwrap();
        assert_eq!(trial.place.done(), [""; 0]);
        trial.write(out, 0, "one").await;
        trial.files.finish(out, Moment::Closed).await.unwrap();
        trial.leave(out).await;
        assert_eq!(trial.place.done(), ["save out"]);
        // Nothing is ever written to it: `touch`.
        let empty = trial.create("empty").await;
        trial.close(empty).await.unwrap();
        assert_eq!(trial.place.done(), ["save empty"]);
        assert_eq!(trial.in_place("empty").unwrap(), "");

        // More is written after it was saved, while it is still open.
        let log = trial.create("log").await;
        for (at, line) in [(0, "a\n"), (2, "b\n"), (4, "c\n")] {
            trial.write(log, at, line).await;
            trial.files.finish(log, Moment::Synced).await.unwrap();
            assert_eq!(trial.in_place("log").unwrap().len() as u64, at + 2);
        }
        trial.close(log).await.unwrap();
        assert_eq!(trial.in_place("log").unwrap(), "a\nb\nc\n");
        assert_eq!(trial.read("log").await.unwrap(), "a\nb\nc\n");
        assert_eq!(trial.rooms(), 0);
        // What is only sent a copy need not be fetched again.
        let fetched = trial
            .place
            .done()
            .iter()
            .filter(|it| it.starts_with("fetch"))
            .count();
        assert_eq!(fetched, if far_away { 0 } else { 2 });
    }
}

#[tokio::test]
async fn a_file_is_cut_and_filled_up() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        // `echo x > b`: it is opened, cut to nothing and written to. What it
        // had is not fetched for that.
        let b = trial.open("b").await;
        trial.files.resize(b, 0).await.unwrap();
        trial.write(b, 0, "new").await;
        assert_eq!(trial.in_place("b").unwrap(), "b");
        trial.close(b).await.unwrap();
        assert_eq!(trial.in_place("b").unwrap(), "new");
        assert_eq!(trial.place.done(), ["save b"]);
        // `truncate -s 5 a/x`, with nobody who has it open but to read it.
        let x = trial.number("a/x").await;
        trial.files.open(x, false).unwrap();
        trial.files.resize(x, 5).await.unwrap();
        assert_eq!(trial.in_place("a/x").unwrap(), "a/x\0\0");
        trial.files.resize(x, 1).await.unwrap();
        assert_eq!(trial.read("a/x").await.unwrap(), "a");
        assert_eq!(trial.files.facts(x).unwrap().size, 1);
        if trial.files.close(x, false) {
            trial.files.let_go(x).await;
        }
        assert_eq!(trial.in_place("a/x").unwrap(), "a");
        assert_eq!(trial.rooms(), 0);
    }
}

#[tokio::test]
async fn a_file_that_is_open_is_saved_where_it_is_by_then() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        let (x, new) = (trial.open("a/x").await, trial.create("a/new").await);
        trial.write(x, 0, "X").await;
        trial.write(new, 0, "new").await;
        trial.rename("a", "c").await.unwrap();
        trial.write(new, 3, "er").await;
        assert_eq!(trial.read("c/new").await.unwrap(), "newer");
        trial.close(x).await.unwrap();
        trial.rename("c/new", "c/sub/newer").await.unwrap();
        trial.close(new).await.unwrap();
        assert_eq!(trial.in_place("c/x").unwrap(), "X/x");
        assert_eq!(trial.in_place("c/sub/newer").unwrap(), "newer");
        assert!(!trial.at("a").exists() && trial.in_place("c/new").is_none());
        assert_eq!(
            (trial.number("c/x").await, trial.number("c/sub/newer").await),
            (x, new)
        );
        // What lies in a folder that was moved can be read there.
        assert_eq!(trial.read("c/sub/y").await.unwrap(), "a/sub/y");
        assert_eq!(trial.rooms(), 0);
        assert_eq!(
            trial.paths().await,
            ["b", "c", "c/sub", "c/sub/newer", "c/sub/y", "c/x"]
        );
    }
}

#[tokio::test]
async fn one_file_takes_the_place_of_another() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        // As an editor saves a file.
        let old = trial.open("b").await;
        let new = trial.create(".b.tmp").await;
        trial.write(new, 0, "better").await;
        trial.close(new).await.unwrap();
        trial.rename(".b.tmp", "b").await.unwrap();
        assert_eq!(trial.in_place("b").unwrap(), "better");
        assert_eq!(
            (trial.number("b").await, trial.read("b").await.unwrap()),
            (new, "better".into())
        );
        // The old one is still open, and saving it brings nothing back.
        trial.leave(old).await;
        assert_eq!(trial.files.facts(old), Err(Errno::ENOENT));
        assert_eq!(trial.in_place("b").unwrap(), "better");

        let only_new = trial
            .files
            .rename((ROOT, "b"), trial.split("a/x").await, true);
        assert_eq!(only_new.await, Err(Errno::EEXIST));
        assert_eq!(trial.rename("a", "a/sub/new").await, Err(Errno::EINVAL));
        assert_eq!(trial.rename("b", "a").await, Err(Errno::EISDIR));
        assert_eq!(trial.rename("a", "b").await, Err(Errno::ENOTDIR));
        assert_eq!(trial.rename("nothing", "c").await, Err(Errno::ENOENT));
        let made = trial.files.make_folder(ROOT, "empty", 0o755).await.unwrap();
        assert_eq!(trial.rename("empty", "a").await, Err(Errno::ENOTEMPTY));
        trial.rename("a", "empty").await.unwrap();
        assert_eq!(trial.files.facts(made.number), Err(Errno::ENOENT));
        assert_eq!(
            trial.paths().await,
            ["b", "empty", "empty/sub", "empty/sub/y", "empty/x"]
        );
    }
}

#[tokio::test]
async fn what_is_removed_does_not_come_back() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        let (b, new) = (trial.open("b").await, trial.create("new").await);
        trial.write(b, 0, "B").await;
        trial.write(new, 0, "new").await;
        trial.remove("b").await.unwrap();
        trial.remove("new").await.unwrap();
        // Whoever has it open can go on, and nobody else sees it.
        trial.write(new, 3, "er").await;
        assert_eq!(trial.files.read(new, 0, 9).await.unwrap(), b"newer");
        assert_eq!(trial.read("new").await, Err(Errno::ENOENT));
        trial.close(b).await.unwrap();
        trial.close(new).await.unwrap();
        assert_eq!(trial.paths().await, ["a", "a/sub", "a/sub/y", "a/x"]);
        assert!(!trial.at("b").exists() && !trial.at("new").exists());
        assert_eq!(trial.rooms(), 0);
        assert_eq!(trial.files.facts(new), Err(Errno::ENOENT));

        assert_eq!(trial.remove("a").await, Err(Errno::ENOTEMPTY));
        let wrong = trial.files.remove(ROOT, "a", false).await;
        assert_eq!(wrong, Err(Errno::EISDIR));
        let (folder, name) = trial.split("a/x").await;
        let wrong = trial.files.remove(folder, name, true).await;
        assert_eq!(wrong, Err(Errno::ENOTDIR));
        trial.remove("a/sub/y").await.unwrap();
        // Somebody else puts something into it, which the mount does not
        // know. It is not removed with the folder.
        std::fs::write(trial.at("a/sub/theirs"), "theirs").unwrap();
        assert_eq!(trial.remove("a/sub").await, Err(Errno::ENOTEMPTY));
        assert_eq!(trial.read("a/sub/theirs").await.unwrap(), "theirs");
        trial.remove("a/sub/theirs").await.unwrap();
        trial.remove("a/sub").await.unwrap();
        // Somebody else was faster.
        std::fs::remove_file(trial.at("a/x")).unwrap();
        trial.remove("a/x").await.unwrap();
        trial.remove("a").await.unwrap();
        assert_eq!(trial.paths().await, [""; 0]);
    }
}

/// Reading a folder goes on where it was, whatever is removed meanwhile.
#[tokio::test]
async fn a_folder_is_read_while_what_lies_in_it_is_removed() {
    let trial = Trial::new(false).await;
    for at in 0..20 {
        let new = trial.create(&format!("a/sub/{at:02}")).await;
        trial.close(new).await.unwrap();
    }
    let folder = trial.number("a/sub").await;
    let handle = trial.files.open_folder(folder).await.unwrap();
    let mut past = 0;
    loop {
        let mut some = Vec::new();
        let mut take = |at, _, _, name: &str| {
            some.push((at, name.to_owned()));
            some.len() == 3
        };
        trial.files.read_folder(handle, past, &mut take).unwrap();
        let Some((last, _)) = some.last() else {
            break;
        };
        past = *last;
        for (_, name) in some.iter().filter(|(at, _)| *at > 2) {
            trial.files.remove(folder, name, false).await.unwrap();
        }
    }
    trial.files.close_folder(handle);
    let after = trial.files.read_folder(handle, 0, &mut |_, _, _, _| false);
    assert_eq!(after, Err(Errno::EBADF));
    trial.remove("a/sub").await.unwrap();
    assert_eq!(trial.paths().await, ["a", "a/x", "b"]);
}

#[tokio::test]
async fn what_cannot_be_saved_is_not_lost() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        let (new, b) = (trial.create("new").await, trial.open("b").await);
        trial.write(new, 0, "new").await;
        trial.write(b, 0, "B").await;
        // It fails once, whoever closes it is told, and it is tried again.
        *trial.place.refuses.lock().unwrap() = 1;
        assert_eq!(trial.close(new).await, Err(Errno::EIO));
        assert_eq!(trial.in_place("new").unwrap(), "new");
        assert_eq!(trial.place.done(), ["fetch b", "refuse new", "save new"]);
        // It fails again and again. What was there before is there still.
        *trial.place.refuses.lock().unwrap() = 9;
        assert_eq!(trial.close(b).await, Err(Errno::EIO));
        assert_eq!(trial.place.done(), ["refuse b", "refuse b", "aside b"]);
        assert_eq!(trial.read("b").await.unwrap(), "b");
        let other = trial.create("other").await;
        trial.write(other, 0, "other").await;
        assert_eq!(trial.close(other).await, Err(Errno::EIO));
        assert_eq!(trial.rooms(), 2);
        // An empty one is no loss.
        let empty = trial.create("empty").await;
        trial.close(empty).await.unwrap();
        assert_eq!(trial.rooms(), 2);
        assert_eq!(
            trial.paths().await,
            ["a", "a/sub", "a/sub/y", "a/x", "b", "new"]
        );
    }
}

#[tokio::test]
async fn what_others_changed_is_not_written_over_by_mistake() {
    let trial = Trial::new(true).await;
    let b = trial.open("b").await;
    std::fs::write(trial.at("b"), "much longer").unwrap();
    // The system says where to append by the size it was told.
    assert_eq!(trial.files.write(b, 1, b"+").await, Err(Errno::ESTALE));
    assert_eq!(trial.read("b").await.unwrap(), "much longer");
    trial.write(b, 11, "+").await;
    trial.close(b).await.unwrap();
    assert_eq!(trial.in_place("b").unwrap(), "much longer+");
    assert_eq!(trial.rooms(), 0);
}

#[tokio::test]
async fn modes_and_times_are_kept() {
    for far_away in BOTH {
        let trial = Trial::new(far_away).await;
        let mode = |path: &str| {
            let there = std::fs::metadata(trial.at(path)).unwrap();
            there.permissions().mode() & 0o777
        };
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        // `cp -p`: written, given a time and a mode, and closed.
        let new = trial.create("new").await;
        trial.write(new, 0, "new").await;
        trial
            .files
            .record(new, Some(0o750), Some(time))
            .await
            .unwrap();
        trial.close(new).await.unwrap();
        let there = std::fs::metadata(trial.at("new")).unwrap();
        assert_eq!((mode("new"), there.modified().unwrap()), (0o750, time));
        let facts = find(&trial.files, "new").await.unwrap();
        assert_eq!((facts.mode, facts.modified), (0o750, Some(time)));
        // Of a file that nobody has open, and of a folder.
        let b = trial.number("b").await;
        trial.files.record(b, Some(0o600), None).await.unwrap();
        trial.files.record(b, None, Some(time)).await.unwrap();
        let there = std::fs::metadata(trial.at("b")).unwrap();
        assert_eq!((mode("b"), there.modified().unwrap()), (0o600, time));
        let a = trial.number("a").await;
        trial
            .files
            .record(a, Some(0o700), Some(time))
            .await
            .unwrap();
        assert_eq!(
            (mode("a"), find(&trial.files, "a").await.unwrap().mode),
            (0o700, 0o700)
        );
        // A script that is written to can still be run.
        std::fs::set_permissions(trial.at("a/x"), PermissionsExt::from_mode(0o755)).unwrap();
        let x = trial.open("a/x").await;
        trial.files.record(x, Some(0o755), None).await.unwrap();
        trial.write(x, 0, "#").await;
        trial.close(x).await.unwrap();
        assert_eq!(
            (mode("a/x"), trial.in_place("a/x").unwrap()),
            (0o755, "#/x".into())
        );
        let private = trial
            .files
            .make_folder(ROOT, "private", 0o700)
            .await
            .unwrap();
        assert_eq!((private.mode, mode("private")), (0o700, 0o700));
    }
}

#[tokio::test]
async fn a_name_that_mux_would_leave_out_is_refused() {
    let trial = Trial::new(false).await;
    for name in ["a:b", "a\\b", "x.mux-part"] {
        let made = trial.files.create(ROOT, name, 0o644);
        assert_eq!(made, Err(Errno::EINVAL), "{name}");
        let made = trial.files.make_folder(ROOT, name, 0o755).await;
        assert_eq!(made, Err(Errno::EINVAL), "{name}");
        assert_eq!(trial.rename("b", name).await, Err(Errno::EINVAL), "{name}");
    }
    assert_eq!(trial.files.create(ROOT, "b", 0o644), Err(Errno::EEXIST));
    let made = trial.files.make_folder(ROOT, "a", 0o755).await;
    assert_eq!(made, Err(Errno::EEXIST));
    assert_eq!(trial.rooms(), 0);
}

/// What is saved is what the file was at one moment, though others go on
/// writing to it.
#[tokio::test(flavor = "multi_thread")]
async fn no_half_of_a_file_is_saved() {
    for far_away in BOTH {
        let trial = Arc::new(Trial::new(far_away).await);
        let file = trial.create("file").await;
        trial.write(file, 0, &"0".repeat(1 << 16)).await;
        let writes = tokio::spawn({
            let trial = trial.clone();
            async move {
                for round in 1..200 {
                    let digit = char::from(b'0' + round % 10).to_string();
                    trial.write(file, 0, &digit.repeat(1 << 16)).await;
                }
            }
        });
        for _ in 0..40 {
            trial.files.finish(file, Moment::Closed).await.unwrap();
            let saved = trial.in_place("file").unwrap();
            let first = saved.chars().next().unwrap();
            assert_eq!(saved.len(), 1 << 16);
            assert!(saved.chars().all(|digit| digit == first));
        }
        writes.await.unwrap();
        trial.close(file).await.unwrap();
        assert_eq!(trial.in_place("file").unwrap(), "9".repeat(1 << 16));
        assert_eq!(trial.rooms(), 0);
    }
}

/// Opened, written to and closed by many at once, over and over: whatever
/// the order, the last bytes are saved.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_as_another_lets_go_is_saved() {
    for far_away in BOTH {
        let trial = Arc::new(Trial::new(far_away).await);
        let count = 200;
        let rounds = |mine: usize| {
            let trial = trial.clone();
            async move {
                for round in 0..count {
                    let number = trial.open("b").await;
                    let byte = [b'a' + u8::try_from(round % 26).unwrap()];
                    let text = std::str::from_utf8(&byte).unwrap();
                    trial.write(number, mine as u64, text).await;
                    trial.close(number).await.unwrap();
                }
            }
        };
        let rounds = [0, 1, 2].map(|mine| tokio::spawn(rounds(mine)));
        for rounds in rounds {
            rounds.await.unwrap();
        }
        let last = char::from(b'a' + u8::try_from((count - 1) % 26).unwrap());
        assert_eq!(trial.in_place("b").unwrap(), last.to_string().repeat(3));
        assert_eq!(trial.rooms(), 0);
    }
}

#[tokio::test]
async fn what_is_open_when_the_mount_ends_is_put_aside() {
    let trial = Trial::new(true).await;
    let (new, b, x) = (
        trial.create("new").await,
        trial.open("b").await,
        trial.open("a/x").await,
    );
    trial.write(new, 0, "half").await;
    trial.write(b, 0, "half").await;
    trial.files.close(b, true);
    assert!(trial.files.is_written_to());
    trial.files.end_all(true).await;
    // What nobody has open is saved, and what may be half is not.
    assert_eq!(trial.in_place("b").unwrap(), "half");
    assert_eq!(trial.in_place("new"), None);
    assert_eq!(trial.place.done(), ["fetch b", "save b", "aside new"]);
    assert_eq!(trial.rooms(), 1);
    trial.leave(x).await;
}
