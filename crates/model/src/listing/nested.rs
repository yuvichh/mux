//! A tree as it is walked by name: what lies in each folder, and where a
//! path or a link leads. It can be kept up with what is changed in the
//! place it is of, without listing that again.

use crate::artifact::path::parent_len;
use crate::artifact::{Entry, EntryKind, EntryMetadata, Tree};
use crate::listing::blocks::Blocks;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

/// How many links are followed on the way to one entry, which is as many as
/// Linux follows. It is what ends a walk along links that lead in a circle.
const MOST_LINKS: usize = 40;

/// Whether a link with this target cannot lead out of the place, whatever
/// else is in it and wherever the links there lead. The link lies `depth`
/// names below the top.
///
/// Every `..` has to come first, and there may be no more of them than there
/// are folders above the link. Those are folders and no links, for the link
/// lies in them. After a name `..` could lead anywhere: the name may be that
/// of a link.
pub fn leads_down(target: &str, depth: usize) -> bool {
    let up = target.split('/').take_while(|name| *name == "..").count();
    let mut names = target.split('/').skip(up);
    !target.starts_with('/') && up < depth && names.all(|name| name != "..")
}

/// A tree, and which of its entries lie in which.
///
/// An entry is known by a number, which is its place in the tree. What is
/// put into it later is counted on from there. A number is never used
/// again, so one that was cut out stands for what it stood for. A copy
/// shares with the one it is of whatever is the same in both.
#[derive(Debug, Clone)]
pub struct Nested {
    tree: Arc<Tree>,
    /// What was put in since, each under its path in the whole.
    later: Blocks<(Entry, EntryMetadata)>,
    /// What lies in each entry, which is nothing but in a folder.
    children: Blocks<Vec<usize>>,
    /// The folder each entry lies in. The root is said to lie in itself.
    holder: Blocks<usize>,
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
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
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
            children.get_mut(last.1)?.push(index);
        }
        Some(Self {
            tree,
            later: Blocks::default(),
            children: children.into_iter().collect(),
            holder: holder.into_iter().collect(),
        })
    }

    /// The tree as it was listed, without what was changed since.
    pub fn tree(&self) -> &Arc<Tree> {
        &self.tree
    }

    /// The entry of this number.
    pub fn entry(&self, entry: usize) -> Option<&Entry> {
        let listed = self.tree.entries();
        match entry.checked_sub(listed.len()) {
            None => listed.get(entry),
            Some(later) => self.later.get(later).map(|(entry, _)| entry),
        }
    }

    /// What is recorded about the entry of this number.
    pub fn metadata(&self, entry: usize) -> Option<EntryMetadata> {
        match entry.checked_sub(self.tree.entries().len()) {
            None => self.tree.metadata(entry),
            Some(later) => self.later.get(later).map(|(_, metadata)| *metadata),
        }
    }

    /// Takes `entry` out, with all that lies in it. The root stays.
    pub fn cut(&mut self, entry: usize) {
        if let Some(folder) = self.holder(entry)
            && let Some(children) = self.children.get_mut(folder)
        {
            children.retain(|&child| child != entry);
        }
    }

    /// Puts what `tree` holds into `folder` under `name`, in the place of
    /// what is there. Gives the number its root has from then on, and each
    /// other entry of it follows in the order they have there.
    ///
    /// `None`, and nothing is changed, if there is no such folder or if
    /// something in `tree` lies in a folder that it does not list.
    pub fn put(&mut self, folder: usize, name: &str, tree: Arc<Tree>) -> Option<usize> {
        let holder = self.entry(folder)?;
        if !matches!(holder.kind, EntryKind::Directory) {
            return None;
        }
        let mut root = holder.path.clone();
        if !root.is_empty() {
            root.push('/');
        }
        root.push_str(name);
        let new = Self::of(tree)?;
        let entries = new.tree.entries().iter().enumerate();
        let later: Option<Vec<_>> = entries
            .map(|(index, entry)| {
                let mut path = root.clone();
                if !entry.path.is_empty() {
                    path.push('/');
                    path.push_str(&entry.path);
                }
                let kind = entry.kind.clone();
                Some((Entry { path, kind }, new.tree.metadata(index)?))
            })
            .collect();
        let later = later?;
        if let Some(old) = self.child(folder, name) {
            self.cut(old);
        }
        let first = self.holder.len();
        for (index, entry) in later.into_iter().enumerate() {
            self.later.push(entry);
            self.holder
                .push(first + new.holder(index).unwrap_or_default());
            let children = new.children(index).iter();
            self.children
                .push(children.map(|child| first + child).collect());
        }
        if let Some(holder) = self.holder.get_mut(first) {
            *holder = folder;
        }
        let siblings = self.children(folder);
        let at = siblings.partition_point(|&child| self.name(child) < name);
        self.children.get_mut(folder)?.insert(at, first);
        Some(first)
    }

    /// What lies in `folder`, in the order of the names.
    pub fn children(&self, folder: usize) -> &[usize] {
        self.children.get(folder).map_or(&[], Vec::as_slice)
    }

    /// The folder `entry` lies in. The root lies in itself.
    pub fn holder(&self, entry: usize) -> Option<usize> {
        self.holder.get(entry).copied()
    }

    /// The last part of the path of `entry`. Empty for the root.
    pub fn name(&self, entry: usize) -> &str {
        let path = self.entry(entry).map_or("", |e| &e.path);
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
            match self.entry(next).map(|entry| &entry.kind) {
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
pub(super) mod tests {
    use super::*;
    use crate::artifact::{Entry, EntryMetadata, MIN_CHUNK_SIZE};
    use alloc::string::String;

    /// A tree of these paths: one that ends in `/` is a folder, and one with
    /// ` -> ` in it is a link.
    pub(in crate::listing) fn nested(paths: &[&str]) -> Nested {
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

    /// All that can be reached, each with the path it is said to have.
    fn all_of(nested: &Nested) -> Vec<String> {
        let mut all = Vec::new();
        let mut ahead = vec![(0, String::new())];
        while let Some((folder, path)) = ahead.pop() {
            for &child in nested.children(folder) {
                let mut path = path.clone();
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(nested.name(child));
                assert_eq!(nested.entry(child).expect("it is there").path, path);
                assert_eq!(nested.holder(child), Some(folder));
                assert_eq!(nested.child(folder, nested.name(child)), Some(child));
                ahead.push((child, path.clone()));
                all.push(path);
            }
        }
        all.sort();
        all
    }

    #[test]
    fn what_is_put_in_is_found_and_what_is_cut_out_is_not() {
        let mut tree = nested(&[
            "a/",
            "a/x",
            "b/",
            "b/deep/",
            "b/deep/y",
            "c",
            "way -> b/new",
        ]);
        assert_eq!(tree.walk(0, "way"), Leads::Nowhere);
        let Leads::To(b) = tree.walk(0, "b") else {
            panic!("it is there")
        };
        let more = nested(&["one", "sub/", "sub/up -> ../one", "sub/z"]);
        let first = tree.put(b, "new", more.tree().clone()).expect("a folder");
        assert_eq!(tree.walk(0, "way"), Leads::To(first));
        assert_eq!(tree.name(first), "new");
        let Leads::To(c) = tree.walk(0, "c") else {
            panic!("it is there")
        };
        assert_eq!(tree.walk(0, "way/sub/up"), tree.walk(first, "one"));
        assert_eq!(tree.walk(0, "way/sub/../../../c"), Leads::To(c));
        let all = [
            "a",
            "a/x",
            "b",
            "b/deep",
            "b/deep/y",
            "b/new",
            "b/new/one",
            "b/new/sub",
            "b/new/sub/up",
            "b/new/sub/z",
            "c",
            "way",
        ];
        assert_eq!(all_of(&tree), all);

        // In the place of a folder that was put in, and into it.
        let file = Tree::new("f", MIN_CHUNK_SIZE, {
            let kind = EntryKind::File { size: 7 };
            let path = String::new();
            let at = crate::artifact::Timestamp {
                seconds: 5,
                nanos: 0,
            };
            vec![(
                Entry { path, kind },
                EntryMetadata {
                    mode: 0o600,
                    modified: Some(at),
                },
            )]
        });
        let file = Arc::new(file.expect("a tree"));
        let again = tree.put(b, "new", file.clone()).expect("a folder");
        assert_eq!(tree.entry(again).map(Entry::size), Some(7));
        assert_eq!(tree.metadata(again).map(|m| m.mode), Some(0o600));
        assert_eq!(tree.walk(0, "b/new/one"), Leads::Nowhere);
        assert_eq!(tree.put(again, "x", file.clone()), None);
        assert_eq!(tree.put(99, "x", file.clone()), None);
        tree.put(0, "aa", file).expect("a folder");
        tree.cut(b);
        tree.cut(0);
        assert_eq!(all_of(&tree), ["a", "a/x", "aa", "c", "way"]);
        assert_eq!(tree.walk(0, "way"), Leads::Nowhere);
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

    #[test]
    fn a_link_leads_down_if_it_goes_up_first_and_not_too_far() {
        for (target, depth) in [("a", 1), ("a/b", 1), ("../a", 2), ("../..", 3), ("..", 2)] {
            assert!(leads_down(target, depth), "{target}");
        }
        for (target, depth) in [
            ("..", 1),
            ("../a", 1),
            ("../../a", 2),
            ("a/../b", 3),
            ("/a", 9),
        ] {
            assert!(!leads_down(target, depth), "{target}");
        }
    }

    /// Follows `path` as a system does, for as long as `left` lasts. Gives
    /// where it leads, or whether it left the tree.
    fn follow(tree: &Nested, folder: usize, path: &str, left: &mut u32) -> Result<usize, bool> {
        let mut here = folder;
        for name in path.split('/') {
            *left = left.checked_sub(1).ok_or(false)?;
            if name == ".." {
                if here == 0 {
                    return Err(true);
                }
                here = tree.holder(here).ok_or(false)?;
                continue;
            }
            let next = tree.child(here, name).ok_or(false)?;
            here = match &tree.entry(next).ok_or(false)?.kind {
                EntryKind::Symlink { target } => follow(tree, here, target, left)?,
                _ => next,
            };
        }
        Ok(here)
    }

    use proptest::prelude::*;

    proptest! {
        /// Links that each lead down lead nobody out of the place together.
        #[cfg_attr(miri, ignore = "proptest looks for files, and there is no unsafe code here")]
        #[test]
        fn links_that_lead_down_never_lead_out(
            links in prop::collection::btree_map(
                prop::sample::select(vec!["l", "m", "a/l", "a/m", "a/b/l", "a/b/c/l", "a/b/c/m"]),
                prop::collection::vec(prop::sample::select(vec!["..", "a", "b", "c", "l", "m"]), 1..5),
                0..7,
            )
        ) {
            let mut paths = vec!["a/".into(), "a/b/".into(), "a/b/c/".into(), "a/b/c/a".into()];
            for (path, target) in links {
                let target = target.join("/");
                if leads_down(&target, path.split('/').count()) {
                    paths.push(alloc::format!("{path} -> {target}"));
                }
            }
            let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
            let tree = nested(&paths);
            for (number, entry) in tree.tree().entries().iter().enumerate() {
                if let EntryKind::Symlink { target } = &entry.kind {
                    let from = tree.holder(number).unwrap();
                    prop_assert_ne!(follow(&tree, from, target, &mut 500), Err(true));
                }
            }
        }
    }
}
