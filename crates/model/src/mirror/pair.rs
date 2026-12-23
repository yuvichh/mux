//! Compare two folder snapshots to their last common file digests.
use super::reconcile::{Action, Conflict, Order, Resolution, State, decide, resolve};
use super::{Plan, Step};
use crate::artifact::{FileDigest, Timestamp, Tree, is_safe_component};
use crate::filter::Selection;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

/// File digests by path relative to a sync root.
pub type Files = BTreeMap<String, FileDigest>;

/// Rules for reconciling two folders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    /// Propagate deletions when a previously synced file is removed on one side.
    pub delete: bool,
    /// How to handle conflicting edits or delete-vs-edit conflicts.
    pub conflict: Conflict,
}

/// Only the files chosen for one direction may be written or removed.
#[derive(Debug, Default)]
pub struct Updates {
    /// The expected bytes of each file to copy.
    pub files: Files,
    /// Destination digests that must still match before replacement.
    pub replace: Files,
    /// Destination digests that must still match before removal.
    pub remove: Files,
}

/// A losing conflict copy preserved under a deterministic name on both sides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictCopy {
    /// Original path of the losing file on its owning side.
    pub source: String,
    /// Deterministic conflict path written to both folders.
    pub path: String,
    /// Content digest of the losing copy.
    pub digest: FileDigest,
    /// True when the losing bytes come from the left folder, false from the right.
    pub from_left: bool,
}

impl Updates {
    fn add(&mut self, path: &str, digest: FileDigest, replace: Option<&FileDigest>) {
        self.files.insert(path.into(), digest);
        if let Some(old) = replace {
            self.replace.insert(path.into(), *old);
        }
    }

    fn delete(&mut self, path: &str, old: FileDigest) {
        self.remove.insert(path.into(), old);
    }

    /// How many files are taken away, and their bytes with them. One whose
    /// bytes are put under a new path is moved, and not among them.
    pub fn lost(&self) -> usize {
        let mut brought: BTreeMap<FileDigest, usize> = BTreeMap::new();
        for (path, digest) in &self.files {
            if !self.replace.contains_key(path) {
                *brought.entry(*digest).or_default() += 1;
            }
        }
        let is_lost = |digest: &&FileDigest| match brought.get_mut(digest) {
            Some(left) if *left > 0 => {
                *left -= 1;
                false
            }
            _ => true,
        };
        self.remove.values().filter(is_lost).count()
    }

    /// Restrict an ordinary sync plan to this direction. A digest takes
    /// precedence over size and time. A new name must still be free, and a
    /// scheduled removal must still exist as a file.
    /// Returns false if the layout changed since the comparison.
    pub fn select(&self, plan: &mut Plan, source: &Tree, destination: Option<&Tree>) -> bool {
        let mut found = 0;
        let mut removed = 0;
        for step in &mut plan.steps {
            let old = step.destination.and_then(|i| destination?.entries().get(i));
            let Some(entry) = step.source.map(|i| &source.entries()[i]) else {
                if let Some(old) = old
                    && old.is_file()
                    && self.remove.contains_key(&old.path)
                {
                    removed += 1;
                    step.step = Step::Remove;
                } else {
                    step.step = Step::Keep;
                }
                continue;
            };
            if old.is_some_and(|e| e.is_file() != entry.is_file()) {
                return false;
            }
            if entry.is_file() && self.files.contains_key(&entry.path) {
                if old.is_some() != self.replace.contains_key(&entry.path) {
                    return false;
                }
                found += 1;
                step.step = if old.is_some() {
                    Step::Replace
                } else {
                    Step::Add
                };
            } else if entry.is_file() || step.step != Step::Add {
                step.step = Step::Keep;
            }
        }
        found == self.files.len() && removed == self.remove.len()
    }
}

