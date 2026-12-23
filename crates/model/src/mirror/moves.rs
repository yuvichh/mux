//! Files that the source has under another path than the destination.
//!
//! A plan says of such a file that it is to be added under the one path and
//! removed under the other. Here the two steps are found and made one, which
//! moves the file. What decides who goes with whom is [`pairing`].

use super::pair::Updates;
use super::pairing::{self, Traits};
use super::{Kept, Plan, Step, kept};
use crate::artifact::{EntryKind, FileDigest, Tree};
use crate::place::Precision;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;

/// Two steps of a plan that are about one file, by their places among the
/// steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moved {
    /// The step that adds it.
    pub added: usize,
    /// The step that removes it.
    pub removed: usize,
}

/// A step, and what its file is known by.
type Known = (Traits, usize);

impl Plan {
    /// The files that are to be added and may be ones that are to be removed:
    /// they have the same size, were changed at the same time, and have the
    /// same name if there are such. Whether the two of a pair hold the same
    /// has to be found out before [`Self::move_instead`].
    ///
    /// Of a file that is empty, or whose time is not known, nothing is said.
    pub fn perhaps_moved(
        &self,
        source: &Tree,
        destination: &Tree,
        precision: Precision,
    ) -> Vec<Moved> {
        let of = |tree: &Tree, entry: usize| {
            let size = tree.entries()[entry].size();
            let (seconds, nanos) = kept(tree.metadata(entry)?.modified?, precision);
            (size > 0).then_some(Traits {
                size,
                seconds,
                nanos,
                label: 0,
            })
        };
        let (mut added, mut removed) = self.changing(
            source,
            destination,
            |i| of(source, i),
            |j| of(destination, j),
        );
        if added.is_empty() || removed.is_empty() {
            return Vec::new();
        }

        // First those that have kept their names, then the others.
        let mut names = BTreeMap::new();
        let new = |step: usize| name(source, self.steps[step].source);
        let old = |step: usize| name(destination, self.steps[step].destination);
        for name in removed.iter().map(|(_, step)| old(*step)) {
            let next = names.len() + 1;
            names.entry(name).or_insert(next);
        }
        for (traits, step) in &mut removed {
            traits.label = names.get(old(*step)).copied().unwrap_or(0);
        }
        // Zero is the name of nothing that is removed.
        for (traits, step) in &mut added {
            traits.label = names.get(new(*step)).copied().unwrap_or(0);
        }
        let mut moved = pair_off(&mut added, &mut removed);
        for (traits, _) in added.iter_mut().chain(&mut removed) {
            traits.label = 0;
        }
        moved.extend(pair_off(&mut added, &mut removed));
        self.possible(moved, source, destination)
    }

    /// The files that are to be added and are ones that are to be removed,
    /// by the digests that both are known to have.
    pub fn surely_moved(&self, source: &Tree, destination: &Tree, updates: &Updates) -> Vec<Moved> {
        let mut digests: BTreeMap<FileDigest, usize> = BTreeMap::new();
        for digest in updates.remove.values() {
            let next = digests.len();
            digests.entry(*digest).or_insert(next);
        }
        let of = |tree: &Tree, entry: usize, files: &super::pair::Files| {
            let entry = &tree.entries()[entry];
            Some(Traits {
                size: entry.size(),
                seconds: 0,
                nanos: 0,
                label: *digests.get(files.get(&entry.path)?)?,
            })
        };
        let (mut added, mut removed) = self.changing(
            source,
            destination,
            |i| of(source, i, &updates.files),
            |j| of(destination, j, &updates.remove),
        );
        let moved = pair_off(&mut added, &mut removed);
        self.possible(moved, source, destination)
    }

    /// Moves files, instead of adding them under the one path and removing
    /// them under the other.
    pub fn move_instead(&mut self, moved: &[Moved]) {
        let mut gone = BTreeSet::new();
        for one in moved {
            let from = self.steps[one.removed].destination;
            let step = &mut self.steps[one.added];
            step.step = Step::Move;
            step.destination = from;
            gone.insert(one.removed);
        }
        let mut at = 0;
        self.steps.retain(|_| {
            let stays = !gone.contains(&at);
            at += 1;
            stays
        });
    }

