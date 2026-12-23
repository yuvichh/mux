//! Looks into the folders of a mount, each when somebody wants to see what
//! lies in it.
//!
//! When that is done again is decided in [`model::fresh`]. Whoever goes
//! through a whole place would wait for one folder after the other, so the
//! ones they come to next are looked into ahead of them.

use super::files::{Done, Files, Held, Now, hold, stays, told};
use fuser::Errno;
use model::artifact::{Entry, EntryKind, EntryMetadata, MIN_CHUNK_SIZE, Tree};
use model::fresh::{self, Fresh};
use model::keeper::Inside;
use model::listing::FOLDER_MODE;
use model::listing::nested::Nested;
use model::listing::numbered::{Fates, Numbering, ROOT};
use model::place::Failure;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

/// How long something that was put into the place through the mount is shown
/// even if it is not found there. Not every store lists at once what it was
/// given.
const SETTLES: Duration = Duration::from_secs(10);

/// How many folders are looked into ahead of whoever goes through a place.
/// It takes them a while to come to the last of these.
const AHEAD: usize = 64;

/// And how many more with each folder they have come to.
const MORE: usize = 4;

/// Among how many entries the next folders are looked for.
const AMONG: usize = 1 << 14;

/// How long whoever wants to see a folder waits at any time, in milliseconds,
/// for it to be looked into again. There are many folders, and to wait for
/// each of them takes long however quick it is.
const PATIENCE: u64 = 0;

/// How many of those that are shown meanwhile are looked into again at a
/// time.
pub(super) const RENEWED: usize = 16;

/// A folder that takes less than this is not looked into ahead of anybody.
const NO_TIME: Duration = Duration::from_millis(1);

/// How many can go through a place at once, each with folders that are
/// looked into ahead of them.
const WALKS: usize = 4;

/// What came of looking into a folder, for all who waited for it.
type Looked = Arc<OnceCell<Result<(), Failure>>>;

/// What is known of a folder besides what lies in it.
#[derive(Default)]
pub(super) struct Look {
    /// When it was looked into, and how long that took.
    last: Option<(Instant, Duration)>,
    /// It is looked into right now.
    going_on: Option<Looked>,
    /// The last time it could not be looked into again.
    fails: bool,
    /// How many times something in it was changed through the mount.
    changes: u64,
    /// All that lay in it was removed through the mount. A bucket does not
    /// know of it any more, and it is shown until it is removed itself.
    emptied: bool,
}

/// Somebody who goes from one folder to the next.
pub(super) struct Walk {
    /// The folder they came to last.
    at: usize,
    /// How many they have come to before.
    steps: usize,
}

impl Look {
    /// Of a folder that was just made, or looked into by somebody else.
    pub(super) fn is_known() -> Self {
        Self {
            last: Some((Instant::now(), Duration::ZERO)),
            ..Self::default()
        }
    }

    /// Makes believe that it was looked into long ago if it was, and that
    /// this `took` so many milliseconds.
    #[cfg(test)]
    pub(super) fn grow_old(&mut self, took: u64) {
        let long_ago = Instant::now().checked_sub(Duration::from_secs(5));
        let took = Duration::from_millis(took);
        self.last = self.last.and(long_ago).map(|at| (at, took));
    }

    #[cfg(test)]
    pub(super) fn is_going_on(&self) -> bool {
        self.going_on.is_some()
    }

    /// Nothing is known of what lies in it any more.
    pub(super) fn is_lost(&mut self) {
        self.last = None;
        self.changes += 1;
    }

    fn fresh(&self) -> Option<Fresh> {
        let (at, took) = self.last?;
        let whole = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        Some(fresh::look(whole(at.elapsed()), whole(took), PATIENCE))
    }

    /// Whether it is of use to look into it ahead of somebody: for the first
    /// time, or also `again`. What failed is left to whoever wants to know.
    fn is_due(&self, again: bool) -> bool {
        let is_old = || again && self.fresh() == Some(Fresh::Again);
        self.going_on.is_none() && !self.fails && (self.last.is_none() || is_old())
    }
}

/// Whether something is shown even if it is not found in the place.
fn is_shown(held: &Held) -> bool {
    held.draft.is_some() || is_ours(held)
}

/// Whether it is there because it was put there through the mount.
fn is_ours(held: &Held) -> bool {
    held.look.emptied || held.put.is_some_and(|at| at.elapsed() < SETTLES)
}

/// A folder with nothing in it.
fn nothing() -> Option<Nested> {
    let root = Entry {
        path: String::new(),
        kind: EntryKind::Directory,
    };
    let metadata = EntryMetadata {
        mode: FOLDER_MODE,
        modified: None,
    };
    let tree = Tree::new("nothing", MIN_CHUNK_SIZE, vec![(root, metadata)]);
    Nested::of(Arc::new(tree.ok()?))
}