/// A conflict blocks both directions unless resolved by [`Policy::conflict`].
/// The common digests become durable only after both directions succeed.
#[derive(Debug, Default)]
pub struct Merge {
    /// Files to send to or remove from the first folder.
    pub to_left: Updates,
    /// Files to send to or remove from the second folder.
    pub to_right: Updates,
    /// Conflict copies to materialize on both sides before overwriting winners.
    pub conflict_copies: Vec<ConflictCopy>,
    /// The next baseline.
    pub common: Files,
    /// Differing edits, or incompatible names or kinds.
    pub conflicts: Vec<String>,
}

fn state(file: Option<&FileDigest>, last: Option<&FileDigest>) -> State {
    match (file, last) {
        (None, None) => State::Absent,
        (None, Some(_)) => State::Deleted,
        (Some(now), Some(base)) if now == base => State::Original,
        (Some(_), _) => State::Changed,
    }
}

fn entry_info(tree: &Tree, path: &str) -> (u64, Option<Timestamp>) {
    let Ok(index) = tree
        .entries()
        .binary_search_by(|e| e.path.as_str().cmp(path))
    else {
        return (0, None);
    };
    let size = tree.entries()[index].size();
    let modified = tree.metadata(index).and_then(|meta| meta.modified);
    (size, modified)
}

fn time_key(time: Option<Timestamp>) -> Option<(i64, u32)> {
    time.map(|t| (t.seconds, t.nanos))
}

fn compare_order(
    policy: Conflict,
    left: (u64, Option<Timestamp>),
    right: (u64, Option<Timestamp>),
) -> Order {
    let ordering = match policy {
        Conflict::Newer | Conflict::Older => match (time_key(left.1), time_key(right.1)) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => return Order::EqualOrUnknown,
        },
        Conflict::Larger | Conflict::Smaller => left.0.cmp(&right.0),
        _ => return Order::EqualOrUnknown,
    };
    match ordering {
        Ordering::Greater => Order::LeftGreater,
        Ordering::Less => Order::RightGreater,
        Ordering::Equal => Order::EqualOrUnknown,
    }
}

/// Deterministic, symmetric winner for `keep-both` so swapping left and right
/// keeps the same file at the original path and the same conflict filename.
fn keep_both_left_wins(
    left: (Option<Timestamp>, FileDigest),
    right: (Option<Timestamp>, FileDigest),
) -> bool {
    (time_key(left.0), left.1.bytes()) > (time_key(right.0), right.1.bytes())
}

/// Build a deterministic conflict filename carrying the first 8 hex chars of
/// the losing copy's digest, e.g. `sub/notes.conflict-a1b2c3d4.txt`.
pub fn conflict_path(path: &str, digest: FileDigest) -> Option<String> {
    let bytes = digest.bytes();
    let tag = format!(
        "conflict-{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3]
    );
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (Some(dir), name),
        None => (None, path),
    };
    let renamed = match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{}.{tag}{}", &name[..dot], &name[dot..]),
        _ => format!("{name}.{tag}"),
    };
    if !is_safe_component(&renamed) || renamed.eq_ignore_ascii_case(super::TRASH) {
        return None;
    }
    Some(match dir {
        Some(dir) => format!("{dir}/{renamed}"),
        None => renamed,
    })
}

/// Check both snapshots for names that collide with excluded content
/// before a transfer starts. Preserve the last known digests of omitted
/// files so the next unfiltered comparison can recognize one-sided edits.
pub fn merge_filtered(
    left: (&Tree, &Files, &Selection),
    right: (&Tree, &Files, &Selection),
    last: Files,
) -> Merge {
    merge_filtered_with(left, right, last, Policy::default())
}

