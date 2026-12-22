//! A tree as it is walked by name: what lies in each folder, and where a
//! path or a link leads.

use crate::artifact::path::parent_len;
use crate::artifact::{EntryKind, Tree};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

/// How many links are followed on the way to one entry, which is as many as
/// Linux follows. It is what ends a walk along links that lead in a circle.
const MOST_LINKS: usize = 40;

/// A tree, and which of its entries lie in which.
#[derive(Debug, Clone)]
pub struct Nested {
    tree: Arc<Tree>,
    children: BTreeMap<usize, Vec<usize>>,
    /// The folder each entry lies in. The root is said to lie in itself.
    holder: Vec<usize>,
}

/// Where a path leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leads {
    /// To this entry, which is no link.
    To(usize),
    /// To nothing that is in the tree.
    Nowhere,
    /// Out of the tree, or through more links than are followed.
    Out,
}

impl Nested {
    /// Sorts out what lies where. `None` if an entry lies in no folder that
    /// is listed.
    pub fn of(tree: Arc<Tree>) -> Option<Self> {
        let entries = tree.entries();
        let mut children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut holder = vec![0];
        // Most entries lie in the folder that the one before them lies in.
        let mut last = ("", 0);
        for (index, entry) in entries.iter().enumerate().skip(1) {
            let folder = &entry.path[..parent_len(entry.path.as_bytes())];
            if folder != last.0 {
                // Entries are in the order of their paths, byte by byte.
                let at = entries.binary_search_by(|e| e.path.as_str().cmp(folder));
                last = (folder, at.ok()?);
            }
            holder.push(last.1);
            children.entry(last.1).or_default().push(index);
        }
        Some(Self {
            tree,
            children,
            holder,
        })
    }

    /// The tree itself.
    pub fn tree(&self) -> &Arc<Tree> {
        &self.tree
    }

    /// What lies in `folder`, in the order of the names.
    pub fn children(&self, folder: usize) -> &[usize] {
        self.children.get(&folder).map_or(&[], Vec::as_slice)
    }

    /// The folder `entry` lies in. The root lies in itself.
    pub fn holder(&self, entry: usize) -> Option<usize> {
        self.holder.get(entry).copied()
    }

    /// The last part of the path of `entry`. Empty for the root.
    pub fn name(&self, entry: usize) -> &str {
        let path = self.tree.entries().get(entry).map_or("", |e| &e.path);
        path.rsplit('/').next().unwrap_or(path)
    }

    /// What lies in `folder` under `name`. A link is found as itself.
    pub fn child(&self, folder: usize, name: &str) -> Option<usize> {
        let children = self.children(folder);
        let at = children.binary_search_by(|&i| self.name(i).cmp(name));
        children.get(at.ok()?).copied()
    }

