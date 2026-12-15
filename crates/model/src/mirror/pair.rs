//! Compare two folder snapshots to their last common file digests.
use super::reconcile::{Action, State, decide};
use super::{Plan, Step};
use crate::artifact::{FileDigest, Tree};
use crate::filter::Selection;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// File digests by path relative to a sync root.
pub type Files = BTreeMap<String, FileDigest>;

/// Only the files chosen for one direction may be written.
#[derive(Debug, Default)]
pub struct Updates {
    /// The expected bytes of each file to copy.
    pub files: Files,
    /// Destination digests that must still match before replacement.
    pub replace: Files,
}

impl Updates {
    fn add(&mut self, path: &str, digest: FileDigest, replace: Option<&FileDigest>) {
        self.files.insert(path.into(), digest);
        if let Some(old) = replace {
            self.replace.insert(path.into(), *old);
        }
    }

    /// Restrict an ordinary sync plan to this direction. A digest takes
    /// precedence over size and time. A new name must still be free.
    /// Returns false if the layout changed since the comparison.
    pub fn select(&self, plan: &mut Plan, source: &Tree, destination: Option<&Tree>) -> bool {
        let mut found = 0;
        for step in &mut plan.steps {
            let Some(entry) = step.source.map(|i| &source.entries()[i]) else {
                step.step = Step::Keep;
                continue;
            };
            let old = step.destination.and_then(|i| destination?.entries().get(i));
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
        found == self.files.len()
    }
}

/// A conflict blocks both directions. The common digests become durable
/// only after both directions succeed.
#[derive(Debug, Default)]
pub struct Merge {
    /// Files to send to the first folder.
    pub to_left: Updates,
    /// Files to send to the second folder.
    pub to_right: Updates,
    /// The next baseline.
    pub common: Files,
    /// Differing edits, or incompatible names or kinds.
    pub conflicts: Vec<String>,
}

fn state(file: Option<&FileDigest>, last: Option<&FileDigest>) -> State {
    match file {
        None => State::Missing,
        Some(_) if file == last => State::Original,
        Some(_) => State::Changed,
    }
}

/// Check both snapshots for names that collide with excluded content
/// before a transfer starts. Preserve the last known digests of omitted
/// files so the next unfiltered comparison can recognize one-sided edits.
pub fn merge_filtered(
    left: (&Tree, &Files, &Selection),
    right: (&Tree, &Files, &Selection),
    last: Files,
) -> Merge {
    let mut plan = merge((left.0, left.1), (right.0, right.1), &last);
    for (source, target) in [(left.0, right.2), (right.0, left.2)] {
        if let Err(path) = super::protected_parents(source, &target.excluded) {
            plan.conflicts.push(path);
        }
    }
    plan.common.extend(
        last.into_iter()
            .filter(|(name, _)| left.2.rules.excluded_root(name, false).is_some()),
    );
    plan
}

/// Reconcile regular files. Refuse names that could overwrite each other
/// on a case-insensitive disk and file/directory collisions.
pub fn merge(left: (&Tree, &Files), right: (&Tree, &Files), last: &Files) -> Merge {
    let mut result = Merge::default();
    let mut names = BTreeMap::new();
    for entry in left.0.entries().iter().chain(right.0.entries()) {
        let value = (&entry.path, entry.is_file());
        if names
            .insert(entry.path.to_lowercase(), value)
            .is_some_and(|old| old != value)
        {
            result.conflicts.push(entry.path.clone());
        }
    }
    for path in left
        .1
        .keys()
        .chain(right.1.keys().filter(|p| !left.1.contains_key(*p)))
    {
        let (a, b, old) = (left.1.get(path), right.1.get(path), last.get(path));
        let keep = match decide(state(a, old), state(b, old), a == b) {
            Action::ToLeft => b.inspect(|digest| result.to_left.add(path, **digest, a)),
            Action::ToRight => a.inspect(|digest| result.to_right.add(path, **digest, b)),
            Action::Keep => a,
            Action::Conflict => {
                result.conflicts.push(path.clone());
                None
            }
        };
        if let Some(file) = keep {
            result.common.insert(path.clone(), *file);
        }
    }
    result
}