/// Filtered two-way reconciliation under explicit deletion and conflict rules.
pub fn merge_filtered_with(
    left: (&Tree, &Files, &Selection),
    right: (&Tree, &Files, &Selection),
    last: Files,
    policy: Policy,
) -> Merge {
    let mut plan = merge_with((left.0, left.1), (right.0, right.1), &last, policy);
    for (source, target) in [(left.0, right.2), (right.0, left.2)] {
        if let Err(path) = super::protected_parents(source, &target.excluded) {
            plan.conflicts.push(path);
        }
    }
    for copy in &plan.conflict_copies {
        let lower = copy.path.to_lowercase();
        let blocked = left.2.rules.excluded_root(&copy.path, false).is_some()
            || right.2.rules.excluded_root(&copy.path, false).is_some()
            || left
                .2
                .excluded
                .iter()
                .chain(&right.2.excluded)
                .any(|p| p.to_lowercase() == lower);
        if blocked {
            plan.conflicts.push(copy.path.clone());
        }
    }
    plan.common.extend(last.into_iter().filter(|(name, _)| {
        left.2.rules.excluded_root(name, false).is_some()
            || left.2.excluded.contains(name)
            || right.2.excluded.contains(name)
    }));
    plan
}

/// Reconcile regular files with the default safe policy (no deletes, stop on conflicts).
pub fn merge(left: (&Tree, &Files), right: (&Tree, &Files), last: &Files) -> Merge {
    merge_with(left, right, last, Policy::default())
}

/// Reconcile regular files under `policy`. Refuse names that could overwrite
/// each other on a case-insensitive disk and file/directory collisions.
pub fn merge_with(
    left: (&Tree, &Files),
    right: (&Tree, &Files),
    last: &Files,
    policy: Policy,
) -> Merge {
    let mut result = Merge::default();
    let mut names = BTreeMap::new();
    let mut reserved = BTreeSet::new();
    for entry in left.0.entries().iter().chain(right.0.entries()) {
        let folded = entry.path.to_lowercase();
        let value = (&entry.path, entry.is_file());
        if names
            .insert(folded.clone(), value)
            .is_some_and(|old| old != value)
        {
            result.conflicts.push(entry.path.clone());
        }
        reserved.insert(folded);
    }
    for path in left
        .1
        .keys()
        .chain(right.1.keys().filter(|p| !left.1.contains_key(*p)))
    {
        let (a, b, old) = (left.1.get(path), right.1.get(path), last.get(path));
        match decide(state(a, old), state(b, old), a == b, policy.delete) {
            Action::ToLeft => {
                if let Some(&digest) = b {
                    result.to_left.add(path, digest, a);
                    result.common.insert(path.clone(), digest);
                }
            }
            Action::ToRight => {
                if let Some(&digest) = a {
                    result.to_right.add(path, digest, b);
                    result.common.insert(path.clone(), digest);
                }
            }
            Action::DeleteLeft => {
                if let Some(&digest) = a {
                    result.to_left.delete(path, digest);
                }
            }
            Action::DeleteRight => {
                if let Some(&digest) = b {
                    result.to_right.delete(path, digest);
                }
            }
            Action::Keep => {
                if let Some(&digest) = a {
                    result.common.insert(path.clone(), digest);
                }
            }
            Action::Conflict => resolve_conflict(
                path,
                (left.0, a),
                (right.0, b),
                policy.conflict,
                &mut reserved,
                &mut result,
            ),
        }
    }
    result
}

