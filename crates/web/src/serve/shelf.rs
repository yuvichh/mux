//! What is shown at the moment, and how it is kept up to date.

use super::{Lister, Shown};
use model::artifact::{Entry, EntryKind};
use model::listing::nested::{Leads, Nested};
use model::place::{Failure, Foreknown, Source};
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

/// How long a listing is taken to be right at the least.
const LASTS: Duration = Duration::from_secs(1);

/// How many times as long as it took to make a listing lasts, so that a
/// large place, or one that is far away, is not listed all the time.
const WORTH: u32 = 10;

/// A listing that takes less than this is waited for when it is made again.
/// Where it takes longer, requests are answered from the one there is.
const QUICK: Duration = Duration::from_millis(250);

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
    /// How many times the place has been listed, or could not be.
    turn: u64,
    at: Instant,
    took: Duration,
    failing: bool,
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
            turn: 0,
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
        if now.at.elapsed() < LASTS.max(now.took * WORTH) {
            return now.listing;
        }
        let this = self.clone();
        let listed = tokio::spawn(async move { this.list_after(now.turn).await });
        if now.took < QUICK {
            // Should it take longer this time, it goes on by itself.
            let _ = tokio::time::timeout(QUICK * 4, listed).await;
        }
        self.now().listing
    }

    /// Lists the place again, for a request that found it changed.
    pub(super) async fn again(self: &Arc<Self>) -> Arc<Listing> {
        let turn = self.now().turn;
        let this = self.clone();
        // It goes on if the client hangs up, for whoever else waits for it.
        let _ = tokio::spawn(async move { this.list_after(turn).await }).await;
        self.now().listing
    }

    /// Lists the place, unless that has been done since `turn`.
    async fn list_after(&self, turn: u64) {
        let _one_at_a_time = self.listing.lock().await;
        let mut next = self.now();
        if next.turn != turn {
            return;
        }
        let begun = Instant::now();
        let listed = (self.list)().await.and_then(Listing::of);
        next.failing = match listed {
            Ok(listing) => {
                next.listing = Arc::new(listing);
                false
            }
            Err(failure) => {
                if !next.failing {
                    tracing::warn!("the place cannot be listed again: {failure}");
                }
                true
            }
        };
        next.turn += 1;
        next.at = Instant::now();
        next.took = begun.elapsed();
        *self.now.write().unwrap_or_else(PoisonError::into_inner) = next;
    }
}

/// A place as it was when it was listed.
#[derive(Debug)]
pub(super) struct Listing {
    pub(super) nested: Nested,
    pub(super) source: Arc<dyn Source>,
    known: Vec<Foreknown>,
}

/// What an address leads to, by its place in the listing.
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
            source: shown.source,
            known: shown.known,
        })
    }

    pub(super) fn entry(&self, entry: usize) -> Option<&Entry> {
        self.nested.tree().entries().get(entry)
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
