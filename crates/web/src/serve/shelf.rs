//! What is shown at the moment, and how it is kept up to date.

use super::Lister;
use model::artifact::{Entry, EntryKind, EntryMetadata, MIN_CHUNK_SIZE, Timestamp, Tree};
use model::fresh::{self, Fresh};
use model::keeper::Shown;
use model::listing::blocks::Blocks;
use model::listing::nested::{Leads, Nested};
use model::place::{Failure, Foreknown, Source};
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long somebody waits at the most for a place to be listed again. After
/// that they are shown what there was.
const PATIENCE: Duration = Duration::from_secs(1);

/// A listing that takes less than this many milliseconds is always waited
/// for. There is one for all that is shown, so that is not often.
const QUICK: u64 = 250;

/// The page that stands for the folder it is in.
const OWN_PAGE: &str = "index.html";

/// What is shown at the moment.
pub(super) struct Shelf {
    list: Lister,
    now: RwLock<Now>,
    /// Held while the place is listed, which is done once at a time.
    listing: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
struct Now {
    listing: Arc<Listing>,
    /// How many times it was begun to list the place.
    begun: u64,
    /// How many times it has been listed, or could not be.
    turn: u64,
    /// What was changed since it was last begun, if that goes on.
    changes: Vec<Change>,
    at: Instant,
    took: Duration,
    failing: bool,
}

/// Something that was changed in the place.
#[derive(Clone, Debug)]
pub(super) enum Change {
    /// Nothing is at this path any more.
    Cut(String),
    /// This is there now.
    Put(String, Shown),
    /// A folder is there now, with nothing in it.
    Made(String),
}

impl fmt::Debug for Shelf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Shelf")
    }
}

impl Shelf {
    pub(super) fn new(shown: Shown, list: Lister) -> Result<Arc<Self>, Failure> {
        let now = Now {
            listing: Arc::new(Listing::of(shown)?),
            begun: 0,
            turn: 0,
            changes: Vec::new(),
            at: Instant::now(),
            // Not known yet. It is found out when the place is listed again.
            took: Duration::ZERO,
            failing: false,
        };
        Ok(Arc::new(Self {
            list,
            now: RwLock::new(now),
            listing: tokio::sync::Mutex::default(),
        }))
    }

    fn now(&self) -> Now {
        let now = self.now.read().unwrap_or_else(PoisonError::into_inner);
        now.clone()
    }

    /// What to answer from. The place is listed again if the listing there
    /// is has grown old.
    pub(super) async fn current(self: &Arc<Self>) -> Arc<Listing> {
        let now = self.now();
        let whole = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        let fresh = fresh::look(whole(now.at.elapsed()), whole(now.took), QUICK);
        if fresh == Fresh::Right {
            return now.listing;
        }
        let this = self.clone();
        let listed = tokio::spawn(async move { this.list_for(now.turn + 1).await });
        if fresh == Fresh::Again {
            // Should it take longer this time, it goes on by itself.
            let _ = tokio::time::timeout(PATIENCE, listed).await;
        }
        self.now().listing
    }

    /// Lists the place again, for a request that found it changed. That may
    /// not be in a listing which is being made already.
    pub(super) async fn again(self: &Arc<Self>) -> Arc<Listing> {
        let next = self.now().begun + 1;
        let this = self.clone();
        // It goes on if the client hangs up, for whoever else waits for it.
        let _ = tokio::spawn(async move { this.list_for(next).await }).await;
        self.now().listing
    }

    /// Lists the place, unless that has been done `turn` times by now.
    async fn list_for(&self, turn: u64) {
        let _one_at_a_time = self.listing.lock().await;
        {
            let mut now = self.now.write().unwrap_or_else(PoisonError::into_inner);
            if now.turn >= turn {
                return;
            }
            now.begun += 1;
            now.changes.clear();
        }
        let begun = Instant::now();
        let listed = (self.list)().await.and_then(Listing::of);
        let mut now = self.now.write().unwrap_or_else(PoisonError::into_inner);
        now.failing = match listed {
            Ok(mut listing) => {
                // What was changed meanwhile may not be in what was listed.
                for change in std::mem::take(&mut now.changes) {
                    listing.keep_up(change);
                }
                now.listing = Arc::new(listing);
                false
            }
            Err(failure) => {
                if !now.failing {
                    tracing::warn!("the place cannot be listed again: {failure}");
                }
                true
            }
        };
        now.turn = now.begun;
        now.at = Instant::now();
        now.took = begun.elapsed();
    }

