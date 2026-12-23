//! Making a destination hold what a source holds.
//!
//! [`plan`] goes through two trees side by side. For each path it finds
//! what each tree has there, and asks [`step::decide`] what to do about
//! it. The decision is proven in Lean. This pairing is not: it is checked
//! by tests against a plain model. The decision is the part where a
//! mistake loses data, so it is kept free of paths, sizes and times.
//!
//! Nothing here touches a disk. A plan is carried out elsewhere.

mod moves;
pub mod pair;
pub mod pairing;
pub mod reconcile;
pub mod step;

pub use moves::Moved;
pub use step::{Kind, Pair, Step};

use crate::artifact::path::precedes;
use crate::artifact::{Acls, Attributes, Entry, EntryKind, EntryMetadata, Owners, Timestamp, Tree};
use crate::place::Precision;
use alloc::borrow::ToOwned;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;

/// How file content equality is decided between a source and a destination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Match {
    /// Same size and modification time (default, as in rsync and rclone).
    #[default]
    SizeAndTime,
    /// Same byte length only, ignoring modification times.
    SizeOnly,
    /// Same SHA-256 content digest.
    Checksum,
}

/// Comparison rules for planning a copy or one-way sync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Compare {
    /// How to test whether an existing destination file already matches.
    pub method: Match,
    /// Skip files where the destination is strictly newer than the source.
    pub update: bool,
    /// Skip files that already exist at the destination.
    pub ignore_existing: bool,
}

impl Compare {
    /// A server-assigned upload time cannot establish that the source
    /// matches. Compare bytes instead, retaining explicit size and skip rules.
    #[must_use]
    pub fn without_preserved_times(mut self) -> Self {
        if self.method == Match::SizeAndTime {
            self.method = Match::Checksum;
        }
        self
    }

    /// Whether this uses the default size-and-time comparison with no guards.
    pub fn is_default(self) -> bool {
        self == Self::default()
    }
}

/// The name of the folder, inside a destination, where a sync puts what it
/// takes away. A sync does not read it, compare it or remove it.
pub const TRASH: &str = ".mux-trash";

/// What to do about one path, and which entry of each tree it is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Planned {
    /// What to do.
    pub step: Step,
    /// What the source has there, as its place among the source's entries.
    pub source: Option<usize>,
    /// What the destination has there, as its place among its entries.
    pub destination: Option<usize>,
}

/// What to do so that a destination holds what a source holds: one step for
/// each path that either of them has, in the order of the paths. A file that
/// is moved has one step for both of its paths, where the new one is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The steps.
    pub steps: Vec<Planned>,
}

impl Plan {
    /// Stage changed file attributes and ownership on a fresh inode, since the previous
    /// one may also be a backup. Directories are updated after their children.
    pub fn preserve_metadata(&mut self, source: &Tree, destination: &Tree) {
        let Some(kept) = Kept::by(source, destination) else {
            return;
        };
        for step in &mut self.steps {
            if matches!(step.step, Step::Keep | Step::Touch)
                && let (Some(i), Some(j)) = (step.source, step.destination)
                && !kept.is_same(i, j)
            {
                step.step = if source.entries()[i].is_file() {
                    Step::Replace
                } else {
                    Step::Touch
                };
            }
        }
    }

