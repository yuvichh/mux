//! Ordered rules for paths below a transfer root. The walk stops at an
//! excluded directory, even if a later rule mentions one of its children.
use crate::artifact::{Timestamp, is_safe_component};
use crate::listing::depth;
use alloc::borrow::ToOwned;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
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

/// Non-pattern filters applied alongside ordered include/exclude rules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Constraints {
    /// Exact relative paths permitted by `--files-from`. `None` means no list
    /// restriction.
    pub files: Option<BTreeSet<String>>,
    /// Minimum regular-file length in bytes (`--min-size`).
    pub min_size: Option<u64>,
    /// Maximum regular-file length in bytes (`--max-size`).
    pub max_size: Option<u64>,
    /// Keep only regular files modified at or after this time (`--max-age`).
    pub modified_after: Option<Timestamp>,
    /// Keep only regular files modified at or before this time (`--min-age`).
    pub modified_before: Option<Timestamp>,
}

impl Constraints {
    /// Whether no size, age or file-list restriction is set.
    pub fn is_empty(&self) -> bool {
        self.files.is_none()
            && self.min_size.is_none()
            && self.max_size.is_none()
            && self.modified_after.is_none()
            && self.modified_before.is_none()
    }
}

/// What the entries of a listing are called by the person who wrote the
/// rules, where that is not what the listing calls them: in an encrypted
/// place, every name and size is another one there.
pub trait Names: fmt::Debug + Send + Sync {
    /// What a person calls `path`. `None` for what is not theirs, which is
    /// then left out of the listing whatever the rules are.
    fn path(&self, path: &str, directory: bool) -> Option<String>;

    /// The size a person knows a file of `size` bytes by. `None` if it can
    /// not be told, and then no rule about sizes leaves the file out.
    fn size(&self, size: u64) -> Option<u64>;
}

#[derive(Clone, Debug, Default)]
struct RuleSet {
    patterns: Vec<(Action, Pattern)>,
    bounds: Constraints,
    ancestors: BTreeSet<String>,
    protected: BTreeSet<String>,
    names: Option<Arc<dyn Names>>,
}

/// Rules in command-line order, plus optional size, age and file-list
/// constraints, shared by concurrent directory listings.
#[derive(Clone, Debug, Default)]
pub struct Rules(Option<Arc<RuleSet>>);

impl FromIterator<(Action, Pattern)> for Rules {
    fn from_iter<T: IntoIterator<Item = (Action, Pattern)>>(items: T) -> Self {
        Self::new(items.into_iter().collect(), Constraints::default())
    }
}

impl Rules {
    /// Build a rule set from ordered pattern rules and optional constraints.
    pub fn new(patterns: Vec<(Action, Pattern)>, constraints: Constraints) -> Self {
        if patterns.is_empty() && constraints.is_empty() {
            return Self(None);
        }
        let mut ancestors = BTreeSet::new();
        if let Some(files) = &constraints.files {
            for path in files {
                for (i, _) in path.match_indices('/') {
                    ancestors.insert(path[..i].to_owned());
                }
            }
        }
        Self(Some(Arc::new(RuleSet {
            patterns,
            bounds: constraints,
            ancestors,
            protected: BTreeSet::new(),
            names: None,
        })))
    }

    /// These rules for a listing that calls things by other names than the
    /// rules do.
    #[must_use]
    pub fn through(self, names: Arc<dyn Names>) -> Self {
        let mut set = self.0.map_or_else(RuleSet::default, Arc::unwrap_or_clone);
        set.names = Some(names);
        Self(Some(Arc::new(set)))
    }

    /// Whether this walk is completely unfiltered.
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Whether any regular-file size or age bound is active.
    pub fn has_file_bounds(&self) -> bool {
        self.0.as_ref().is_some_and(|rules| {
            let set = &rules.bounds;
            set.min_size.is_some()
                || set.max_size.is_some()
                || set.modified_after.is_some()
                || set.modified_before.is_some()
        })
    }

    /// Check one entry whose parents have already been accepted.
    pub fn excludes(&self, path: &str, directory: bool) -> bool {
        let Some(set) = &self.0 else {
            return false;
        };
        let known_as;
        let path = match &set.names {
            None => path,
            Some(names) => match names.path(path, directory) {
                None => return true,
                Some(other) => {
                    known_as = other;
                    &known_as
                }
            },
        };
        if !set.protected.is_empty() && set.protected.contains(&path.to_lowercase()) {
            return true;
        }
        if let Some(files) = &set.bounds.files {
            let inside_listed_dir = || {
                path.match_indices('/')
                    .any(|(i, _)| files.contains(&path[..i]))
            };
            let listed = if directory {
                files.contains(path) || set.ancestors.contains(path) || inside_listed_dir()
            } else {
                files.contains(path) || inside_listed_dir()
            };
            if !listed {
                return true;
            }
        }
        set.patterns
            .iter()
            .find(|(_, p)| p.matches(path, directory))
            .is_some_and(|(action, _)| *action == Action::Exclude)
    }