    /// Keeps the listing up with what was changed in the place.
    pub(super) fn change(&self, change: Change) {
        let mut now = self.now.write().unwrap_or_else(PoisonError::into_inner);
        if now.begun > now.turn {
            now.changes.push(change.clone());
        }
        Arc::make_mut(&mut now.listing).keep_up(change);
    }
}

/// A place as it was when it was listed, and as it was changed since. A copy
/// shares with the one it is of whatever is the same in both.
#[derive(Debug, Clone)]
pub(super) struct Listing {
    pub(super) nested: Nested,
    /// Where the bytes come from: of the entries from this number on, from
    /// this source, which counts them from zero.
    sources: Blocks<(usize, Arc<dyn Source>)>,
    known: Blocks<Foreknown>,
}

/// Where something would change.
#[derive(Debug, Clone)]
pub(super) struct Target {
    /// Its path in the place, with every link on the way followed, but not
    /// one that it is itself.
    pub(super) path: String,
    /// What is there: a link is itself.
    pub(super) own: Option<usize>,
    /// What is there, or what a link there leads to.
    pub(super) found: Option<Found>,
}

/// What an address leads to, by its number in the listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Found {
    File(usize),
    Folder(usize),
}

/// One thing in a folder.
#[derive(Debug, Clone, Copy)]
pub(super) struct Item<'a> {
    pub(super) name: &'a str,
    /// What it is, or what it leads to if it is a link.
    pub(super) found: Found,
    pub(super) is_link: bool,
}

impl Listing {
    fn of(shown: Shown) -> Result<Self, Failure> {
        let nested = Nested::of(shown.tree).ok_or_else(|| {
            Failure::Corrupt("the place lists something in a folder that it does not list".into())
        })?;
        Ok(Self {
            nested,
            sources: [(0, shown.source)].into_iter().collect(),
            known: shown.known.into_iter().collect(),
        })
    }

    pub(super) fn entry(&self, entry: usize) -> Option<&Entry> {
        self.nested.entry(entry)
    }

    /// The source of the bytes of `entry`, and which of its files it is.
    pub(super) fn source(&self, entry: usize) -> Option<(&Arc<dyn Source>, usize)> {
        let (first, source) = self.sources.last_that_is(|(first, _)| *first <= entry)?;
        Some((source, entry - first))
    }

    /// The entry at `path`, whose names are those of the entries on the way:
    /// no link is followed.
    pub(super) fn own(&self, path: &str) -> Option<usize> {
        let mut names = path.split('/').filter(|name| !name.is_empty());
        names.try_fold(0, |folder, name| self.nested.child(folder, name))
    }

    fn keep_up(&mut self, change: Change) {
        match change {
            Change::Cut(path) => self.cut(&path),
            Change::Put(path, shown) => self.put(&path, shown),
            Change::Made(path) => self.put_folder(&path),
        }
    }

    /// Takes out what was at `path`, and is not any more.
    fn cut(&mut self, path: &str) {
        if let Some(entry) = self.own(path) {
            self.nested.cut(entry);
        }
    }

    /// Puts in what is now at `path`. Nothing is done if the folder it lies
    /// in is not listed: it is found when the place is listed again.
    fn put(&mut self, path: &str, shown: Shown) {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let Some(folder) = self.own(folder) else {
            return;
        };
        if let Some(first) = self.nested.put(folder, name, shown.tree) {
            self.know_up_to(first);
            self.known.extend(shown.known);
            self.sources.push((first, shown.source));
        }
    }