    /// Keep a group together in the selected transfer. Matching size and
    /// time alone say nothing about whether the destination names share
    /// an inode. Also split groups whose source names are now independent.
    ///
    /// # Errors
    ///
    /// Refuse a partial replacement when a directory blocks a group member.
    pub fn preserve_links(&mut self, source: &Tree, destination: &Tree) -> Result<(), String> {
        let mut changed = BTreeSet::new();
        let mut seen = alloc::collections::BTreeMap::new();
        let mut groups = alloc::collections::BTreeMap::new();
        for step in &self.steps {
            let Some(i) = step.source else { continue };
            if !source.entries()[i].is_file() {
                continue;
            }
            let primary = source.primary(i);
            let Some(j) = step.destination else {
                changed.insert(primary);
                continue;
            };
            let old = destination.primary(j);
            if matches!(step.step, Step::Replace | Step::Blocked)
                || groups
                    .insert(primary, old)
                    .is_some_and(|other| other != old)
            {
                changed.insert(primary);
            }
            if let Some(other) = seen.insert(old, primary)
                && other != primary
            {
                changed.insert(primary);
                changed.insert(other);
            }
        }
        let targets: BTreeSet<_> = source
            .hard_links()
            .iter()
            .map(|l| l.target as usize)
            .collect();
        for step in &mut self.steps {
            let Some(i) = step.source else { continue };
            let primary = source.primary(i);
            if !changed.contains(&primary) {
                continue;
            }
            match step.step {
                Step::Blocked if targets.contains(&primary) => {
                    return Err(source.entries()[i].path.clone());
                }
                Step::Keep | Step::Touch => step.step = Step::Replace,
                _ => {}
            }
        }
        Ok(())
    }

    /// How many paths the plan has `step` for.
    pub fn count(&self, step: Step) -> usize {
        self.steps
            .iter()
            .filter(|planned| planned.step == step)
            .count()
    }

    /// The bytes of every file that the plan puts at the destination: the
    /// files of `source` that are added, or that replace something.
    pub fn bytes(&self, source: &Tree) -> u64 {
        let brought = self
            .steps
            .iter()
            .filter(|planned| matches!(planned.step, Step::Add | Step::Replace));
        brought
            .filter_map(|planned| source.entries().get(planned.source?))
            .map(Entry::size)
            .sum()
    }

    /// Whether the plan removes more than half of what the destination has
    /// under its root. A sync that would do so is most often one whose
    /// source is not what it was meant to be, such as a folder that is
    /// empty because a disk is not there.
    pub fn removes_most(&self) -> bool {
        // The root is the first entry of a tree, and is never removed.
        let below_root = |planned: &&Planned| planned.destination.is_some_and(|entry| entry > 0);
        let had = self.steps.iter().filter(below_root).count();
        self.removes_most_of(had)
    }

    /// Whether the plan would remove most of the actual destination
    /// entries. Bucket prefixes are inferred from keys and do not count.
    pub fn removes_most_of(&self, had: usize) -> bool {
        self.count(Step::Remove) * 2 > had
    }

    /// An omitted child also prevents removing its parent. Refuse a
    /// conflicting replacement before executing any part of the plan.
    /// Compare folded paths so a different spelling cannot bypass a
    /// protected name on a case-insensitive volume.
    ///
    /// # Errors
    ///
    /// Returns the source path that would overwrite protected content.
    pub fn protect(
        &mut self,
        source: &Tree,
        destination: Option<&Tree>,
        excluded: &BTreeSet<String>,
    ) -> Result<(), String> {
        if excluded.is_empty() {
            return Ok(());
        }
        let parents = protected_parents(source, excluded)?;
        for planned in &mut self.steps {
            if planned.step == Step::Remove
                && let Some(old) = planned
                    .destination
                    .and_then(|i| destination?.entries().get(i))
                && parents.contains(old.path.to_lowercase().as_str())
            {
                planned.step = Step::Keep;
            }
        }
        Ok(())
    }

    /// Whether the destination already holds what the source holds, as far
    /// as the plan goes: there is nothing to do but keep.
    pub fn is_done(&self) -> bool {
        self.steps.iter().all(|planned| planned.step == Step::Keep)
    }

    /// Pairs `(step_index, source_entry, dest_entry)` of matching-size
    /// non-empty regular files whose digests must be compared under
    /// [`Match::Checksum`].
    pub fn checksum_candidates(
        &self,
        source: &Tree,
        destination: Option<&Tree>,
    ) -> Vec<(usize, usize, usize)> {
        let Some(destination) = destination else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (idx, planned) in self.steps.iter().enumerate() {
            if planned.step != Step::Replace {
                continue;
            }
            let (Some(a), Some(b)) = (planned.source, planned.destination) else {
                continue;
            };
            let (src, dst) = (&source.entries()[a], &destination.entries()[b]);
            if src.is_file() && dst.is_file() && src.size() == dst.size() && src.size() > 0 {
                out.push((idx, a, b));
            }
        }
        out
    }