impl Files {
    /// Sees to it that what lies in `folder` is known, and not too old.
    pub(super) async fn up_to_date(self: &Arc<Self>, folder: usize) -> Done<()> {
        let Some((looked, waits)) = self.due(folder) else {
            return Ok(());
        };
        if waits {
            return self.wait_for(folder, &looked).await;
        }
        let files = self.clone();
        tokio::spawn(async move {
            // Whoever goes through a whole place comes to all of its folders
            // at once.
            let _one_of_a_few = files.renewed.acquire().await;
            files.look_into(folder, &looked).await;
        });
        Ok(())
    }

    /// Looks into `folder` now, whatever is known of it: something in it is
    /// not what it was said to be.
    pub(super) async fn look_anew(self: &Arc<Self>, folder: usize) -> Done<()> {
        // It may have been looked into before that something was changed.
        let before = {
            let mut now = self.now();
            let entry = now.all.get_mut(folder).ok_or(Errno::ENOENT)?;
            entry.held.look.going_on.clone()
        };
        if let Some(before) = before {
            self.look_into(folder, &before).await;
        }
        let looked = {
            let mut now = self.now();
            let entry = now.all.get_mut(folder).ok_or(Errno::ENOENT)?;
            let going_on = &mut entry.held.look.going_on;
            going_on.get_or_insert_with(Looked::default).clone()
        };
        self.wait_for(folder, &looked).await
    }

    async fn wait_for(self: &Arc<Self>, folder: usize, looked: &Looked) -> Done<()> {
        let Err(failure) = self.look_into(folder, looked).await else {
            return Ok(());
        };
        if let Failure::Absent(_) | Failure::Changed(_) = failure {
            return Err(Errno::ENOENT);
        }
        let path = self.now().all.path(folder).unwrap_or_default();
        Err(told("look into", &path, failure))
    }