    /// Puts in the folder that was made at `path`. Nothing is in it.
    fn put_folder(&mut self, path: &str) {
        let made = SystemTime::now().duration_since(UNIX_EPOCH).ok();
        let modified = made.and_then(|since| {
            Some(Timestamp {
                seconds: since.as_secs().try_into().ok()?,
                nanos: since.subsec_nanos(),
            })
        });
        let root = Entry {
            path: String::new(),
            kind: EntryKind::Directory,
        };
        let metadata = EntryMetadata {
            mode: 0o755,
            modified,
        };
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        if let Ok(tree) = Tree::new(name, MIN_CHUNK_SIZE, vec![(root, metadata)])
            && let Some(folder) = self.own(folder)
            // It has no bytes that a source would have to be known for.
            && let Some(first) = self.nested.put(folder, name, Arc::new(tree))
        {
            self.know_up_to(first + 1);
        }
    }

    /// Nothing is known of what came in before `entry` and said nothing.
    fn know_up_to(&mut self, entry: usize) {
        while self.known.len() < entry {
            self.known.push(Foreknown::default());
        }
    }

    /// What a client that wants to change something means by `path`. `None`
    /// where there is no folder to put it in.
    pub(super) fn target(&self, path: &str) -> Option<Target> {
        if self.only_file().is_some() {
            return None;
        }
        let (holder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let Some(Found::Folder(folder)) = self.find(holder) else {
            return None;
        };
        if name.is_empty() {
            return Some(Target {
                path: String::new(),
                own: Some(0),
                found: Some(Found::Folder(0)),
            });
        }
        let mut real = self.entry(folder)?.path.clone();
        if !real.is_empty() {
            real.push('/');
        }
        real.push_str(name);
        Some(Target {
            path: real,
            own: self.nested.child(folder, name),
            found: self.led(folder, name),
        })
    }

    pub(super) fn known(&self, entry: usize) -> Option<&Foreknown> {
        self.known.get(entry)
    }

    /// The one file that is served, if it is not a folder. It is shown as
    /// a folder with the file in it, for an address with nothing after the
    /// host has no name to save a file under.
    fn only_file(&self) -> Option<&str> {
        let tree = self.nested.tree();
        tree.is_file().then(|| tree.name())
    }

    /// What `path` leads to, with every link on the way followed.
    pub(super) fn find(&self, path: &str) -> Option<Found> {
        if let Some(name) = self.only_file() {
            return match path {
                "" => Some(Found::Folder(0)),
                _ => (path == name).then_some(Found::File(0)),
            };
        }
        self.led(0, path)
    }

    fn led(&self, folder: usize, path: &str) -> Option<Found> {
        let Leads::To(entry) = self.nested.walk(folder, path) else {
            return None;
        };
        Some(if self.entry(entry)?.is_file() {
            Found::File(entry)
        } else {
            Found::Folder(entry)
        })
    }

    /// The page that `folder` has of its own.
    pub(super) fn own_page(&self, folder: usize) -> Option<usize> {
        if self.only_file().is_some() {
            return None;
        }
        match self.led(folder, OWN_PAGE)? {
            Found::File(entry) => Some(entry),
            Found::Folder(_) => None,
        }
    }

    /// What is in `folder`, by name. A link that leads nowhere is left out.
    pub(super) fn items(&self, folder: usize) -> Vec<Item<'_>> {
        if let Some(name) = self.only_file() {
            return vec![Item {
                name,
                found: Found::File(0),
                is_link: false,
            }];
        }
        let children = self.nested.children(folder).iter();
        let items = children.filter_map(|&child| {
            let (found, is_link) = match &self.entry(child)?.kind {
                EntryKind::File { .. } => (Found::File(child), false),
                EntryKind::Directory => (Found::Folder(child), false),
                EntryKind::Symlink { target } => (self.led(folder, target)?, true),
            };
            Some(Item {
                name: self.nested.name(child),
                found,
                is_link,
            })
        });
        items.collect()
    }
}