    /// Check size and modification-time bounds for a regular file.
    pub fn excludes_file(&self, size: u64, modified: Option<Timestamp>) -> bool {
        let Some(rules) = &self.0 else {
            return false;
        };
        let set = &rules.bounds;
        let size = match &rules.names {
            Some(names) => names.size(size),
            None => Some(size),
        };
        if let Some(size) = size
            && (set.min_size.is_some_and(|min| size < min)
                || set.max_size.is_some_and(|max| size > max))
        {
            return true;
        }
        if let Some(after) = set.modified_after
            && modified.is_none_or(|t| (t.seconds, t.nanos) < (after.seconds, after.nanos))
        {
            return true;
        }
        if let Some(before) = set.modified_before
            && modified.is_none_or(|t| (t.seconds, t.nanos) > (before.seconds, before.nanos))
        {
            return true;
        }
        false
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

/// Whether a listing needs names or just IDs for comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ownership {
    /// Leave ownership out of the listing.
    #[default]
    Omit,
    /// Record IDs and look up names for transfer.
    Record,
    /// Record only local IDs for comparison.
    Compare,
}

/// Rules and the roots omitted from a single listing. A directory and
/// everything below it get one report, even in a flat bucket.
#[derive(Debug, Default)]
pub struct Selection {
    /// Shared rules for this walk.
    pub rules: Rules,
    /// Omitted paths relative to this root.
    pub excluded: BTreeSet<String>,
    /// Follow symbolic links when reading a source (`-L` / `--copy-links`).
    pub follow_links: bool,
    /// Record hard links among the selected regular files.
    pub hard_links: bool,
    /// Record portable user extended attributes.
    pub xattrs: bool,
    /// Record user and group for files and directories.
    pub owner: Ownership,
    /// Native dialect for an ACL scan, if requested.
    pub acls: Option<crate::artifact::AclKind>,
    /// How many folders deep to look when a place is read, if not all the
    /// way: with 1 at what lies in the folder itself. A place that says at
    /// once what is in all of it may give more.
    pub depth: Option<usize>,
    /// If all that is there is asked for, to be removed: the paths of what no
    /// copy can hold, such as a pipe, a link that leads out of the folder or
    /// the rest of a copy that was cut off. What earlier syncs took away is
    /// listed then like anything else.
    pub leftovers: Option<BTreeSet<String>>,
}

impl Selection {
    /// A file hidden by size or age on the source may still pass the same
    /// bounds on the destination. Never interpret that as a deletion.
    pub fn destination_rules(mut self) -> Rules {
        if self.rules.has_file_bounds()
            && !self.excluded.is_empty()
            && let Some(set) = &mut self.rules.0
        {
            Arc::make_mut(set)
                .protected
                .extend(self.excluded.iter().map(|p| p.to_lowercase()));
        }
        self.rules
    }

    /// Begin a new listing that keeps symbolic links as links.
    pub fn new(rules: &Rules) -> Self {
        Self::with_links(rules, false)
    }

    /// Begin a new source listing, optionally following symbolic links.
    pub fn with_links(rules: &Rules, follow_links: bool) -> Self {
        Self {
            rules: rules.clone(),
            excluded: BTreeSet::new(),
            follow_links,
            hard_links: false,
            xattrs: false,
            owner: Ownership::Omit,
            acls: None,
            depth: None,
            leftovers: None,
        }
    }

    /// Begin a listing of all that is there, to remove it.
    pub fn of_all(rules: &Rules) -> Self {
        Self {
            leftovers: Some(BTreeSet::new()),
            ..Self::new(rules)
        }
    }

    /// Note what no copy can hold, if that is asked for.
    pub fn leave_over(&mut self, path: &str) {
        if let Some(leftovers) = &mut self.leftovers {
            leftovers.insert(path.to_owned());
        }
    }

    /// Whether to look into the folder at `path`, and not only at it.
    pub fn looks_into(&self, path: &str) -> bool {
        self.depth.is_none_or(|most| depth(path) < most)
    }

    /// Ask before descending into a directory or opening a file.
    pub fn skip(&mut self, path: &str, directory: bool) -> bool {
        if !self.rules.excludes(path, directory) {
            return false;
        }
        self.excluded.insert(path.to_owned());
        true
    }

