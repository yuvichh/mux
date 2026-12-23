//! A tree, made of the flat list a store of objects gives.
//!
//! A store of objects has no folders. It has names with `/` in them, and
//! nothing stops it holding `a` and `a/b` at once, a name with `..` in it,
//! or one no file system could take. A tree has rules: every entry lies in
//! a folder that is listed, no path is there twice, and every name is one
//! that means "one level down" on every system. [`folder`] is where the
//! one becomes the other, and says how much it had to leave out.
//!
//! Nothing here touches a store: what a place lists is handed in.

pub mod blocks;
pub mod fate;
pub mod nested;
pub mod numbered;
pub mod pinned;

use crate::artifact::path::parent_len;
use crate::artifact::{Entry, EntryKind, EntryMetadata, Timestamp, Tree};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;
use fate::Fate;

/// The permissions a file from a store is given: a store records none.
pub const FILE_MODE: u16 = 0o644;

/// The permissions a folder made for what a store holds is given.
pub const FOLDER_MODE: u16 = 0o755;

/// One thing a store lists under the place that was named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its path below the place, with `/` between names. One that ends in
    /// `/` is a folder that is there for its own sake, which is how a store
    /// holds a folder with nothing in it.
    pub path: String,
    /// Its size in bytes.
    pub size: u64,
    /// When it was last changed, if the store says.
    pub modified: Option<Timestamp>,
}

/// The tree that what a store lists describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    /// The entries, the root first and the rest in the order of their
    /// paths.
    pub entries: Vec<(Entry, EntryMetadata)>,
    /// For each entry, which of the things listed it is, by its place among
    /// them. `None` for a folder, which no one thing listed has to be.
    pub from: Vec<Option<usize>>,
    /// How many of the things listed were left out.
    pub left_out: usize,
}

/// Makes a tree of what a store lists.
///
/// Left out are a path that is not a safe one, a path that is there a
/// second time, and a file whose path is also a folder: of `a` and `a/b`
/// the folder is kept, because it is what holds more. Every folder on the
/// way to something with a safe path is listed, whether the store named it
/// or not. What comes back is always a tree that
/// [`Tree::new`](crate::artifact::Tree::new) takes.
///
/// What becomes of each thing is decided in [`fate`], which is proven.
/// Here it is told what it has to know, and what it says is done.
pub fn folder(listed: &[Listed]) -> Made {
    // First, what is a folder: whatever is listed as one, and every folder
    // on the way to a thing with a safe path.
    let mut folders: BTreeSet<&str> = BTreeSet::new();
    for item in listed {
        let stem = &item.path[..fate::unmarked(item.path.as_bytes())];
        // Whether a path is safe, and whether it is written as a folder,
        // does not hang on what else is listed.
        match fate::decide(item.path.as_bytes(), false, false) {
            Fate::Root | Fate::Unsafe => continue,
            Fate::Folder => {
                folders.insert(stem);
            }
            Fate::File | Fate::Twice | Fate::InTheWay => {}
        }
        let mut holder = parent_len(stem.as_bytes());
        while holder > 0 {
            folders.insert(&stem[..holder]);
            holder = parent_len(&stem.as_bytes()[..holder]);
        }
    }

    // Then each thing, in the order it was listed.
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut kept: Vec<(&str, Option<usize>)> = Vec::new();
    let mut left_out = 0;
    for (index, item) in listed.iter().enumerate() {
        let path = item.path.as_str();
        let (earlier, is_folder) = (seen.contains(path), folders.contains(path));
        let fate = fate::decide(path.as_bytes(), earlier, is_folder);
        left_out += usize::from(fate::is_left_out(fate));
        match fate {
            Fate::File => {
                kept.push((path, Some(index)));
                seen.insert(path);
            }
            // A file of this path has been listed now, whatever became of
            // it.
            Fate::Twice | Fate::InTheWay => {
                seen.insert(path);
            }
            Fate::Root | Fate::Folder | Fate::Unsafe => {}
        }
    }

    kept.extend(folders.into_iter().map(|path| (path, None)));
    // Paths compare byte by byte, which is the order a tree is in. The root
    // has the empty path, which comes before every other.
    kept.push(("", None));
    kept.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let mut made = Made {
        entries: Vec::with_capacity(kept.len()),
        from: Vec::with_capacity(kept.len()),
        left_out,
    };
    for (path, index) in kept {
        let file = index.and_then(|index| listed.get(index));
        let (kind, recorded) = match file {
            Some(file) => (
                EntryKind::File { size: file.size },
                EntryMetadata {
                    mode: FILE_MODE,
                    modified: file.modified,
                },
            ),
            None => (
                EntryKind::Directory,
                EntryMetadata {
                    mode: FOLDER_MODE,
                    modified: None,
                },
            ),
        };
        let entry = Entry {
            path: String::from(path),
            kind,
        };
        made.entries.push((entry, recorded));
        made.from.push(index);
    }
    made
}

