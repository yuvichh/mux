//! Files that were moved in the source are moved at the destination.
//!
//! Which files may have been moved is decided in [`crate::mirror`]. Here it is found
//! out whether they hold the same, as far as that is to be had without
//! fetching them, and the files are moved.

use super::{Clearing, Error, Input, Looked, Moves, SourceOfSync, all_of, cut_short, has_chunks};
use crate::artifact::{DigestKind, Entry, FileDigest, Tree};
use crate::engine::{self, inspect};
use crate::mirror::{Plan, Step, pairing};
use crate::place::{Failure, Precision, Source};
use crate::store;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// A destination, as something to compare with.
struct There<'a, S, C> {
    tree: &'a Tree,
    /// How finely it keeps times.
    precision: Precision,
    /// Whether it is on this machine.
    near: bool,
    /// One of its files, to be compared by its digest.
    side: S,
    /// Reads some bytes of one of its files.
    read: C,
}

/// What a source holds as the destination keeps it, and as it says itself.
type Wanted<'a> = (&'a Tree, Option<&'a engine::Plan>);

impl Input<'_> {
    /// Says whether files that were moved in the source are to be moved at the
    /// destination, as they are unless this says otherwise. In an encrypted
    /// place it cannot be found out whether two files hold the same.
    #[must_use]
    pub fn moves(mut self, enabled: bool) -> Self {
        self.moves = if enabled { Moves::There } else { Moves::Not };
        self
    }

    /// Has `plan` move the files that the folder at `destination`, which holds
    /// `was`, has under another path than the source.
    pub(super) async fn recognise_here(
        &self,
        plan: &mut Plan,
        wanted: Wanted<'_>,
        was: &Tree,
        destination: &Path,
    ) -> Result<(), Error> {
        let folder = &store::Folder::whole(Arc::new(was.clone()), destination.to_owned());
        let there = There {
            tree: was,
            precision: Precision::Seconds,
            near: true,
            side: |file| inspect::side_at_hand(folder, was, &[], file),
            read: |file, offset, len| Source::read(folder, file, offset, len),
        };
        self.recognise(plan, wanted, there).await
    }

    /// As [`Self::recognise_here`], of a destination that is not here.
    #[cfg(any(feature = "ssh", feature = "cloud"))]
    pub(super) async fn recognise_there(
        &self,
        plan: &mut Plan,
        wanted: Wanted<'_>,
        was: &Tree,
        to: &super::Destination,
    ) -> Result<(), Error> {
        let there = There {
            tree: was,
            precision: to.precision(),
            near: false,
            side: |file| inspect::Side {
                said: to.said(was, file),
                read: move |kind| to.digest_at_hand(kind, was, file),
            },
            read: |file, offset, len| to.read_chunk(was, file, offset, len),
        };
        self.recognise(plan, wanted, there).await
    }

    async fn recognise<S, F, Said, C, Read>(
        &self,
        plan: &mut Plan,
        (wanted, source_plan): Wanted<'_>,
        there: There<'_, S, C>,
    ) -> Result<(), Error>
    where
        S: Fn(usize) -> inspect::Side<F>,
        F: Fn(DigestKind) -> Said,
        Said: Future<Output = Result<Option<FileDigest>, Failure>>,
        C: Fn(usize, u64, u32) -> Read,
        Read: Future<Output = Result<Vec<u8>, Failure>>,
    {
        if self.moves == Moves::Not {
            return Ok(());
        }
        if let Some(selected) = &self.selected {
            let moved = plan.surely_moved(wanted, there.tree, selected.updates);
            plan.move_instead(&moved);
            return Ok(());
        }
        let mut perhaps = plan.perhaps_moved(wanted, there.tree, there.precision);
        if perhaps.is_empty() {
            return Ok(());
        }
        let pairs = perhaps.iter().enumerate();
        let pairs = pairs.filter_map(|(at, one)| {
            let (new, old) = (&plan.steps[one.added], &plan.steps[one.removed]);
            Some((at, new.source?, old.destination?))
        });
        // One that cannot be read here is not taken for the same. If that
        // matters, it fails again when it is copied or taken away.
        let mut same = Vec::with_capacity(perhaps.len());
        match &self.source {
            SourceOfSync::Places(sources) => {
                let (Some(source), Some(from)) = (sources.first(), source_plan) else {
                    return Ok(());
                };
                let compared = pairs.map(|(at, new, old)| {
                    let ours =
                        inspect::side_at_hand(source.as_ref(), &from.tree, from.known(), new);
                    let same = inspect::same_if_told(ours, (there.side)(old));
                    async move { Ok((at, matches!(same.await, Ok(Some(true))))) }
                });
                all_of(&mut same, compared).await?;
            }
            SourceOfSync::Ticket { found, .. } => {
                let compared = pairs.map(|(at, new, old)| {
                    let is_read = pairing::may_read(there.near, wanted.entries()[new].size());
                    let read = &there.read;
                    let read = move |offset, len| read(old, offset, len);
                    async move {
                        let same =
                            is_read && has_chunks(&found.artifact, new, read).await == Ok(true);
                        Ok((at, same))
                    }
                });
                all_of(&mut same, compared).await?;
            }
        }
        let mut same = same.into_iter();
        perhaps.retain(|_| same.next().is_some_and(|(_, same)| same));
        plan.move_instead(&perhaps);
        Ok(())
    }
}