    /// Ask whether a regular file's size or modification time falls outside
    /// the configured bounds.
    pub fn skip_file(&mut self, path: &str, size: u64, modified: Option<Timestamp>) -> bool {
        if !self.rules.excludes_file(size, modified) {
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

/// Parse a byte size such as `512`, `10K`, `5MiB`, `1.5G` or `2MB`.
///
/// Bare suffixes (`K`, `M`, `G`, `T`, `P`) and IEC suffixes (`KiB`, `MiB`, …)
/// use powers of 1024, matching rsync and rclone; decimal suffixes (`KB`,
/// `MB`, `GB`, `TB`, `PB`) use powers of 1000.
///
/// # Errors
///
/// Returns an actionable message if `text` is empty, negative, overflows
/// `u64`, or uses an unknown unit.
pub fn parse_size(text: &str) -> Result<u64, String> {
    let trimmed = text.trim();
    let bad =
        || format!("Invalid size {text:?}. Give bytes or a unit such as 512K, 10M, 1.5GiB or 2MB.");
    if trimmed.is_empty() {
        return Err(bad());
    }
    let bytes = trimmed.as_bytes();
    let mut split = 0;
    let mut dot = false;
    while split < bytes.len() {
        let b = bytes[split];
        if b.is_ascii_digit() {
            split += 1;
        } else if b == b'.' && !dot {
            dot = true;
            split += 1;
        } else {
            break;
        }
    }
    let num = &trimmed[..split];
    let unit_str = trimmed[split..].trim();
    if num.is_empty() || num == "." {
        return Err(bad());
    }
    let (whole_str, frac_str) = num.split_once('.').unwrap_or((num, ""));
    let whole: u128 = if whole_str.is_empty() {
        0
    } else {
        whole_str.parse().map_err(|_| bad())?
    };
    let (mut frac, mut scale): (u128, u128) = (0, 1);
    for b in frac_str.bytes().take(9) {
        if !b.is_ascii_digit() {
            return Err(bad());
        }
        frac = frac * 10 + u128::from(b - b'0');
        scale *= 10;
    }
    let unit: u128 = match unit_str.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "ki" | "kib" => 1024,
        "kb" => 1_000,
        "m" | "mi" | "mib" => 1024_u128.pow(2),
        "mb" => 1_000_000,
        "g" | "gi" | "gib" => 1024_u128.pow(3),
        "gb" => 1_000_000_000,
        "t" | "ti" | "tib" => 1024_u128.pow(4),
        "tb" => 1_000_000_000_000,
        "p" | "pi" | "pib" => 1024_u128.pow(5),
        "pb" => 1_000_000_000_000_000,
        _ => return Err(bad()),
    };
    let major = whole.checked_mul(unit).ok_or_else(bad)?;
    let minor = frac.checked_mul(unit).ok_or_else(bad)? / scale;
    let total = major.checked_add(minor).ok_or_else(bad)?;
    u64::try_from(total).map_err(|_| bad())
}

/// Parse a bandwidth limit in bytes per second, accepting an optional `/s`
/// suffix (for example `500K`, `10M`, `10MB/s`).
///
/// # Errors
///
/// Rejects invalid sizes and zero rates.
pub fn parse_rate(text: &str) -> Result<u64, String> {
    let trimmed = text.trim();
    let stripped = trimmed
        .strip_suffix("/s")
        .or_else(|| trimmed.strip_suffix("/S"))
        .or_else(|| trimmed.strip_suffix("/sec"))
        .or_else(|| trimmed.strip_suffix("/SEC"))
        .unwrap_or(trimmed);
    let rate = parse_size(stripped).map_err(|_| {
        format!("Invalid bandwidth limit {text:?}. Use a rate such as 500K, 10M or 2MB/s.")
    })?;
    if rate == 0 {
        return Err("Bandwidth limit must be at least 1 byte/s (for example 500K or 10M).".into());
    }
    Ok(rate)
}

/// Parse an age or duration into whole seconds. Accepts plain seconds or
/// compound units `s`, `m`, `h`, `d`, `w`, `y` (for example `30s`, `1h30m`,
/// `7d`).
///
/// # Errors
///
/// Returns an actionable message if `text` is empty, overflows, or uses an
/// unknown unit.
pub fn parse_duration(text: &str) -> Result<u64, String> {
    let trimmed = text.trim();
    let bad = || {
        format!(
            "Invalid duration {text:?}. Use units s, m, h, d, w or y (for example 30s, 2h, 1h30m or 7d)."
        )
    };
    if trimmed.is_empty() {
        return Err(bad());
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<u64>().map_err(|_| bad());
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    let mut total: u64 = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start || i >= bytes.len() {
            return Err(bad());
        }
        let value: u64 = trimmed[start..i].parse().map_err(|_| bad())?;
        let mult: u64 = match bytes[i].to_ascii_lowercase() {
            b's' => 1,
            b'm' => 60,
            b'h' => 3_600,
            b'd' => 86_400,
            b'w' => 604_800,
            b'y' => 31_536_000,
            _ => return Err(bad()),
        };
        i += 1;
        let part = value.checked_mul(mult).ok_or_else(bad)?;
        total = total.checked_add(part).ok_or_else(bad)?;
    }
    Ok(total)
}

/// Normalize one relative path from `--files-from`.
///
/// # Errors
///
/// Rejects empty paths, parent traversal (`..`), and unsafe path components.
pub fn normalize_file_entry(raw: &str) -> Result<String, String> {
    let mut trimmed = raw.trim();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    trimmed = trimmed.trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(format!(
            "Entry {raw:?} in --files-from names nothing. Give a relative path such as `dir/file.txt`."
        ));
    }
    for part in trimmed.split('/') {
        if !is_safe_component(part) {
            return Err(format!(
                "Entry {raw:?} in --files-from has an invalid path component {part:?}."
            ));
        }
    }
    Ok(trimmed.to_owned())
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