    /// Update candidate steps after comparing their SHA-256 digests.
    pub fn apply_checksums(
        &mut self,
        source: &Tree,
        destination: &Tree,
        matched: &[(usize, bool)],
        local_manner: bool,
    ) {
        let (of_ours, of_theirs) = (source.recorded(), destination.recorded());
        for &(step_index, same) in matched {
            if !same {
                continue;
            }
            let Some(planned) = self.steps.get_mut(step_index) else {
                continue;
            };
            let (Some(a), Some(b)) = (planned.source, planned.destination) else {
                continue;
            };
            let manner_ok = !local_manner || of_ours[a].mode == of_theirs[b].mode;
            planned.step = if manner_ok { Step::Keep } else { Step::Touch };
        }
    }
}

/// What both of two trees record of their entries besides what every tree
/// does.
struct Kept<'a> {
    attrs: Option<(&'a Attributes, &'a Attributes)>,
    owners: Option<(&'a Owners, &'a Owners)>,
    acls: Option<(&'a Acls, &'a Acls)>,
}

impl<'a> Kept<'a> {
    /// `None` if there is nothing of the kind.
    fn by(a: &'a Tree, b: &'a Tree) -> Option<Self> {
        let kept = Self {
            attrs: a.attributes().zip(b.attributes()),
            owners: a.owners().zip(b.owners()),
            acls: a.acls().zip(b.acls()),
        };
        let is_any = kept.attrs.is_some() || kept.owners.is_some() || kept.acls.is_some();
        is_any.then_some(kept)
    }

    /// Whether it is the same of entry `i` of the one and `j` of the other.
    fn is_same(&self, i: usize, j: usize) -> bool {
        self.attrs.is_none_or(|(a, b)| a.matches(i, b, j))
            && self.acls.is_none_or(|(a, b)| a.at(i) == b.at(j))
            && self.owners.is_none_or(|(a, b)| a.at(i) == b.at(j))
    }
}

// Also run this check on both two-way snapshots before the first write.
fn protected_parents(
    source: &Tree,
    excluded: &BTreeSet<String>,
) -> Result<BTreeSet<String>, String> {
    let mut parents = BTreeSet::new();
    if excluded.is_empty() {
        return Ok(parents);
    }
    let omitted: BTreeSet<_> = excluded.iter().map(|path| path.to_lowercase()).collect();
    for path in &omitted {
        for (i, _) in path.match_indices('/') {
            parents.insert(path[..i].to_owned());
        }
    }
    for entry in source.entries() {
        let path = entry.path.to_lowercase();
        if omitted.contains(&path)
            || (entry.kind != EntryKind::Directory && parents.contains(&path))
        {
            return Err(entry.path.clone());
        }
    }
    Ok(parents)
}

/// Works out what to do so that `destination` holds what `source` holds.
/// With no destination, everything is to be added.
///
/// Two files are taken to hold the same if they have the same size and
/// were last changed in the same second. Parts of a second are not
/// compared: file systems keep them to different lengths, and a copy on a
/// coarser one would never be found to match. This is the check `rsync`
/// makes by default. A file with no time recorded is never taken to hold
/// the same: nothing says it was not changed.
///
/// With `remove` unset, nothing that the destination has and the source has
/// not is taken away.
pub fn plan(source: &Tree, destination: Option<&Tree>, remove: bool) -> Plan {
    plan_with(source, destination, remove, Compare::default())
}

/// Plans a local sync under explicit [`Compare`] rules.
pub fn plan_with(src: &Tree, dst: Option<&Tree>, remove: bool, compare: Compare) -> Plan {
    plan_for(src, dst, remove, Target::Local, compare)
}

/// Compares only the information a cloud destination can keep. A bucket
/// has implicit directories and keeps full modification times. Drive has
/// real directories and keeps milliseconds. Neither keeps permissions.
pub fn for_store(source: &Tree, destination: Option<&Tree>, remove: bool, drive: bool) -> Plan {
    for_store_with(source, destination, remove, drive, Compare::default())
}