/// Nesting depth of a relative path (`""` is 0, `"a"` is 1, `"a/b"` is 2).
pub fn depth(path: &str) -> usize {
    if path.is_empty() {
        0
    } else {
        path.bytes().filter(|&b| b == b'/').count() + 1
    }
}

/// Counts and total bytes of a tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// Total bytes across all regular files.
    pub bytes: u64,
    /// Number of regular files.
    pub files: u64,
    /// Number of subdirectories (excluding the root directory itself).
    pub folders: u64,
    /// Number of symbolic links.
    pub links: u64,
}

/// Summarizes the entries in `tree`.
pub fn summarize(tree: &Tree) -> Summary {
    let mut out = Summary::default();
    let skip = usize::from(!tree.is_file());
    for entry in tree.entries().iter().skip(skip) {
        match entry.kind {
            EntryKind::File { size } => {
                out.files += 1;
                out.bytes = out.bytes.saturating_add(size);
            }
            EntryKind::Directory => out.folders += 1,
            EntryKind::Symlink { .. } => out.links += 1,
        }
    }
    out
}

/// One rendered row of a tree listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeLine {
    /// Box-drawing prefix before the entry's basename.
    pub prefix: String,
    /// Basename of the entry.
    pub name: String,
    /// Index of this entry inside the [`Tree`].
    pub entry: usize,
}

/// Computes box-drawing lines for `tree`, optionally capped at `max_depth`
/// (1 shows immediate children of the root).
pub fn tree_lines(tree: &Tree, max_depth: Option<usize>) -> Vec<TreeLine> {
    if tree.is_file() {
        return Vec::new();
    }
    let mut children: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, entry) in tree.entries().iter().enumerate().skip(1) {
        if max_depth.is_some_and(|limit| depth(&entry.path) > limit) {
            continue;
        }
        let parent = &entry.path[..parent_len(entry.path.as_bytes())];
        children.entry(parent).or_default().push(idx);
    }
    let mut out = Vec::new();
    let mut ancestors = Vec::new();
    collect_tree_lines(tree, &children, "", &mut ancestors, &mut out);
    out
}

fn collect_tree_lines(
    tree: &Tree,
    children: &BTreeMap<&str, Vec<usize>>,
    parent: &str,
    ancestors: &mut Vec<bool>,
    out: &mut Vec<TreeLine>,
) {
    let Some(list) = children.get(parent) else {
        return;
    };
    for (pos, &idx) in list.iter().enumerate() {
        let is_last = pos + 1 == list.len();
        let mut prefix = String::new();
        for &has_more in ancestors.iter() {
            prefix.push_str(if has_more { "│   " } else { "    " });
        }
        prefix.push_str(if is_last { "└── " } else { "├── " });
        let entry = &tree.entries()[idx];
        let name = entry
            .path
            .rsplit('/')
            .next()
            .unwrap_or(entry.path.as_str())
            .into();
        out.push(TreeLine {
            prefix,
            name,
            entry: idx,
        });
        if entry.kind == EntryKind::Directory {
            ancestors.push(!is_last);
            collect_tree_lines(tree, children, &entry.path, ancestors, out);
            ancestors.pop();
        }
    }
}

