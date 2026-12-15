//! Ordered rules for paths below a transfer root. The walk stops at an
//! excluded directory, even if a later rule mentions one of its children.
use alloc::borrow::ToOwned;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::str::FromStr;

/// A pattern for one entry, relative to the folder that was named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    glob: String,
    from_the_top: bool,
    folders_only: bool,
}

impl FromStr for Pattern {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        if text.bytes().all(|b| b == b'/') {
            return Err(format!(
                "Pattern {text:?} names nothing. Use a name such as `*.log` or a path such as `/build/`."
            ));
        }
        let glob = text.strip_suffix('/').unwrap_or(text);
        Ok(Self {
            glob: glob.strip_prefix('/').unwrap_or(glob).to_owned(),
            from_the_top: glob.contains('/'),
            folders_only: text.ends_with('/'),
        })
    }
}

impl Pattern {
    /// Test a relative path with slash separators. A link is never a directory.
    pub fn matches(&self, path: &str, directory: bool) -> bool {
        if path.is_empty() || (self.folders_only && !directory) {
            return false;
        }
        if self.from_the_top {
            path_matches(self.glob.as_bytes(), path.as_bytes())
        } else {
            let name = path.rsplit('/').next().unwrap_or(path);
            name_matches(self.glob.as_bytes(), name.as_bytes())
        }
    }
}

// Only a whole `**` component crosses separators; `*` and `?` stay inside
// one component and operate on bytes as Git does. Both wildcards start
// empty and extend only on a mismatch, keeping a single checkpoint each.
// A trailing `/**` requires at least one descendant. Single flat loop, no
// recursion on user input.
fn path_matches(mut glob: &[u8], mut path: &[u8]) -> bool {
    let mut at_start = true;
    let mut star: Option<(&[u8], &[u8])> = None;
    let mut many: Option<(&[u8], &[u8])> = None;
    let mut skipping: Option<(&[u8], &[u8])> = None;
    loop {
        if let Some((after, rest)) = skipping {
            match rest {
                [b'/', tail @ ..] => {
                    skipping = None;
                    many = Some((after, tail));
                    star = None;
                    glob = after;
                    path = tail;
                    at_start = true;
                }
                [_, tail @ ..] => skipping = Some((after, tail)),
                [] => return false,
            }
            continue;
        }
        if at_start {
            match glob {
                [b'*', b'*'] => return true,
                [b'*', b'*', b'/', after @ ..] => {
                    many = Some((after, path));
                    star = None;
                    glob = after;
                    continue;
                }
                _ => {}
            }
        }
        match (glob, path) {
            ([b'*', rest @ ..], _) => {
                star = Some((rest, path));
                glob = rest;
                at_start = false;
            }
            ([b'?', rest @ ..], [byte, tail @ ..]) if *byte != b'/' => {
                (glob, path) = (rest, tail);
                at_start = false;
            }
            ([b'/', rest @ ..], [b'/', tail @ ..]) => {
                (glob, path) = (rest, tail);
                star = None;
                at_start = true;
            }
            ([one, rest @ ..], [byte, tail @ ..]) if one == byte => {
                (glob, path) = (rest, tail);
                at_start = false;
            }
            ([], []) => return true,
            _ => {
                if let Some((after, [byte, tail @ ..])) = star
                    && *byte != b'/'
                {
                    (glob, path) = (after, tail);
                    star = Some((after, tail));
                    at_start = false;
                } else if let Some((after, rest)) = many {
                    star = None;
                    skipping = Some((after, rest));
                } else {
                    return false;
                }
            }
        }
    }
}