/// Plans a cloud sync under explicit [`Compare`] rules.
pub fn for_store_with(
    source: &Tree,
    destination: Option<&Tree>,
    remove: bool,
    drive: bool,
    compare: Compare,
) -> Plan {
    plan_for(
        source,
        destination,
        remove,
        Target::Store { drive },
        compare,
    )
}

/// SFTP, Dropbox and OneDrive give times to the second. Only regular file
/// content and directory membership participate in the comparison.
pub fn for_ssh(source: &Tree, destination: Option<&Tree>, remove: bool) -> Plan {
    for_ssh_with(source, destination, remove, Compare::default())
}

/// Plans an SSH sync under explicit [`Compare`] rules.
pub fn for_ssh_with(src: &Tree, dst: Option<&Tree>, remove: bool, compare: Compare) -> Plan {
    plan_for(src, dst, remove, Target::Ssh, compare)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Local,
    Store { drive: bool },
    Ssh,
}

impl Target {
    fn precision(self) -> Precision {
        match self {
            Self::Store { drive: true } => Precision::Milliseconds,
            Self::Store { drive: false } => Precision::Nanoseconds,
            Self::Local | Self::Ssh => Precision::Seconds,
        }
    }
}

/// Whether `destination` has a strictly newer modification time than `source`,
/// compared as finely as the target keeps one.
pub fn is_newer(
    destination: Option<Timestamp>,
    source: Option<Timestamp>,
    precision: Precision,
) -> bool {
    let (Some(dst), Some(src)) = (destination, source) else {
        return false;
    };
    kept(dst, precision) > kept(src, precision)
}

/// As much of a time as is left of it when it is kept so finely.
fn kept(at: Timestamp, precision: Precision) -> (i64, u32) {
    let nanos = match precision {
        Precision::Seconds => 0,
        Precision::Milliseconds => at.nanos / 1_000_000,
        Precision::Nanoseconds => at.nanos,
    };
    (at.seconds, nanos)
}

fn plan_for(
    source: &Tree,
    destination: Option<&Tree>,
    remove: bool,
    target: Target,
    compare: Compare,
) -> Plan {
    let (ours, of_ours) = (source.entries(), source.recorded());
    let theirs = destination.map_or(&[][..], Tree::entries);
    let of_theirs = destination.map_or(&[][..], Tree::recorded);
    let mut steps = Vec::with_capacity(ours.len().max(theirs.len()));
    let (mut at, mut there) = (0, 0);
    // Both lists are in the order of their paths, so the two are gone
    // through together, and a path that both have is met in both at once.
    while at < ours.len() || there < theirs.len() {
        let pair = match (ours.get(at), theirs.get(there)) {
            (Some(a), Some(b)) if precedes(a.path.as_bytes(), b.path.as_bytes()) => {
                (Some(at), None)
            }
            (Some(a), Some(b)) if precedes(b.path.as_bytes(), a.path.as_bytes()) => {
                (None, Some(there))
            }
            (Some(_), Some(_)) => (Some(at), Some(there)),
            (Some(_), None) => (Some(at), None),
            (None, _) => (None, Some(there)),
        };
        let mut step = match pair {
            (Some(a), Some(b))
                if ours[a].is_file()
                    && theirs[b].is_file()
                    && (compare.ignore_existing
                        || (compare.update
                            && is_newer(
                                of_theirs[b].modified,
                                of_ours[a].modified,
                                target.precision(),
                            ))) =>
            {
                Step::Keep
            }
            (Some(a), Some(b)) => {
                let both_files = ours[a].is_file() && theirs[b].is_file();
                let same_content = if both_files {
                    match compare.method {
                        Match::SizeOnly => ours[a].size() == theirs[b].size(),
                        // Matching-size non-empty files are verified by digest in apply_checksums.
                        Match::Checksum => ours[a].size() == 0 && theirs[b].size() == 0,
                        Match::SizeAndTime => match target {
                            Target::Store { .. } => {
                                ours[a].size() == theirs[b].size()
                                    && (ours[a].size() == 0
                                        || same_time(
                                            of_ours[a].modified,
                                            of_theirs[b].modified,
                                            target.precision(),
                                        ))
                            }
                            _ => same_content((&ours[a], of_ours[a]), (&theirs[b], of_theirs[b])),
                        },
                    }
                } else {
                    same_content((&ours[a], of_ours[a]), (&theirs[b], of_theirs[b]))
                };
                let same_manner = target != Target::Local
                    || (both_files && compare.method == Match::SizeOnly)
                    || same_manner((&ours[a], of_ours[a]), (&theirs[b], of_theirs[b]));
                step::decide(
                    Pair::Both {
                        source: kind_of(&ours[a]),
                        destination: kind_of(&theirs[b]),
                        same_content,
                        same_manner,
                    },
                    remove,
                )
            }
            (Some(_), None) => step::decide(Pair::OnlySource, remove),
            (None, _) => step::decide(Pair::OnlyDestination, remove),
        };
        if matches!(target, Target::Store { drive: false })
            && matches!(step, Step::Add | Step::Remove)
            && (pair.0.is_some_and(|i| ours[i].kind == EntryKind::Directory)
                || pair
                    .1
                    .is_some_and(|i| theirs[i].kind == EntryKind::Directory))
        {
            step = Step::Keep;
        }
        steps.push(Planned {
            step,
            source: pair.0,
            destination: pair.1,
        });
        at += usize::from(pair.0.is_some());
        there += usize::from(pair.1.is_some());
    }
    Plan { steps }
}