/// Returns entry indices of `tree` to remove in bottom-up order (children
/// before parents), protecting every path in `excluded` and every ancestor
/// directory that holds one. When `include_root` is true, the root directory
/// itself is removed if nothing inside it was excluded.
pub fn removable(tree: &Tree, excluded: &BTreeSet<String>, include_root: bool) -> Vec<usize> {
    let mut protected = BTreeSet::new();
    for path in excluded {
        let lower = path.to_lowercase();
        for (i, _) in lower.match_indices('/') {
            protected.insert(lower[..i].into());
        }
        protected.insert(lower);
    }
    let mut order = Vec::new();
    for (idx, entry) in tree.entries().iter().enumerate().rev() {
        if idx == 0 {
            if excluded.is_empty() && (tree.is_file() || include_root) {
                order.push(0);
            }
            continue;
        }
        if protected.contains(&entry.path.to_lowercase()) {
            continue;
        }
        order.push(idx);
    }
    order
}

/// Puts the entries `picked` of `tree` into rounds. What is in one round can be
/// removed at the same time, once the rounds before it are done: first all that
/// is no folder, and then the folders, those that lie deepest first.
pub fn rounds(tree: &Tree, picked: impl IntoIterator<Item = usize>) -> Vec<Vec<usize>> {
    let mut files = Vec::new();
    let mut folders: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for at in picked {
        let entry = &tree.entries()[at];
        if entry.kind == EntryKind::Directory {
            let names = entry.path.split('/').filter(|name| !name.is_empty());
            folders.entry(names.count()).or_default().push(at);
        } else {
            files.push(at);
        }
    }
    let rounds = core::iter::once(files).chain(folders.into_values().rev());
    rounds.filter(|round| !round.is_empty()).collect()
}