    /// The files that are to be added and those that are to be removed, with
    /// what is known of them. Left out is one of which nothing is known, one
    /// that shares its bytes with another name, and one that would go where
    /// something else has to be taken away first.
    fn changing(
        &self,
        source: &Tree,
        destination: &Tree,
        ours: impl Fn(usize) -> Option<Traits>,
        theirs: impl Fn(usize) -> Option<Traits>,
    ) -> (Vec<Known>, Vec<Known>) {
        let (of_ours, of_theirs) = (linked(source), linked(destination));
        let is_file = |tree: &Tree, entry: usize| tree.entries()[entry].is_file();
        let (mut added, mut removed) = (Vec::new(), Vec::new());
        let mut blocked = BTreeSet::new();
        for (at, planned) in self.steps.iter().enumerate() {
            match (planned.step, planned.source, planned.destination) {
                (Step::Replace, Some(i), Some(_))
                    if source.entries()[i].kind == EntryKind::Directory =>
                {
                    blocked.insert(source.entries()[i].path.as_str());
                }
                (Step::Add, Some(i), None) if is_file(source, i) && !of_ours.contains(&i) => {
                    let path = source.entries()[i].path.as_str();
                    let mut above = path.match_indices('/').map(|(end, _)| &path[..end]);
                    if !blocked.contains("") && !above.any(|folder| blocked.contains(folder)) {
                        added.extend(ours(i).map(|traits| (traits, at)));
                    }
                }
                (Step::Remove, None, Some(j))
                    if is_file(destination, j) && !of_theirs.contains(&j) =>
                {
                    removed.extend(theirs(j).map(|traits| (traits, at)));
                }
                _ => {}
            }
        }
        (added, removed)
    }

    /// Those of `moved` that can be moved. What else is recorded of the two
    /// has to be the same. And where `a` and `A` are one name, nothing may be
    /// there under the other letters, unless it is the file itself.
    fn possible(&self, moved: Vec<Moved>, source: &Tree, destination: &Tree) -> Vec<Moved> {
        if moved.is_empty() {
            return moved;
        }
        let entries = |one: &Moved| {
            let (added, removed) = (&self.steps[one.added], &self.steps[one.removed]);
            added.source.zip(removed.destination)
        };
        let new = |one: &Moved| entries(one).map(|(i, _)| source.entries()[i].path.to_lowercase());
        let wanted: BTreeSet<String> = moved.iter().filter_map(new).collect();
        let mut there: BTreeMap<String, usize> = BTreeMap::new();
        for (j, entry) in destination.entries().iter().enumerate() {
            let path = entry.path.to_lowercase();
            if wanted.contains(&path) {
                there.insert(path, j);
            }
        }
        let kept = Kept::by(source, destination);
        let is_possible = |one: &Moved| {
            entries(one).is_some_and(|(i, j)| {
                kept.as_ref().is_none_or(|kept| kept.is_same(i, j))
                    && new(one).is_some_and(|path| there.get(&path).is_none_or(|&it| it == j))
            })
        };
        moved.into_iter().filter(is_possible).collect()
    }
}

/// Pairs off steps whose files are known by the same, and takes them out of
/// the two lists.
fn pair_off(added: &mut Vec<Known>, removed: &mut Vec<Known>) -> Vec<Moved> {
    added.sort_unstable();
    removed.sort_unstable();
    let traits = |all: &[Known]| all.iter().map(|(traits, _)| *traits).collect::<Vec<_>>();
    let pairs = pairing::pair_off(&traits(added), &traits(removed));
    let moved = pairs.iter().map(|&(new, old)| Moved {
        added: added[new].1,
        removed: removed[old].1,
    });
    let moved: Vec<_> = moved.collect();
    let (new, old): (BTreeSet<_>, BTreeSet<_>) = pairs.into_iter().unzip();
    for (all, gone) in [(added, new), (removed, old)] {
        let mut at = 0;
        all.retain(|_| {
            let stays = !gone.contains(&at);
            at += 1;
            stays
        });
    }
    moved
}

/// The files that share their bytes with another name of the tree.
fn linked(tree: &Tree) -> BTreeSet<usize> {
    let links = tree.hard_links().iter();
    links
        .flat_map(|link| [link.alias as usize, link.target as usize])
        .collect()
}

/// The last part of the path of an entry.
fn name(tree: &Tree, entry: Option<usize>) -> &str {
    let path = entry.map_or("", |entry| tree.entries()[entry].path.as_str());
    path.rsplit('/').next().unwrap_or(path)
}