/// The files that `looked` moves: what the destination has, and where in the
/// source's tree it goes.
fn moved(looked: &Looked) -> impl Iterator<Item = (usize, &Entry, usize, &Entry)> {
    let steps = looked.plan.steps.iter();
    let moves = steps.filter(|planned| planned.step == Step::Move);
    moves.filter_map(|planned| {
        let (old, new) = (planned.destination?, planned.source?);
        let from = looked.was.as_ref()?.entries().get(old)?;
        Some((old, from, new, looked.wanted.entries().get(new)?))
    })
}

/// The folders above `path`, the innermost last.
fn above(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(end, _)| &path[..end])
}

/// Moves files in a folder of this machine, and takes away the folders that
/// nothing is left in for that.
pub(super) async fn move_here(looked: &Looked, clearing: &Clearing) -> Result<(), Error> {
    let Some(was) = &looked.was else {
        return Ok(());
    };
    let mut moves = Vec::new();
    let mut left = BTreeSet::new();
    for (old, from, new, to) in moved(looked) {
        let found = was.metadata(old).and_then(|found| found.modified);
        let mode = looked.wanted.metadata(new).map_or(0o644, |new| new.mode);
        moves.push((
            from.path.clone(),
            to.path.clone(),
            (from.size(), found),
            mode,
        ));
        left.extend(above(&from.path).map(str::to_owned));
    }
    if moves.is_empty() {
        return Ok(());
    }
    let steps = looked.plan.steps.iter();
    let removed: BTreeSet<&str> = steps
        .filter(|planned| planned.step == Step::Remove)
        .filter_map(|planned| Some(was.entries().get(planned.destination?)?.path.as_str()))
        .collect();
    left.retain(|folder| removed.contains(folder.as_str()));

    let root = clearing.root.clone();
    let left: Vec<_> = left.iter().map(|folder| clearing.on_disk(folder)).collect();
    let work = tokio::task::spawn_blocking(move || {
        for (from, to, found, mode) in moves {
            store::move_file(&root, [&from, &to], found, mode).map_err(|source| Error::Change {
                path: root.join(&from),
                source,
            })?;
        }
        // One that something is left in is taken away like any other.
        for folder in left.iter().rev() {
            let _ = std::fs::remove_dir(folder);
        }
        Ok(())
    });
    work.await
        .unwrap_or_else(|stopped| Err(Error::Scan(cut_short(&stopped))))
}

/// Moves files at a remote destination, many at a time. Gives what tells the
/// version of each from another, where the destination says so.
#[cfg(any(feature = "ssh", feature = "cloud"))]
pub(super) async fn move_there(
    to: &super::Destination,
    looked: &Looked,
) -> Result<BTreeMap<String, Vec<u8>>, Error> {
    let mut validators = BTreeMap::new();
    let Some(was) = &looked.was else {
        return Ok(validators);
    };
    if moved(looked).next().is_none() {
        return Ok(validators);
    }
    let entries = was.entries().iter();
    let there: BTreeSet<&str> = entries.map(|entry| entry.path.as_str()).collect();
    // Those that lie in one another are made one after another.
    let mut folders: BTreeMap<usize, BTreeSet<&str>> = BTreeMap::new();
    for (_, _, _, new) in moved(looked) {
        for (depth, folder) in above(&new.path).enumerate() {
            if !there.contains(folder) {
                folders.entry(depth).or_default().insert(folder);
            }
        }
    }
    for folders in folders.into_values() {
        let made = folders.into_iter().map(|folder| to.make_folder(folder));
        inspect::in_order(made, |()| Ok(())).await?;
    }
    let moves = moved(looked).map(|(_, old, _, new)| async move {
        let validator = to.move_file(&old.path, &new.path).await?;
        Ok::<_, Failure>((&new.path, validator))
    });
    let done = inspect::in_order(moves, |(path, validator)| {
        validators.extend(validator.map(|validator| (path.clone(), validator)));
        Ok(())
    });
    done.await?;
    Ok(validators)
}