    /// Waits until `folder` was looked into, by whoever does it.
    async fn look_into<'a>(
        self: &Arc<Self>,
        folder: usize,
        looked: &'a Looked,
    ) -> &'a Result<(), Failure> {
        looked.get_or_init(|| self.list(folder)).await
    }

    /// What `folder` is looked into with, if that is to be done, and whether
    /// it is to be waited for. `None` if it is right as it is.
    fn due(&self, folder: usize) -> Option<(Looked, bool)> {
        self.looker.as_ref()?;
        let mut now = self.now();
        let entry = now.all.get_mut(folder)?;
        let is_there = folder == ROOT || entry.folder().is_some();
        if !is_there || entry.kind != EntryKind::Directory {
            return None;
        }
        let look = &mut entry.held.look;
        let waits = match look.fresh() {
            None => true,
            Some(Fresh::Right) => return None,
            // It may take long to fail again.
            Some(Fresh::Again) => !look.fails,
            Some(Fresh::Meanwhile) => false,
        };
        if !waits && look.going_on.is_some() {
            return None;
        }
        let looked = look.going_on.get_or_insert_with(Looked::default);
        Some((looked.clone(), waits))
    }

    async fn list(&self, folder: usize) -> Result<(), Failure> {
        let gone = || Failure::Absent("the folder is not there any more".into());
        let Some(looker) = &self.looker else {
            return Ok(());
        };
        let found = loop {
            let (path, changes) = {
                let now = self.now();
                let changes = now.all.get(folder).map(|it| it.held.look.changes);
                match now.all.path(folder).zip(changes) {
                    Some(before) => before,
                    None => break Err(gone()),
                }
            };
            let begun = Instant::now();
            let found = looker.look_into(&path).await.and_then(|inside| {
                let nested = Nested::of(inside.shown.tree.clone());
                let nested = nested.ok_or_else(|| {
                    Failure::Corrupt("something is in a folder that is not listed".into())
                })?;
                Ok((nested, inside))
            });
            let mut now = self.now();
            if now.all.path(folder).is_some_and(|now| now != path) {
                // It was moved, and what was found is where it was before.
                continue;
            }
            break self.show(&mut now, folder, found, changes, begun);
        };
        if let Some(entry) = self.now().all.get_mut(folder) {
            entry.held.look.going_on = None;
        }
        found
    }

    /// Shows what was `found` in `folder`. When it was begun to look there,
    /// so many `changes` had been made in it.
    fn show(
        &self,
        now: &mut Now,
        folder: usize,
        found: Result<(Nested, Inside), Failure>,
        changes: u64,
        begun: Instant,
    ) -> Result<(), Failure> {
        let manner = self.manner;
        // What is done to something in it has perhaps only half come about.
        // Of a draft the place knows nothing before it is saved.
        let is_half_done = now.busy.iter().any(|&busy| {
            let entry = now.all.get(busy);
            entry.is_some_and(|it| it.folder() == Some(folder) && it.held.draft.is_none())
        });
        let above = now.all.get(folder).and_then(Numbering::folder);
        let Some(entry) = now.all.get_mut(folder) else {
            return Err(Failure::Absent("the folder was removed".into()));
        };
        let stays_there = is_ours(&entry.held) || folder == ROOT && !manner.has_folders;
        let look = &mut entry.held.look;
        let was_known = look.last.is_some();
        let last = (begun, begun.elapsed());
        let failure = match found {
            Ok((nested, inside)) => {
                (look.last, look.fails, look.emptied) = (Some(last), false, false);
                let is_right = look.changes == changes && !is_half_done;
                if is_right || !was_known {
                    let fates = Fates {
                        // What was removed meanwhile may be shown once more
                        // then, and what was put there is not lost.
                        shown: &|held| !is_right || is_shown(held),
                        stays: &stays,
                        parts: &|held, is_longer| {
                            let has_begun = held.ahead.as_ref().is_some_and(|it| it.has_begun());
                            let is_written_to = held.draft.is_some() || held.writes > 0;
                            has_begun && !is_written_to && !(manner.in_place && is_longer)
                        },
                    };
                    let (it, mut hold) = (inside.folder, hold(&inside.shown.source));
                    now.all.fill(folder, (&nested, it), &mut hold, &fates);
                    // Of every other folder that is told by the one above.
                    if folder == ROOT
                        && let Some((root, recorded)) =
                            now.all.get_mut(ROOT).zip(nested.metadata(it))
                    {
                        root.metadata = recorded;
                    }
                }
                return Ok(());
            }
            Err(failure) => failure,
        };
        let failed_before = std::mem::replace(&mut look.fails, true);
        let is_gone = matches!(failure, Failure::Absent(_) | Failure::Changed(_));
        if matches!(failure, Failure::Absent(_)) && stays_there {
            (look.last, look.fails) = (Some(last), false);
            let is_right = look.changes == changes && !is_half_done;
            if let Some(nothing) = nothing().filter(|_| is_right) {
                let fates = Fates {
                    shown: &is_shown,
                    stays: &stays,
                    parts: &|_, _| false,
                };
                let mut hold = |_: &mut Held, _, _| {};
                now.all.fill(folder, (&nothing, ROOT), &mut hold, &fates);
            }
            Ok(())
        } else if let Some(above) = above.filter(|_| is_gone) {
            // Whoever comes this way again sees that it is gone.
            look.last = None;
            if let Some(above) = now.all.get_mut(above) {
                above.held.look.last = None;
            }
            Err(failure)
        } else if let Some((at, _)) = &mut look.last {
            *at = Instant::now();
            if !failed_before {
                let path = now.all.path(folder).unwrap_or_default();
                tracing::warn!("cannot look into /{path} again: {failure}");
            }
            Ok(())
        } else {
            Err(failure)
        }
    }

    /// Notes that something in `folder` was changed through the mount. What
    /// was found in it before is not what is there now.
    pub(super) fn touch(&self, now: &mut Now, folder: usize) {
        let has_folders = self.manner.has_folders;
        if let Some(entry) = now.all.get_mut(folder) {
            let is_empty = entry.children().is_empty();
            let look = &mut entry.held.look;
            look.changes += 1;
            look.emptied |= is_empty && !has_folders;
        }
    }

    /// Notes that somebody has come to `folder`, and looks into the ones that
    /// they come to next.
    pub(super) fn walk(self: &Arc<Self>, folder: usize) {
        if self.looker.is_none() {
            return;
        }
        let mut now = self.now();
        let Some(entry) = now.all.get(folder) else {
            return;
        };
        let above = entry.folder();
        let took = entry.held.look.last.map(|(_, took)| took);
        let before = now.walks.iter().position(|walk| {
            // It lies in the last one, or in one that they are going through.
            above.is_some_and(|above| now.all.is_within(walk.at, above))
        });
        let steps = before.map_or(0, |at| now.walks.remove(at).steps + 1);
        if now.walks.len() == WALKS {
            now.walks.remove(0);
        }
        now.walks.push(Walk { at: folder, steps });
        if took.is_some_and(|took| took >= NO_TIME) {
            self.go_ahead(&mut now, true);
        }
    }

    /// Looks into the folders that whoever has moved last comes to next, or
    /// only into those that nobody has looked into before.
    fn go_ahead(self: &Arc<Self>, now: &mut Now, again: bool) {
        let Some(walk) = now.walks.last() else {
            return;
        };
        let most = AHEAD.min(walk.steps * MORE);
        if now.ahead * 2 >= most.max(1) {
            return;
        }
        for folder in now.all.after(walk.at, most, AMONG, &|_| true) {
            let Some(entry) = now.all.get_mut(folder) else {
                continue;
            };
            let look = &mut entry.held.look;
            if !look.is_due(again) {
                continue;
            }
            let looked = look.going_on.insert(Looked::default()).clone();
            now.ahead += 1;
            let files = self.clone();
            tokio::spawn(async move {
                files.look_into(folder, &looked).await;
                let mut now = files.now();
                now.ahead -= 1;
                files.go_ahead(&mut now, false);
            });
        }
    }
}