/// The folders that `paths` lie in, the outermost first. Those in one round can
/// be made at the same time, once the rounds before it are done.
pub fn folders_above<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<BTreeSet<&'a str>> {
    let mut rounds: Vec<BTreeSet<&str>> = Vec::new();
    for path in paths {
        for (depth, (end, _)) in path.match_indices('/').enumerate() {
            if rounds.len() == depth {
                rounds.push(BTreeSet::new());
            }
            rounds[depth].insert(&path[..end]);
        }
    }
    rounds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::{MIN_CHUNK_SIZE, Tree};

    fn listed(path: &str, size: u64) -> Listed {
        Listed {
            path: path.into(),
            size,
            modified: None,
        }
    }

    /// The paths and kinds of what `folder` makes, as short text.
    fn shape(list: &[(&str, u64)]) -> (Vec<String>, usize) {
        let list = list
            .iter()
            .map(|(path, size)| listed(path, *size))
            .collect();
        let list: Vec<Listed> = list;
        let made = folder(&list);
        Tree::new("name", MIN_CHUNK_SIZE, made.entries.clone()).expect("a tree");
        for (entry, from) in made.entries.iter().zip(&made.from) {
            // A file is the thing listed that it is said to be.
            let listed = from.map(|index| (list[index].path.as_str(), list[index].size));
            let file = match entry.0.kind {
                EntryKind::File { size } => Some((entry.0.path.as_str(), size)),
                _ => None,
            };
            assert_eq!(listed, file);
        }
        let left_out = made.left_out;
        let shape = made
            .entries
            .iter()
            .map(|(entry, _)| match entry.kind {
                EntryKind::File { size } => format!("{} {size}", entry.path),
                EntryKind::Directory => format!("{}/", entry.path),
                EntryKind::Symlink { .. } => unreachable!("a store holds no links"),
            })
            .collect();
        (shape, left_out)
    }

    #[test]
    fn nothing_listed_is_an_empty_folder() {
        assert_eq!(shape(&[]), (vec!["/".to_owned()], 0));
    }

    #[test]
    fn the_folders_on_the_way_are_listed_and_all_is_in_order() {
        let (made, left_out) = shape(&[("b/c/d.txt", 3), ("a.txt", 1), ("b/a.txt", 2), ("B", 9)]);
        assert_eq!(
            made,
            [
                "/",
                "B 9",
                "a.txt 1",
                "b/",
                "b/a.txt 2",
                "b/c/",
                "b/c/d.txt 3"
            ]
        );
        assert_eq!(left_out, 0);
    }

    #[test]
    fn a_folder_that_is_there_for_its_own_sake_is_kept() {
        let (made, left_out) = shape(&[("empty/", 0), ("deep/er/", 0), ("/", 0)]);
        assert_eq!(made, ["/", "deep/", "deep/er/", "empty/"]);
        assert_eq!(left_out, 0);
    }

    #[test]
    fn a_file_gives_way_to_a_folder_of_its_name() {
        let (made, left_out) = shape(&[("a", 5), ("a/b", 1), ("c/", 0), ("c", 7)]);
        assert_eq!(made, ["/", "a/", "a/b 1", "c/"]);
        assert_eq!(left_out, 2);
    }

    #[test]
    fn what_no_tree_may_hold_is_left_out_and_counted() {
        let (made, left_out) = shape(&[
            ("ok", 1),
            ("../up", 1),
            ("a//b", 1),
            ("/rooted", 1),
            ("dot/./x", 1),
            ("half.mux-part", 1),
            ("c:d", 1),
            ("back\\slash", 1),
            ("ok", 2),
        ]);
        assert_eq!(made, ["/", "ok 1"]);
        assert_eq!(left_out, 8);
    }

    #[test]
    fn a_time_the_store_gives_is_recorded_for_the_file() {
        let at = Timestamp {
            seconds: 1_700_000_000,
            nanos: 5,
        };
        let entries = folder(&[Listed {
            path: "dir/file".into(),
            size: 1,
            modified: Some(at),
        }])
        .entries;
        assert_eq!(
            entries[1].1,
            EntryMetadata {
                mode: FOLDER_MODE,
                modified: None
            }
        );
        assert_eq!(
            entries[2].1,
            EntryMetadata {
                mode: FILE_MODE,
                modified: Some(at)
            }
        );
    }

    #[test]
    fn depth_summary_tree_lines_and_removable_work_together() {
        let made = folder(&[
            listed("a.txt", 10),
            listed("dir/keep.txt", 4),
            listed("dir/sub/drop.log", 7),
            listed("empty/", 0),
        ]);
        let tree = Tree::new("root", MIN_CHUNK_SIZE, made.entries).unwrap();
        assert_eq!(depth(""), 0);
        assert_eq!(depth("a.txt"), 1);
        assert_eq!(depth("dir/sub/drop.log"), 3);

        assert_eq!(
            summarize(&tree),
            Summary {
                bytes: 21,
                files: 3,
                folders: 3,
                links: 0,
            }
        );

        let shallow: Vec<String> = tree_lines(&tree, Some(1))
            .into_iter()
            .map(|l| format!("{}{}", l.prefix, l.name))
            .collect();
        assert_eq!(shallow, ["├── a.txt", "├── dir", "└── empty"]);

        let full: Vec<String> = tree_lines(&tree, None)
            .into_iter()
            .map(|l| format!("{}{}", l.prefix, l.name))
            .collect();
        assert_eq!(
            full,
            [
                "├── a.txt",
                "├── dir",
                "│   ├── keep.txt",
                "│   └── sub",
                "│       └── drop.log",
                "└── empty",
            ]
        );

        // With no exclusions, removable yields deepest entries first and ends at root (0).
        let all: Vec<&str> = removable(&tree, &BTreeSet::new(), true)
            .into_iter()
            .map(|i| tree.entries()[i].path.as_str())
            .collect();
        assert_eq!(
            all,
            [
                "empty",
                "dir/sub/drop.log",
                "dir/sub",
                "dir/keep.txt",
                "dir",
                "a.txt",
                ""
            ]
        );

        // With dir/sub/kept and dir/keep.txt protected, both the present entry
        // and every ancestor directory (dir/sub, dir, root) are preserved.
        let excluded = BTreeSet::from(["dir/sub/kept".into(), "dir/keep.txt".into()]);
        let filtered: Vec<&str> = removable(&tree, &excluded, true)
            .into_iter()
            .map(|i| tree.entries()[i].path.as_str())
            .collect();
        assert_eq!(filtered, ["empty", "dir/sub/drop.log", "a.txt"]);
    }
}