    /// Where `path` leads from `folder`, with every link on the way
    /// followed, and the one it may end at too.
    ///
    /// Each link is expanded where it is met, as a system does it. So a
    /// link to a folder further up can make a `..` after it leave the tree,
    /// though each of the two alone would not.
    pub fn walk(&self, folder: usize, path: &str) -> Leads {
        let mut here = folder;
        let mut ahead = vec![path.split('/')];
        let mut followed = 0;
        while let Some(parts) = ahead.last_mut() {
            let Some(name) = parts.next() else {
                ahead.pop();
                continue;
            };
            if name.is_empty() || name == "." {
                continue;
            }
            if name == ".." {
                match self.holder(here) {
                    Some(up) if here != 0 => here = up,
                    _ => return Leads::Out,
                }
                continue;
            }
            let Some(next) = self.child(here, name) else {
                return Leads::Nowhere;
            };
            match self.tree.entries().get(next).map(|entry| &entry.kind) {
                Some(EntryKind::Directory) => here = next,
                Some(EntryKind::File { .. }) => {
                    // Nothing lies in a file.
                    let is_last = ahead.iter_mut().all(|parts| parts.next().is_none());
                    return if is_last {
                        Leads::To(next)
                    } else {
                        Leads::Nowhere
                    };
                }
                Some(EntryKind::Symlink { target }) => {
                    followed += 1;
                    if followed > MOST_LINKS {
                        return Leads::Out;
                    }
                    ahead.push(target.split('/'));
                }
                None => return Leads::Nowhere,
            }
        }
        Leads::To(here)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::{Entry, EntryMetadata, MIN_CHUNK_SIZE};
    use alloc::string::String;

    /// A tree of these paths: one that ends in `/` is a folder, and one with
    /// ` -> ` in it is a link.
    fn nested(paths: &[&str]) -> Nested {
        let entry = |path: &&str| {
            let (path, kind) = if let Some((path, target)) = path.split_once(" -> ") {
                let target = String::from(target);
                (path, EntryKind::Symlink { target })
            } else if let Some(path) = path.strip_suffix('/') {
                (path, EntryKind::Directory)
            } else {
                (*path, EntryKind::File { size: 1 })
            };
            let recorded = EntryMetadata {
                mode: if matches!(kind, EntryKind::Symlink { .. }) {
                    crate::artifact::PERMISSION_BITS
                } else {
                    0o755
                },
                modified: None,
            };
            let path = path.into();
            (Entry { path, kind }, recorded)
        };
        let mut entries: Vec<_> = paths.iter().map(entry).collect();
        entries.push(entry(&"/"));
        entries.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        let tree = Tree::new("root", MIN_CHUNK_SIZE, entries).expect("a tree");
        Nested::of(Arc::new(tree)).expect("every folder is listed")
    }

    fn at(nested: &Nested, path: &str) -> Leads {
        let entries = nested.tree().entries();
        let found = entries.iter().position(|entry| entry.path == path);
        Leads::To(found.expect("the path is in the tree"))
    }

    #[test]
    fn a_folder_holds_what_lies_right_below_it() {
        // `a-b` and `a.c` sort between `a` and what lies in `a`.
        let tree = nested(&["a/", "a-b", "a.c/", "a.c/x", "a/x", "a/y/", "a/y/z"]);
        let names = |folder| -> Vec<&str> {
            let children = tree.children(folder).iter();
            children.map(|&child| tree.name(child)).collect()
        };
        assert_eq!(names(0), ["a", "a-b", "a.c"]);
        let a = tree.child(0, "a").expect("it is there");
        assert_eq!(names(a), ["x", "y"]);
        assert_eq!(tree.holder(a), Some(0));
        assert_eq!(tree.holder(0), Some(0));
        let x = tree.child(a, "x").expect("it is there");
        assert_eq!((tree.holder(x), tree.children(x)), (Some(a), &[][..]));
        assert_eq!(tree.child(0, "x"), None);
        assert_eq!(tree.name(0), "");
        assert_eq!(tree.holder(99), None);
    }

    #[test]
    fn a_path_leads_to_what_it_names() {
        let tree = nested(&["a/", "a/x", "b"]);
        assert_eq!(tree.walk(0, ""), Leads::To(0));
        assert_eq!(tree.walk(0, "a/x"), at(&tree, "a/x"));
        assert_eq!(tree.walk(0, "a/../b"), at(&tree, "b"));
        assert_eq!(tree.walk(0, "a//./x"), at(&tree, "a/x"));
        for nowhere in ["c", "a/c", "b/x", "b/.."] {
            assert_eq!(tree.walk(0, nowhere), Leads::Nowhere, "{nowhere}");
        }
        for out in ["..", "a/../..", "a/../../a"] {
            assert_eq!(tree.walk(0, out), Leads::Out, "{out}");
        }
    }

    #[test]
    fn links_are_followed_where_they_are_met() {
        let tree = nested(&[
            "deep/",
            "deep/up -> ..",
            "deep/x",
            "latest -> deep",
            "safe -> latest/up/latest/x",
            "gone -> deep/none",
            "past -> deep/x/more",
            "leaves -> deep/up/../x",
            "loop -> loop",
        ]);
        assert_eq!(tree.walk(0, "latest"), at(&tree, "deep"));
        assert_eq!(tree.walk(0, "safe"), at(&tree, "deep/x"));
        assert_eq!(tree.walk(0, "gone"), Leads::Nowhere);
        assert_eq!(tree.walk(0, "past"), Leads::Nowhere);
        assert_eq!(tree.walk(0, "safe/more"), Leads::Nowhere);
        assert_eq!(tree.walk(0, "leaves"), Leads::Out);
        assert_eq!(tree.walk(0, "loop"), Leads::Out);
    }

    #[test]
    fn as_many_links_are_followed_as_linux_follows() {
        let mut paths: Vec<String> = (1..=MOST_LINKS + 1)
            .map(|n| alloc::format!("l{n} -> l{}", n - 1))
            .collect();
        paths.push("l0".into());
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        let tree = nested(&paths);
        assert_eq!(tree.walk(0, "l40"), at(&tree, "l0"));
        assert_eq!(tree.walk(0, "l41"), Leads::Out);
    }
}