/// An entry, with what is recorded of it besides what it holds.
type Recorded<'a> = (&'a Entry, EntryMetadata);

fn kind_of(entry: &Entry) -> Kind {
    match entry.kind {
        EntryKind::File { .. } => Kind::File,
        EntryKind::Directory => Kind::Directory,
        EntryKind::Symlink { .. } => Kind::Link,
    }
}

/// Whether two entries of one kind hold the same, as far as can be told
/// without reading them.
fn same_content(a: Recorded<'_>, b: Recorded<'_>) -> bool {
    match (&a.0.kind, &b.0.kind) {
        (EntryKind::File { size: ours }, EntryKind::File { size: theirs }) => {
            ours == theirs && second_of(a.1).is_some() && second_of(a.1) == second_of(b.1)
        }
        (EntryKind::Symlink { target: ours }, EntryKind::Symlink { target: theirs }) => {
            ours == theirs
        }
        // A directory holds nothing of its own. And of two entries of
        // different kinds the question is not asked.
        _ => true,
    }
}

/// The second in which an entry was last changed, if that is recorded.
fn second_of(recorded: EntryMetadata) -> Option<i64> {
    Some(recorded.modified?.seconds)
}

/// Whether two entries have the same permissions, and for a directory the
/// same time, to the second. A file's time is part of what tells whether
/// it holds the same. A link has neither of its own.
fn same_manner(a: Recorded<'_>, b: Recorded<'_>) -> bool {
    match a.0.kind {
        EntryKind::File { .. } => a.1.mode == b.1.mode,
        // Git snapshots and implicit object prefixes have no directory
        // time to apply. Still restore permissions and any supplied time.
        EntryKind::Directory => {
            a.1.mode == b.1.mode && (a.1.modified.is_none() || second_of(a.1) == second_of(b.1))
        }
        EntryKind::Symlink { .. } => true,
    }
}

/// Whether a relative path belongs to the reserved trash tree.
pub fn in_trash(path: &str) -> bool {
    path.split('/').next() == Some(TRASH)
}

/// Whether two times are the same, as finely as a place keeps one. A time
/// that is not known is not the same as any.
pub fn same_time(a: Option<Timestamp>, b: Option<Timestamp>, precision: Precision) -> bool {
    matches!((a, b), (Some(a), Some(b)) if kept(a, precision) == kept(b, precision))
}

/// Overlapping roots could feed the destination back into its own source
/// or let a delete remove the source.
pub fn overlap(a: &str, b: &str) -> bool {
    let below = |parent: &str, path: &str| {
        parent.is_empty()
            || path
                .strip_prefix(parent)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    below(a, b) || below(b, a)
}