fn resolve_conflict(
    path: &str,
    (left_tree, a): (&Tree, Option<&FileDigest>),
    (right_tree, b): (&Tree, Option<&FileDigest>),
    policy: Conflict,
    reserved: &mut BTreeSet<String>,
    result: &mut Merge,
) {
    let left_info = entry_info(left_tree, path);
    let right_info = entry_info(right_tree, path);
    let order = compare_order(policy, left_info, right_info);
    match resolve(policy, a.is_some(), b.is_some(), order) {
        Resolution::Stop => result.conflicts.push(path.into()),
        Resolution::KeepLeft => {
            if let Some(&digest) = a {
                result.to_right.add(path, digest, b);
                result.common.insert(path.into(), digest);
            }
        }
        Resolution::KeepRight => {
            if let Some(&digest) = b {
                result.to_left.add(path, digest, a);
                result.common.insert(path.into(), digest);
            }
        }
        Resolution::DeleteLeft => {
            if let Some(&digest) = a {
                result.to_left.delete(path, digest);
            }
        }
        Resolution::DeleteRight => {
            if let Some(&digest) = b {
                result.to_right.delete(path, digest);
            }
        }
        Resolution::KeepBoth => {
            let (Some(&la), Some(&rb)) = (a, b) else {
                result.conflicts.push(path.into());
                return;
            };
            let left_wins = keep_both_left_wins((left_info.1, la), (right_info.1, rb));
            let (winner, loser, from_left) = if left_wins {
                (la, rb, false)
            } else {
                (rb, la, true)
            };
            let Some(copy_name) = conflict_path(path, loser) else {
                result.conflicts.push(path.into());
                return;
            };
            if !reserved.insert(copy_name.to_lowercase()) {
                result.conflicts.push(path.into());
                return;
            }
            if left_wins {
                result.to_right.add(path, winner, Some(&loser));
            } else {
                result.to_left.add(path, winner, Some(&loser));
            }
            result.conflict_copies.push(ConflictCopy {
                source: path.into(),
                path: copy_name.clone(),
                digest: loser,
                from_left,
            });
            result.common.insert(path.into(), winner);
            result.common.insert(copy_name, loser);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::{DEFAULT_CHUNK_SIZE, Entry, EntryKind, EntryMetadata};
    use alloc::borrow::ToOwned;
    use alloc::vec;

    fn digest(byte: u8) -> FileDigest {
        FileDigest::Sha256([byte; 32])
    }

    fn tree(files: &[(&str, u64, Option<i64>)]) -> Tree {
        let mut entries = vec![(
            Entry {
                path: String::new(),
                kind: EntryKind::Directory,
            },
            EntryMetadata {
                mode: 0o755,
                modified: None,
            },
        )];
        for &(path, size, secs) in files {
            entries.push((
                Entry {
                    path: path.to_owned(),
                    kind: EntryKind::File { size },
                },
                EntryMetadata {
                    mode: 0o644,
                    modified: secs.map(|seconds| Timestamp { seconds, nanos: 0 }),
                },
            ));
        }
        Tree::new("root", DEFAULT_CHUNK_SIZE, entries).unwrap()
    }

    #[test]
    fn deletion_propagates_only_when_enabled_and_other_side_is_unchanged() {
        let base = Files::from([("a.txt".into(), digest(1)), ("b.txt".into(), digest(2))]);
        let left_tree = tree(&[("b.txt", 4, Some(10))]);
        let left_files = Files::from([("b.txt".into(), digest(2))]);
        let right_tree = tree(&[("a.txt", 3, Some(10)), ("b.txt", 4, Some(20))]);
        let right_files = Files::from([("a.txt".into(), digest(1)), ("b.txt".into(), digest(9))]);

        // Without delete: missing a.txt is restored to left.
        let safe = merge(
            (&left_tree, &left_files),
            (&right_tree, &right_files),
            &base,
        );
        assert_eq!(safe.conflicts, Vec::<String>::new());
        assert_eq!(safe.to_left.files.get("a.txt"), Some(&digest(1)));
        assert!(safe.to_right.remove.is_empty());

        // With delete: a.txt is removed from right, b.txt update copied to left.
        let del = merge_with(
            (&left_tree, &left_files),
            (&right_tree, &right_files),
            &base,
            Policy {
                delete: true,
                conflict: Conflict::Stop,
            },
        );
        assert_eq!(del.conflicts, Vec::<String>::new());
        assert_eq!(del.to_right.remove.get("a.txt"), Some(&digest(1)));
        assert_eq!(del.to_left.files.get("b.txt"), Some(&digest(9)));
        assert!(!del.common.contains_key("a.txt"));
        assert_eq!(del.common.get("b.txt"), Some(&digest(9)));
    }

    #[test]
    fn delete_vs_edit_conflicts_and_respects_conflict_policy() {
        let base = Files::from([("a.txt".into(), digest(1))]);
        let left_tree = tree(&[]);
        let left_files = Files::new();
        let right_tree = tree(&[("a.txt", 5, Some(20))]);
        let right_files = Files::from([("a.txt".into(), digest(2))]);

        let stopped = merge_with(
            (&left_tree, &left_files),
            (&right_tree, &right_files),
            &base,
            Policy {
                delete: true,
                conflict: Conflict::Stop,
            },
        );
        assert_eq!(stopped.conflicts, vec!["a.txt"]);

        // Attribute policies and KeepBoth preserve the edited file rather than deleting it.
        for policy in [
            Conflict::Newer,
            Conflict::Older,
            Conflict::Larger,
            Conflict::Smaller,
            Conflict::KeepBoth,
            Conflict::Right,
        ] {
            let plan = merge_with(
                (&left_tree, &left_files),
                (&right_tree, &right_files),
                &base,
                Policy {
                    delete: true,
                    conflict: policy,
                },
            );
            assert!(plan.conflicts.is_empty(), "{policy:?}");
            assert_eq!(plan.to_left.files.get("a.txt"), Some(&digest(2)));
            assert!(plan.to_right.remove.is_empty());
        }

        // Only explicit Left policy deletes the edited file on right.
        let left_wins = merge_with(
            (&left_tree, &left_files),
            (&right_tree, &right_files),
            &base,
            Policy {
                delete: true,
                conflict: Conflict::Left,
            },
        );
        assert_eq!(left_wins.conflicts, Vec::<String>::new());
        assert_eq!(left_wins.to_right.remove.get("a.txt"), Some(&digest(2)));
        assert!(!left_wins.common.contains_key("a.txt"));
    }

    #[test]
    fn keep_both_is_symmetric_and_preserves_both_versions() {
        let base = Files::from([("notes.txt".into(), digest(0))]);
        let left_tree = tree(&[("notes.txt", 10, Some(100))]);
        let left_files = Files::from([("notes.txt".into(), digest(0xaa))]);
        let right_tree = tree(&[("notes.txt", 10, Some(100))]);
        let right_files = Files::from([("notes.txt".into(), digest(0xbb))]);
        let policy = Policy {
            delete: true,
            conflict: Conflict::KeepBoth,
        };

        let forward = merge_with(
            (&left_tree, &left_files),
            (&right_tree, &right_files),
            &base,
            policy,
        );
        let reverse = merge_with(
            (&right_tree, &right_files),
            (&left_tree, &left_files),
            &base,
            policy,
        );
        assert_eq!(forward.conflicts, Vec::<String>::new());
        assert_eq!(reverse.conflicts, Vec::<String>::new());
        assert_eq!(forward.common, reverse.common);
        assert_eq!(forward.common.get("notes.txt"), Some(&digest(0xbb)));
        assert_eq!(
            forward.common.get("notes.conflict-aaaaaaaa.txt"),
            Some(&digest(0xaa))
        );
        assert_eq!(forward.conflict_copies.len(), 1);
        assert!(forward.conflict_copies[0].from_left);
        assert!(!reverse.conflict_copies[0].from_left);
        assert_eq!(
            forward.conflict_copies[0].path,
            reverse.conflict_copies[0].path
        );
    }

    #[test]
    fn conflict_path_handles_extensions_dotfiles_and_long_names() {
        assert_eq!(
            conflict_path("sub/notes.txt", digest(0x12)).as_deref(),
            Some("sub/notes.conflict-12121212.txt")
        );
        assert_eq!(
            conflict_path(".env", digest(0xab)).as_deref(),
            Some(".env.conflict-abababab")
        );
        assert_eq!(
            conflict_path("README", digest(0x01)).as_deref(),
            Some("README.conflict-01010101")
        );
        let long = "a".repeat(250);
        assert_eq!(conflict_path(&long, digest(0x01)), None);
    }
}
