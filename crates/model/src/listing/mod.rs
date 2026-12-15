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

pub mod fate;

use crate::artifact::path::parent_len;
use crate::artifact::{Entry, EntryKind, EntryMetadata, Timestamp};
use alloc::collections::BTreeSet;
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