// Git wildcards operate on bytes. A star starts empty, then absorbs
// one more byte each time the suffix fails. Only the last star needs
// a checkpoint. Neither loop recurses on user input.
fn name_matches(mut glob: &[u8], mut name: &[u8]) -> bool {
    let mut star = None;
    loop {
        match (glob, name) {
            ([b'*', rest @ ..], _) => {
                star = Some((rest, name));
                glob = rest;
            }
            ([b'?', rest @ ..], [_, tail @ ..]) => (glob, name) = (rest, tail),
            ([one, rest @ ..], [byte, tail @ ..]) if one == byte => (glob, name) = (rest, tail),
            ([], []) => return true,
            _ => {
                let Some((after, [_, tail @ ..])) = star else {
                    return false;
                };
                (glob, name) = (after, tail);
                star = Some((after, tail));
            }
        }
    }
}

/// The decision of the first matching pattern. Unmatched paths are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Keep the entry.
    Include,
    /// Skip the entry and its contents.
    Exclude,
}

/// Rules in command-line order, shared by concurrent directory listings.
#[derive(Clone, Debug, Default)]
pub struct Rules(Arc<[(Action, Pattern)]>);

impl FromIterator<(Action, Pattern)> for Rules {
    fn from_iter<T: IntoIterator<Item = (Action, Pattern)>>(items: T) -> Self {
        Self(items.into_iter().collect())
    }
}

impl Rules {
    /// Whether this walk is unfiltered.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Check one entry whose parents have already been accepted.
    pub fn excludes(&self, path: &str, directory: bool) -> bool {
        self.0
            .iter()
            .find(|(_, p)| p.matches(path, directory))
            .is_some_and(|(action, _)| *action == Action::Exclude)
    }

    /// For a flat object listing or a saved baseline, check each parent
    /// first, just as a directory walk would.
    pub fn excluded_root<'a>(&self, path: &'a str, directory: bool) -> Option<&'a str> {
        if self.is_empty() {
            return None;
        }
        for (i, _) in path.match_indices('/') {
            if self.excludes(&path[..i], true) {
                return Some(&path[..i]);
            }
        }
        self.excludes(path, directory).then_some(path)
    }
}

/// Rules and the roots omitted from a single listing. A directory and
/// everything below it get one report, even in a flat bucket.
#[derive(Debug, Default)]
pub struct Selection {
    /// Shared rules for this walk.
    pub rules: Rules,
    /// Omitted paths relative to this root.
    pub excluded: BTreeSet<String>,
}

impl Selection {
    /// Begin a new listing.
    pub fn new(rules: &Rules) -> Self {
        Self {
            rules: rules.clone(),
            excluded: BTreeSet::new(),
        }
    }

    /// Ask before descending into a directory or opening a file.
    pub fn skip(&mut self, path: &str, directory: bool) -> bool {
        if !self.rules.excludes(path, directory) {
            return false;
        }
        self.excluded.insert(path.to_owned());
        true
    }

    /// Ask about a key from a flat listing, including its implicit parents.
    pub fn skip_key(&mut self, path: &str, directory: bool) -> bool {
        let Some(root) = self.rules.excluded_root(path, directory) else {
            return false;
        };
        self.excluded.insert(root.to_owned());
        true
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    // Prove the two loops separately. Every component passed to
    // name_matches in the path proof is covered by the first proof.
    #[kani::proof]
    #[kani::unwind(16)]
    fn bounded_filter_name_terminates() {
        let glob: [u8; 4] = kani::any();
        let name: [u8; 3] = kani::any();
        let (m, n): (usize, usize) = kani::any();
        kani::assume(m <= glob.len() && n <= name.len());
        let _ = name_matches(&glob[..m], &name[..n]);
    }

    // Prove both wildcards together on every bounded pattern and path.
    #[kani::proof]
    #[kani::unwind(18)]
    fn bounded_filter_path_terminates() {
        let glob: [u8; 5] = kani::any();
        let path: [u8; 4] = kani::any();
        let (m, n): (usize, usize) = kani::any();
        kani::assume(m <= glob.len() && n <= path.len());
        let _ = path_matches(&glob[..m], &path[..n]);
    }
}
