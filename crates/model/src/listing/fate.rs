//! What becomes of one thing a store lists.
//!
//! A store of objects lists names, and [`super::folder`] makes a tree of
//! them. For each name it asks here what becomes of it. This module is
//! that decision and nothing else. It is translated to Lean and proven
//! (see `proofs/`), so it is written plainly. It is shown one path. What
//! else is listed it is told: whoever calls it has looked.

use crate::artifact::path::is_safe_path;

/// What becomes of one thing that is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// It is the place that was listed, named as a folder: the root of
    /// the tree.
    Root,
    /// It is a folder of the tree.
    Folder,
    /// It is a file of the tree.
    File,
    /// It is left out: its path is not one a tree may hold.
    Unsafe,
    /// It is left out: an earlier thing listed is a file of the same path.
    Twice,
    /// It is left out: its path is also a folder, which holds more.
    InTheWay,
}

/// How long `path` is without the `/` at its end that marks a folder: one
/// byte less if it ends with one, and as long as it is if not.
pub fn unmarked(path: &[u8]) -> usize {
    let len = path.len();
    if len > 0 && path[len - 1] == b'/' {
        len - 1
    } else {
        len
    }
}

/// What becomes of the thing listed at `path`.
///
/// `earlier` says that an earlier thing listed is a file of this path.
/// `folder` says that this path is also a folder: something that is kept
/// lies below it, or is listed as a folder of this path.
pub fn decide(path: &[u8], earlier: bool, folder: bool) -> Fate {
    let stem = unmarked(path);
    let marked = stem < path.len();
    if marked && stem == 0 {
        return Fate::Root;
    }
    if !is_safe_path(&path[0..stem]) {
        return Fate::Unsafe;
    }
    if marked {
        Fate::Folder
    } else if earlier {
        Fate::Twice
    } else if folder {
        Fate::InTheWay
    } else {
        Fate::File
    }
}

/// Whether a thing of this fate is left out of the tree, and counted.
pub fn is_left_out(fate: Fate) -> bool {
    matches!(fate, Fate::Unsafe | Fate::Twice | Fate::InTheWay)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fate(path: &str, earlier: bool, folder: bool) -> Fate {
        decide(path.as_bytes(), earlier, folder)
    }

    #[test]
    fn a_slash_at_the_end_marks_a_folder_and_only_one_is_taken_off() {
        assert_eq!(unmarked(b""), 0);
        assert_eq!(unmarked(b"a"), 1);
        assert_eq!(unmarked(b"a/"), 1);
        assert_eq!(unmarked(b"a//"), 2);
        assert_eq!(unmarked(b"/"), 0);
    }

    #[test]
    fn a_safe_path_is_a_file_or_a_folder_as_it_is_written() {
        assert_eq!(fate("a/b.txt", false, false), Fate::File);
        assert_eq!(fate("a/b/", false, false), Fate::Folder);
        // A folder is one however often it is named, and whatever is below.
        assert_eq!(fate("a/b/", true, true), Fate::Folder);
        assert_eq!(fate("/", false, false), Fate::Root);
    }

    #[test]
    fn what_no_tree_may_hold_is_left_out_whatever_else_is_listed() {
        for path in [
            "",
            "..",
            "a/../b",
            "a//",
            "a//b",
            "/a",
            "c:d",
            "x.mux-part",
            "//",
        ] {
            for (earlier, folder) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(fate(path, earlier, folder), Fate::Unsafe, "{path:?}");
            }
        }
    }

    #[test]
    fn a_file_gives_way_to_an_earlier_one_and_to_a_folder() {
        assert_eq!(fate("a", true, false), Fate::Twice);
        assert_eq!(fate("a", false, true), Fate::InTheWay);
        // Of two reasons the first is given: it was listed before.
        assert_eq!(fate("a", true, true), Fate::Twice);
    }

    #[test]
    fn what_is_left_out_is_what_is_neither_kept_nor_the_root() {
        for kept in [Fate::Root, Fate::Folder, Fate::File] {
            assert!(!is_left_out(kept));
        }
        for left_out in [Fate::Unsafe, Fate::Twice, Fate::InTheWay] {
            assert!(is_left_out(left_out));
        }
    }
}
