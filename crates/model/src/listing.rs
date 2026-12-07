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

use crate::artifact::path::is_safe_path;
use crate::artifact::{Entry, EntryKind, EntryMetadata, Timestamp};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;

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
/// way to something that is kept is listed, whether the store named it or
/// not. What comes back is always a tree that
/// [`Tree::new`](crate::artifact::Tree::new) takes.
pub fn folder(listed: &[Listed]) -> Made {
    let mut files: BTreeMap<&str, usize> = BTreeMap::new();
    let mut folders: BTreeSet<&str> = BTreeSet::new();
    let mut left_out = 0;

    for (index, item) in listed.iter().enumerate() {
        let (path, is_folder) = match item.path.strip_suffix('/') {
            Some(path) => (path, true),
            None => (item.path.as_str(), false),
        };
        // The place itself, listed as a folder: it is the root.
        if path.is_empty() && is_folder {
            continue;
        }
        if !is_safe_path(path.as_bytes()) {
            left_out += 1;
            continue;
        }
        let mut at = 0;
        while let Some(slash) = path[at..].find('/') {
            folders.insert(&path[..at + slash]);
            at += slash + 1;
        }
        if is_folder {
            folders.insert(path);
        } else if files.contains_key(path) {
            // The first of two is the one that is kept.
            left_out += 1;
        } else {
            files.insert(path, index);
        }
    }
    // A file gives way to a folder of its name.
    let before = files.len();
    files.retain(|path, _| !folders.contains(path));
    left_out += before - files.len();

    let mut kept: Vec<(&str, Option<usize>)> =
        folders.into_iter().map(|path| (path, None)).collect();
    kept.extend(files.into_iter().map(|(path, index)| (path, Some(index))));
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
}
