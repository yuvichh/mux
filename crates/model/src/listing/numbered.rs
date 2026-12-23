//! What is in a place that is mounted: entries that keep their numbers while
//! they are renamed, moved and written to.
//!
//! A system knows a file it has open by a number and not by its name. So
//! here an entry knows its name and the folder it lies in, and its path is
//! put together when it is asked for: whatever is above it may be renamed.

use crate::artifact::{EntryKind, EntryMetadata};
use crate::listing::nested::Nested;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

/// The number of the root.
pub const ROOT: usize = 0;

/// Entries under numbers that stay, each with an `H` that belongs to
/// whoever shows them. A number is never used again.
#[derive(Debug, Clone)]
pub struct Numbered<H> {
    all: BTreeMap<usize, Numbering<H>>,
    next: usize,
}

/// One entry.
#[derive(Debug, Clone)]
pub struct Numbering<H> {
    name: String,
    /// The folder it lies in. `None` for the root, and for what was taken
    /// out while somebody still had it open.
    folder: Option<usize>,
    /// What lies in it, in the order of the names. Empty but for a folder.
    children: Vec<usize>,
    /// What it is.
    pub kind: EntryKind,
    /// What is recorded about it.
    pub metadata: EntryMetadata,
    /// What whoever shows it keeps with it.
    pub held: H,
}

/// What becomes of moving an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Going {
    /// It may go there, in the place of this one if one is given.
    Over(Option<usize>),
    /// It is there already.
    There,
    /// The folder is that entry, or lies in it.
    IntoItself,
    /// A folder is there that something lies in.
    NotEmpty,
    /// A folder is there, and the entry is none.
    IsFolder,
    /// The entry is a folder, and what is there is none.
    IsNoFolder,
    /// There is no such entry, or no such folder to put it in.
    Nowhere,
}

/// What becomes of an entry when a folder is looked into again and what is
/// there is not what was there before.
pub struct Fates<'a, H> {
    /// Whether it is shown even if it is not found: it is not in the place
    /// yet. The folder it lies in is shown then too.
    pub shown: &'a dyn Fn(&H) -> bool,
    /// Whether it keeps its number when it is taken out: somebody has it
    /// open.
    pub stays: &'a dyn Fn(&H) -> bool,
    /// Whether it is taken out as well when it is found to be of another
    /// size, or to have something else recorded about it. What is there now
    /// has a number of its own then, and whoever has begun to read the one
    /// does not go on with the other. It is told whether it is a file that is
    /// longer now.
    pub parts: &'a dyn Fn(&H, bool) -> bool,
}

impl<H> core::fmt::Debug for Fates<'_, H> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Fates")
    }
}

fn is_folder(kind: &EntryKind) -> bool {
    matches!(kind, EntryKind::Directory)
}

/// Whether one is a longer file than the other.
fn is_longer(one: &EntryKind, other: &EntryKind) -> bool {
    match (one, other) {
        (EntryKind::File { size: one }, EntryKind::File { size: other }) => one > other,
        _ => false,
    }
}

/// Whether one can be shown under the number of the other.
fn are_alike(one: &EntryKind, other: &EntryKind) -> bool {
    core::mem::discriminant(one) == core::mem::discriminant(other)
}

impl<H> Numbering<H> {
    /// What it is called.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The folder it lies in, if it lies in one.
    pub fn folder(&self) -> Option<usize> {
        self.folder
    }

    /// What lies in it, in the order of the names.
    pub fn children(&self) -> &[usize] {
        &self.children
    }

    /// Whether it is of this kind and size, with the same recorded about it.
    fn is(&self, kind: &EntryKind, metadata: EntryMetadata) -> bool {
        self.kind == *kind && self.metadata == metadata
    }
}

impl<H: Default> Numbered<H> {
    /// Gives a number to everything in `nested`, which `hold` is told
    /// together with the number it has there.
    pub fn of(nested: &Nested, hold: &mut dyn FnMut(&mut H, usize, bool)) -> Self {
        let root = Numbering {
            name: String::new(),
            folder: None,
            children: Vec::new(),
            kind: EntryKind::Directory,
            metadata: EntryMetadata {
                mode: 0o755,
                modified: None,
            },
            held: H::default(),
        };
        let mut all = Self {
            all: [(ROOT, root)].into(),
            next: ROOT + 1,
        };
        all.settle(ROOT, nested, hold, &|_| false);
        all
    }

    /// The entry of this number.
    pub fn get(&self, entry: usize) -> Option<&Numbering<H>> {
        self.all.get(&entry)
    }

    /// The entry of this number, to change what is held with it.
    pub fn get_mut(&mut self, entry: usize) -> Option<&mut Numbering<H>> {
        self.all.get_mut(&entry)
    }

    fn name(&self, entry: usize) -> &str {
        self.get(entry).map_or("", |entry| &entry.name)
    }

    /// Where `name` is among what lies in `folder`, or belongs.
    fn place(&self, folder: usize, name: &str) -> Result<usize, usize> {
        let children = self.get(folder).map_or(&[][..], |it| &it.children);
        children.binary_search_by(|&child| self.name(child).cmp(name))
    }

    /// What lies in `folder` under `name`.
    pub fn child(&self, folder: usize, name: &str) -> Option<usize> {
        let at = self.place(folder, name).ok()?;
        self.get(folder)?.children.get(at).copied()
    }

    /// The path of `entry`, with `/` between the names. `None` if it is not
    /// in the place any more.
    pub fn path(&self, entry: usize) -> Option<String> {
        let mut names = Vec::new();
        let mut here = entry;
        while here != ROOT {
            let at = self.get(here)?;
            names.push(at.name.as_str());
            here = at.folder?;
        }
        names.reverse();
        Some(names.join("/"))
    }

    /// Whether `entry` is `folder`, or lies anywhere in it.
    pub fn is_within(&self, entry: usize, folder: usize) -> bool {
        let mut here = Some(entry);
        while let Some(at) = here {
            if at == folder {
                return true;
            }
            here = self.get(at).and_then(|at| at.folder);
        }
        false
    }

    /// Puts something new into `folder`, and gives its number. `None`, and
    /// nothing is changed, if there is no such folder in the place or
    /// something of that name is there.
    pub fn add(
        &mut self,
        folder: usize,
        name: &str,
        kind: EntryKind,
        metadata: EntryMetadata,
    ) -> Option<usize> {
        self.path(folder)?;
        let at = self.place(folder, name).err()?;
        let holder = self.all.get_mut(&folder)?;
        if !is_folder(&holder.kind) {
            return None;
        }
        holder.children.insert(at, self.next);
        Some(self.number(folder, name, kind, metadata))
    }

    fn number(
        &mut self,
        folder: usize,
        name: &str,
        kind: EntryKind,
        metadata: EntryMetadata,
    ) -> usize {
        let entry = self.next;
        self.next += 1;
        let new = Numbering {
            name: name.into(),
            folder: Some(folder),
            children: Vec::new(),
            kind,
            metadata,
            held: H::default(),
        };
        self.all.insert(entry, new);
        entry
    }

    /// Takes `entry` out, with all that lies in it. The root stays. What
    /// `stays` says yes of keeps its number, and lies in no folder, until
    /// [`Self::forget`] is told of it.
    pub fn cut(&mut self, entry: usize, stays: &dyn Fn(&H) -> bool) {
        let Some(folder) = self.get(entry).and_then(|entry| entry.folder) else {
            return;
        };
        if let Some(holder) = self.all.get_mut(&folder) {
            holder.children.retain(|&child| child != entry);
        }
        self.let_go(entry, stays);
    }

    fn let_go(&mut self, entry: usize, stays: &dyn Fn(&H) -> bool) {
        let mut ahead = vec![entry];
        while let Some(entry) = ahead.pop() {
            let Some(mut gone) = self.all.remove(&entry) else {
                continue;
            };
            ahead.append(&mut gone.children);
            if stays(&gone.held) {
                gone.folder = None;
                self.all.insert(entry, gone);
            }
        }
    }

    /// Forgets an entry that was taken out before, now that nobody has it
    /// open any more. One that is in the place is left there.
    pub fn forget(&mut self, entry: usize) {
        let is_out = self.get(entry).is_some_and(|it| it.folder.is_none());
        if is_out && entry != ROOT {
            self.all.remove(&entry);
        }
    }

    /// Whether `entry` may be moved into `folder` and be called `name`.
    pub fn may_go(&self, entry: usize, folder: usize, name: &str) -> Going {
        let (Some(moved), Some(holder)) = (self.get(entry), self.get(folder)) else {
            return Going::Nowhere;
        };
        if moved.folder.is_none() || self.path(folder).is_none() || !is_folder(&holder.kind) {
            return Going::Nowhere;
        }
        if self.is_within(folder, entry) {
            return Going::IntoItself;
        }
        let Some(number) = self.child(folder, name) else {
            return Going::Over(None);
        };
        if number == entry {
            return Going::There;
        }
        let Some(there) = self.get(number) else {
            return Going::Nowhere;
        };
        match (is_folder(&moved.kind), is_folder(&there.kind)) {
            (false, true) => Going::IsFolder,
            (true, false) => Going::IsNoFolder,
            (true, true) if !there.children.is_empty() => Going::NotEmpty,
            _ => Going::Over(Some(number)),
        }
    }

    /// Moves `entry` into `folder`, where it is called `name` from then on.
    /// What it may replace there is taken out, as [`Self::cut`] does it. It
    /// keeps its number, and so does all that lies in it. Nothing is changed
    /// if it may not go there.
    pub fn rename(
        &mut self,
        entry: usize,
        folder: usize,
        name: &str,
        stays: &dyn Fn(&H) -> bool,
    ) -> Going {
        let going = self.may_go(entry, folder, name);
        let Going::Over(replaced) = going else {
            return going;
        };
        if let Some(replaced) = replaced {
            self.cut(replaced, stays);
        }
        let old = self.get(entry).and_then(|entry| entry.folder);
        if let Some(old) = old.and_then(|old| self.all.get_mut(&old)) {
            old.children.retain(|&child| child != entry);
        }
        let (Ok(at) | Err(at)) = self.place(folder, name);
        if let Some(holder) = self.all.get_mut(&folder) {
            holder.children.insert(at, entry);
        }
        if let Some(moved) = self.all.get_mut(&entry) {
            moved.folder = Some(folder);
            moved.name = name.into();
        }
        going
    }

    /// Makes what is at `entry` what the root of `now` is: that has been
    /// found out about it. Whatever is there under the name it had, and is
    /// of the same kind, keeps its number. What is not there any more is
    /// taken out, unless `stays` says yes of it or of something in it: that
    /// is not in the place yet. `hold` is told each number that `now` has
    /// for an entry, together with what is held with it, and whether it is
    /// what it was: of the same size, and with the same recorded about it.
    ///
    /// Gives whether it was done. It is not if a folder was found where none
    /// was, or the other way round.
    pub fn settle(
        &mut self,
        entry: usize,
        now: &Nested,
        hold: &mut dyn FnMut(&mut H, usize, bool),
        stays: &dyn Fn(&H) -> bool,
    ) -> bool {
        if !self.is_like(entry, now, ROOT) {
            return false;
        }
        let fates = Fates {
            shown: stays,
            stays,
            parts: &|_, _| false,
        };
        let mut ahead = vec![(entry, ROOT)];
        while let Some((number, found)) = ahead.pop() {
            self.learn(number, now, found, hold);
            self.merge(number, now, found, &fates, &mut ahead);
        }
        true
    }

    /// Makes what lies in `folder` what lies in the folder `found` of `now`,
    /// as [`Self::settle`] does it, but for what `fates` has to say. Nothing
    /// was found out about what lies in the folders in it, so that is left as
    /// it is.
    ///
    /// Gives whether it was done. It is not if either is no folder.
    pub fn fill(
        &mut self,
        folder: usize,
        (now, found): (&Nested, usize),
        hold: &mut dyn FnMut(&mut H, usize, bool),
        fates: &Fates<'_, H>,
    ) -> bool {
        let is_one = now.entry(found).is_some_and(|it| is_folder(&it.kind));
        if !is_one || !self.is_like(folder, now, found) {
            return false;
        }
        let mut met = Vec::new();
        self.merge(folder, now, found, fates, &mut met);
        for (number, found) in met {
            self.learn(number, now, found, hold);
        }
        true
    }

    fn is_like(&self, entry: usize, now: &Nested, found: usize) -> bool {
        let both = self.get(entry).zip(now.entry(found));
        both.is_some_and(|(old, new)| are_alike(&old.kind, &new.kind))
    }

    /// Makes `entry` what is `found` in `now`, but for what lies in it.
    fn learn(
        &mut self,
        entry: usize,
        now: &Nested,
        found: usize,
        hold: &mut dyn FnMut(&mut H, usize, bool),
    ) {
        let new = now.entry(found).zip(now.metadata(found));
        if let (Some(old), Some((new, metadata))) = (self.all.get_mut(&entry), new) {
            let same = old.is(&new.kind, metadata);
            old.kind = new.kind.clone();
            old.metadata = metadata;
            hold(&mut old.held, found, same);
        }
    }

    /// Goes through what lay in `folder` and what is `found` there now, both
    /// in the order of the names. What is there now is put `ahead`, to be
    /// learnt.
    fn merge(
        &mut self,
        folder: usize,
        now: &Nested,
        found: usize,
        fates: &Fates<'_, H>,
        ahead: &mut Vec<(usize, usize)>,
    ) {
        let Some(old) = self.all.get_mut(&folder) else {
            return;
        };
        if !is_folder(&old.kind) {
            return;
        }
        let old = core::mem::take(&mut old.children);
        let new = now.children(found);
        let mut children = Vec::with_capacity(new.len());
        let (mut old, mut new) = (old.into_iter().peekable(), new.iter().peekable());
        loop {
            let order = match (old.peek(), new.peek()) {
                (None, None) => break,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some(&old), Some(&&new)) => self.name(old).cmp(now.name(new)),
            };
            let before = old.next_if(|_| order.is_le());
            let after = new.next_if(|_| order.is_ge()).copied();
            let there = after.and_then(|new| Some((&now.entry(new)?.kind, now.metadata(new)?)));
            let both = before.and_then(|old| self.get(old)).zip(there);
            let is_alike = both.is_some_and(|(old, (kind, _))| are_alike(&old.kind, kind));
            let is_another = both.is_some_and(|(old, (kind, metadata))| {
                !old.is(kind, metadata) && (fates.parts)(&old.held, is_longer(kind, &old.kind))
            });
            let same = before.filter(|_| is_alike && !is_another);
            let kept = before.filter(|&old| !is_alike && self.is_any(old, fates.shown));
            if let Some(gone) = before.filter(|_| same.is_none() && kept.is_none()) {
                self.let_go(gone, fates.stays);
            }
            let number = same.or(kept).or_else(|| {
                let (kind, metadata) = there?;
                Some(self.number(folder, now.name(after?), kind.clone(), metadata))
            });
            children.extend(number);
            if let (Some(number), Some(new), None) = (number, after, kept) {
                ahead.push((number, new));
            }
        }
        if let Some(folder) = self.all.get_mut(&folder) {
            folder.children = children;
        }
    }

    /// Whether `shown` says yes of `entry`, or of anything that lies in it.
    fn is_any(&self, entry: usize, shown: &dyn Fn(&H) -> bool) -> bool {
        self.within(entry)
            .into_iter()
            .any(|entry| self.get(entry).is_some_and(|it| shown(&it.held)))
    }

    /// `entry` and all that lies in it.
    pub fn within(&self, entry: usize) -> Vec<usize> {
        let mut all = vec![entry];
        let mut next = 0;
        while let Some(&entry) = all.get(next) {
            all.extend(self.get(entry).map_or(&[][..], |it| &it.children));
            next += 1;
        }
        all
    }

    /// Up to `most` folders that whoever goes through all of the place comes
    /// to after `folder`: what lies in one before what comes after it, in the
    /// order of the names. Only those that `wanted` says yes of, and only
    /// among the next `among` entries.
    pub fn after(
        &self,
        folder: usize,
        most: usize,
        among: usize,
        wanted: &dyn Fn(&H) -> bool,
    ) -> Vec<usize> {
        let mut found = Vec::new();
        // The folder that is gone through, and how much of it has been.
        let (mut here, mut past, mut seen) = (folder, 0, 0);
        while found.len() < most
            && seen < among
            && let Some(entry) = self.get(here)
        {
            let Some(&child) = entry.children.get(past) else {
                let Some(up) = entry.folder else {
                    break;
                };
                let (Ok(at) | Err(at)) = self.place(up, &entry.name);
                (here, past) = (up, at + 1);
                continue;
            };
            (past, seen) = (past + 1, seen + 1);
            if let Some(it) = self.get(child).filter(|it| is_folder(&it.kind)) {
                if wanted(&it.held) {
                    found.push(child);
                }
                (here, past) = (child, 0);
            }
        }
        found
    }

    /// Every number there is, also of what was taken out and not forgotten.
    pub fn numbers(&self) -> impl Iterator<Item = usize> + '_ {
        self.all.keys().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listing::nested::tests::nested;
    use proptest::prelude::*;

    /// What a test keeps with an entry: which entry of the last listing it
    /// is, if it is one, and whether somebody has it open.
    #[derive(Debug, Clone, Default)]
    struct Held {
        listed: Option<usize>,
        same: bool,
        open: bool,
    }

    type Tree = Numbered<Held>;

    const FILE: EntryMetadata = EntryMetadata {
        mode: 0o644,
        modified: None,
    };

    fn hold(held: &mut Held, entry: usize, same: bool) {
        held.listed = Some(entry);
        held.same = same;
    }

    fn is_open(held: &Held) -> bool {
        held.open
    }

    const FATES: Fates<'_, Held> = Fates {
        shown: &|held| held.listed.is_none(),
        stays: &is_open,
        parts: &|held, is_longer| held.open && !is_longer,
    };

    fn numbered(paths: &[&str]) -> Tree {
        Tree::of(&nested(paths), &mut hold)
    }

    fn at(tree: &Tree, path: &str) -> Option<usize> {
        let mut names = path.split('/');
        names.try_fold(ROOT, |folder, name| tree.child(folder, name))
    }

    /// The path and the number of all that can be reached, in the order it
    /// is found in. Checks that everything is where it says it is.
    fn all_of(tree: &Tree) -> Vec<(String, usize)> {
        let mut all = Vec::new();
        for number in tree.within(ROOT).into_iter().skip(1) {
            let path = tree.path(number).expect("it can be reached");
            assert_eq!(at(tree, &path), Some(number), "{path}");
            all.push((path, number));
        }
        for &number in &tree.within(ROOT) {
            let entry = tree.get(number).expect("it is there");
            let names: Vec<_> = entry.children.iter().map(|&it| tree.name(it)).collect();
            assert!(names.is_sorted_by(|a, b| a < b), "{names:?}");
        }
        all.sort();
        all
    }

    fn paths(tree: &Tree) -> Vec<String> {
        all_of(tree).into_iter().map(|(path, _)| path).collect()
    }

    fn open(tree: &mut Tree, entry: usize, open: bool) {
        tree.get_mut(entry).expect("it is there").held.open = open;
    }

    #[test]
    fn what_is_renamed_keeps_its_number_and_so_does_what_lies_in_it() {
        let mut tree = numbered(&["a/", "a/x", "a/sub/", "a/sub/y", "b/", "c"]);
        let folder = at(&tree, "a").unwrap();
        let deep = at(&tree, "a/sub/y").unwrap();
        let into = at(&tree, "b").unwrap();
        let renamed = tree.rename(folder, into, "new", &is_open);
        assert_eq!(renamed, Going::Over(None));
        assert_eq!(tree.path(deep).unwrap(), "b/new/sub/y");
        assert_eq!(at(&tree, "b/new"), Some(folder));
        assert_eq!(
            paths(&tree),
            ["b", "b/new", "b/new/sub", "b/new/sub/y", "b/new/x", "c"]
        );
        // A file in the place of another. The one that is open is still there
        // for whoever has it open.
        let new = at(&tree, "b/new/x").unwrap();
        let old = at(&tree, "c").unwrap();
        open(&mut tree, old, true);
        let renamed = tree.rename(new, ROOT, "c", &is_open);
        assert_eq!(renamed, Going::Over(Some(old)));
        assert_eq!(at(&tree, "c"), Some(new));
        assert_eq!((tree.path(old), tree.get(old).is_some()), (None, true));
        tree.forget(old);
        assert!(tree.get(old).is_none());
        tree.forget(new);
        assert_eq!(at(&tree, "c"), Some(new));
    }

    #[test]
    fn nothing_is_moved_where_it_cannot_go() {
        let mut tree = numbered(&["a/", "a/x", "a/sub/", "empty/", "c"]);
        let find = |tree: &Tree, path: &str| at(tree, path).unwrap();
        let (a, sub, c) = (find(&tree, "a"), find(&tree, "a/sub"), find(&tree, "c"));
        let empty = find(&tree, "empty");
        let before = all_of(&tree);
        for (entry, folder, name, going) in [
            (a, sub, "new", Going::IntoItself),
            (a, a, "new", Going::IntoItself),
            (ROOT, a, "new", Going::Nowhere),
            (a, ROOT, "a", Going::There),
            (empty, ROOT, "a", Going::NotEmpty),
            (c, ROOT, "a", Going::IsFolder),
            (a, ROOT, "c", Going::IsNoFolder),
            (a, c, "new", Going::Nowhere),
            (a, 99, "new", Going::Nowhere),
            (99, ROOT, "new", Going::Nowhere),
        ] {
            assert_eq!(tree.rename(entry, folder, name, &is_open), going, "{name}");
        }
        assert_eq!(all_of(&tree), before);
        assert_eq!(
            tree.rename(a, ROOT, "empty", &is_open),
            Going::Over(Some(empty))
        );
        assert_eq!(paths(&tree), ["c", "empty", "empty/sub", "empty/x"]);
    }

    #[test]
    fn what_is_new_has_a_number_that_nothing_had() {
        let mut tree = numbered(&["a/", "b"]);
        let (a, b) = (at(&tree, "a").unwrap(), at(&tree, "b").unwrap());
        let file = || EntryKind::File { size: 0 };
        assert_eq!(tree.add(ROOT, "a", file(), FILE), None);
        assert_eq!(tree.add(b, "x", file(), FILE), None);
        assert_eq!(tree.add(99, "x", file(), FILE), None);
        let x = tree.add(a, "x", file(), FILE).unwrap();
        assert_eq!((x, tree.path(x).unwrap().as_str()), (3, "a/x"));
        open(&mut tree, x, true);
        tree.cut(a, &is_open);
        assert_eq!(paths(&tree), ["b"]);
        assert!(tree.get(a).is_none());
        // It is open, and is nowhere. Nothing can be put into nothing.
        assert!(tree.get(x).is_some() && tree.path(x).is_none());
        assert_eq!(tree.add(a, "y", file(), FILE), None);
        assert_eq!(tree.may_go(x, ROOT, "x"), Going::Nowhere);
        assert_eq!(tree.add(ROOT, "a", EntryKind::Directory, FILE), Some(4));
        tree.cut(ROOT, &is_open);
        assert_eq!(paths(&tree), ["a", "b"]);
    }

    #[test]
    fn what_is_found_again_keeps_its_number() {
        let mut tree = numbered(&["a/", "a/gone", "a/x", "b", "to-file/", "to-file/y"]);
        let number = |tree: &Tree, path| at(tree, path).unwrap();
        let (a, x, b) = (number(&tree, "a"), number(&tree, "a/x"), number(&tree, "b"));
        let new = tree.add(a, "new", EntryKind::File { size: 0 }, FILE);
        let new = new.unwrap();
        open(&mut tree, new, true);
        let now = nested(&["a/", "a/more/", "a/more/z", "a/x", "b", "c", "to-file"]);
        assert!(tree.settle(ROOT, &now, &mut hold, &is_open));
        assert_eq!(
            paths(&tree),
            [
                "a", "a/more", "a/more/z", "a/new", "a/x", "b", "c", "to-file"
            ]
        );
        for (path, old) in [("a", a), ("a/x", x), ("b", b), ("a/new", new)] {
            assert_eq!(number(&tree, path), old, "{path}");
        }
        let same = |tree: &Tree, path: &str| {
            let listed = tree.get(at(tree, path).unwrap()).unwrap().held.listed;
            now.entry(listed.unwrap()).unwrap().path.clone()
        };
        for path in ["a", "a/more/z", "a/x", "to-file"] {
            assert_eq!(same(&tree, path), path);
        }
        // One file, or one folder, that was looked at by itself.
        let more = number(&tree, "a/more");
        assert!(tree.settle(more, &nested(&["z", "zz"]), &mut hold, &is_open));
        assert!(!tree.settle(b, &nested(&["z"]), &mut hold, &is_open));
        assert!(!tree.settle(99, &nested(&["z"]), &mut hold, &is_open));
        assert_eq!(
            at(&tree, "a/more/zz").and_then(|it| tree.path(it)).unwrap(),
            "a/more/zz"
        );
        // What is not saved yet keeps the folder it is to be saved in.
        assert!(tree.settle(ROOT, &nested(&["b"]), &mut hold, &is_open));
        assert_eq!(number(&tree, "a/new"), new);
        assert!(at(&tree, "c").is_none());
        open(&mut tree, new, false);
        assert!(tree.settle(ROOT, &nested(&["b"]), &mut hold, &is_open));
        assert_eq!(paths(&tree), ["b"]);
    }

    #[test]
    fn a_folder_is_looked_into_by_itself() {
        let mut tree = numbered(&["a/", "b/", "b/deep/", "b/deep/x", "b/gone", "c"]);
        let number = |tree: &Tree, path| at(tree, path).unwrap();
        let (b, deep) = (number(&tree, "b"), number(&tree, "b/deep"));
        let x = number(&tree, "b/deep/x");
        // What is listed is the way to the folder, and what lies in it.
        let now = nested(&["b/", "b/deep/", "b/new/", "b/y"]);
        let found = now.child(ROOT, "b").unwrap();
        assert!(tree.fill(b, (&now, found), &mut hold, &FATES));
        let expected = ["a", "b", "b/deep", "b/deep/x", "b/new", "b/y", "c"];
        assert_eq!(paths(&tree), expected);
        assert_eq!(number(&tree, "b/deep"), deep);
        assert_eq!(number(&tree, "b/deep/x"), x);
        let held = |tree: &Tree, path| tree.get(number(tree, path)).unwrap().held.clone();
        assert!(held(&tree, "b/deep").same && held(&tree, "b/y").same);
        // Or the folder is the whole of it.
        let now = nested(&["y", "deep"]);
        assert!(tree.fill(b, (&now, ROOT), &mut hold, &FATES));
        assert_eq!(paths(&tree), ["a", "b", "b/deep", "b/y", "c"]);
        assert!(tree.get(x).is_none() && number(&tree, "b/deep") != deep);
        // It is done with folders only.
        let y = now.child(ROOT, "y").unwrap();
        assert!(!tree.fill(b, (&now, y), &mut hold, &FATES));
        let c = number(&tree, "c");
        assert!(!tree.fill(c, (&now, ROOT), &mut hold, &FATES));
        assert!(!tree.fill(99, (&now, ROOT), &mut hold, &FATES));
        // A file that is of another size is not what it was.
        tree.get_mut(c).unwrap().kind = EntryKind::File { size: 9 };
        assert!(tree.settle(ROOT, &nested(&["b/", "c"]), &mut hold, &is_open));
        assert!(!held(&tree, "c").same && held(&tree, "b").same);
    }

    #[test]
    fn whoever_has_something_open_keeps_what_they_have() {
        let mut tree = numbered(&["a", "b", "c", "folder/", "folder/x", "to-save/"]);
        let number = |tree: &Tree, path| at(tree, path).unwrap();
        let olds = ["a", "b", "c", "folder/x"].map(|path| number(&tree, path));
        for old in olds {
            open(&mut tree, old, true);
        }
        let to_save = number(&tree, "to-save");
        let new = tree.add(to_save, "new", EntryKind::File { size: 0 }, FILE);
        for grown in &olds[1..3] {
            tree.get_mut(*grown).unwrap().kind = EntryKind::File { size: 9 };
        }
        // Nobody has begun to read this one.
        open(&mut tree, olds[2], false);
        let now = nested(&["b", "c"]);
        assert!(tree.fill(ROOT, (&now, ROOT), &mut hold, &FATES));
        // What is not in the place yet is shown, and what is gone is not.
        assert_eq!(paths(&tree), ["b", "c", "to-save", "to-save/new"]);
        assert_eq!(at(&tree, "to-save/new"), new);
        let sizes = olds.map(|old| tree.get(old).unwrap().kind.clone());
        let is_out = olds.map(|old| tree.path(old).is_none());
        let size = |size| EntryKind::File { size };
        assert_eq!(sizes, [size(1), size(9), size(1), size(1)]);
        assert_eq!(is_out, [true, true, false, true]);
        assert_ne!(number(&tree, "b"), olds[1]);
        // As long as it is what it was, whoever reads it goes on.
        let b = number(&tree, "b");
        open(&mut tree, b, true);
        assert!(tree.fill(ROOT, (&now, ROOT), &mut hold, &FATES));
        assert_eq!(number(&tree, "b"), b);
        // Or if there is more of it.
        tree.get_mut(b).unwrap().kind = EntryKind::File { size: 0 };
        assert!(tree.fill(ROOT, (&now, ROOT), &mut hold, &FATES));
        assert_eq!(number(&tree, "b"), b);
    }

    #[test]
    fn whoever_goes_through_a_place_comes_to_these_folders() {
        let tree = numbered(&["a/", "a/b/", "a/b/c/", "a/b/x", "a/d/", "e", "f/", "g/"]);
        let number = |path: &str| at(&tree, path).unwrap();
        let after = |path: &str, most, among| {
            let folder = if path.is_empty() { ROOT } else { number(path) };
            let found = tree.after(folder, most, among, &|held| held.listed != Some(2));
            let found = found.into_iter().map(|it| tree.path(it).unwrap());
            found.collect::<Vec<_>>()
        };
        // `a/b` is not wanted.
        assert_eq!(after("", 9, 99), ["a", "a/b/c", "a/d", "f", "g"]);
        assert_eq!(after("", 2, 99), ["a", "a/b/c"]);
        assert_eq!(after("", 9, 5), ["a", "a/b/c", "a/d"]);
        assert_eq!(after("a/b/c", 9, 99), ["a/d", "f", "g"]);
        assert_eq!(after("a/d", 1, 99), ["f"]);
        assert_eq!(after("g", 9, 99), [""; 0]);
        assert_eq!(tree.after(99, 9, 99, &|_| true), [0; 0]);
    }

    #[derive(Debug, Clone)]
    enum Act {
        Add(usize, usize, bool),
        Cut(usize),
        Rename(usize, usize, usize),
        Settle(Vec<(usize, usize, bool)>),
    }

    fn act() -> impl Strategy<Value = Act> {
        let new = || (0..20_usize, 0..4_usize, any::<bool>());
        prop_oneof![
            new().prop_map(|(folder, name, is_folder)| Act::Add(folder, name, is_folder)),
            (0..20_usize).prop_map(Act::Cut),
            (0..20_usize, 0..20_usize, 0..4_usize).prop_map(|(a, b, name)| Act::Rename(a, b, name)),
            prop::collection::vec(new(), 0..12).prop_map(Act::Settle),
        ]
    }

    const NAMES: [&str; 4] = ["a", "a-b", "a.c", "b"];

    /// Puts something new into one of the folders that `there` has.
    fn put(there: &mut BTreeMap<String, bool>, act: (usize, usize, bool)) -> Option<String> {
        let (folder, name, is_folder) = act;
        let folders = there.iter().filter(|(_, is_folder)| **is_folder);
        let folders: Vec<_> = core::iter::once("")
            .chain(folders.map(|it| it.0.as_str()))
            .collect();
        let folder = folders[folder % folders.len()];
        let between = if folder.is_empty() { "" } else { "/" };
        let path = alloc::format!("{folder}{between}{}", NAMES[name]);
        if there.contains_key(&path) {
            return None;
        }
        there.insert(path.clone(), is_folder);
        Some(path)
    }

    fn below<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
        let rest = path.strip_prefix(folder)?;
        (rest.is_empty() || rest.starts_with('/')).then_some(rest)
    }

    fn split(path: &str) -> (&str, &str) {
        path.rsplit_once('/').unwrap_or(("", path))
    }

    proptest! {
        /// Whatever is done, what is there is what a plain table of paths
        /// says, and nothing has another number than before.
        #[cfg_attr(miri, ignore = "proptest looks for files, and there is no unsafe code here")]
        #[test]
        fn it_is_a_table_of_paths_whose_numbers_stay(acts in prop::collection::vec(act(), 1..40)) {
            let mut tree = numbered(&[]);
            let mut there = BTreeMap::<String, bool>::new();
            let mut numbers = BTreeMap::<String, usize>::new();
            let mut highest = ROOT;
            for act in acts {
                let pick = |which: usize, there: &BTreeMap<String, bool>| {
                    there.keys().nth(which % there.len().max(1)).cloned()
                };
                match act {
                    Act::Add(folder, name, is_folder) => {
                        if let Some(path) = put(&mut there, (folder, name, is_folder)) {
                            let (folder, name) = split(&path);
                            let folder = numbers.get(folder).copied().unwrap_or(ROOT);
                            let kind = if is_folder {
                                EntryKind::Directory
                            } else {
                                EntryKind::File { size: 0 }
                            };
                            let new = tree.add(folder, name, kind, FILE).unwrap();
                            prop_assert!(new > highest);
                            numbers.insert(path, new);
                        }
                    }
                    Act::Cut(which) => {
                        if let Some(path) = pick(which, &there) {
                            tree.cut(numbers[&path], &is_open);
                            there.retain(|it, _| below(it, &path).is_none());
                            numbers.retain(|it, _| below(it, &path).is_none());
                        }
                    }
                    Act::Rename(which, into, name) => {
                        let (from, into) = (pick(which, &there), pick(into, &there));
                        if let (Some(from), Some(into)) = (from, into) {
                            let to = alloc::format!("{into}/{}", NAMES[name]);
                            let is_folder = there[&from];
                            let filled = there.keys().any(|it| below(it, &to).is_some_and(|it| !it.is_empty()));
                            let expected = if !there[&into] {
                                Going::Nowhere
                            } else if below(&into, &from).is_some() {
                                Going::IntoItself
                            } else if to == from {
                                Going::There
                            } else {
                                match there.get(&to) {
                                    None => Going::Over(None),
                                    Some(true) if !is_folder => Going::IsFolder,
                                    Some(false) if is_folder => Going::IsNoFolder,
                                    Some(_) if filled => Going::NotEmpty,
                                    Some(_) => Going::Over(Some(numbers[&to])),
                                }
                            };
                            let going = tree.rename(numbers[&from], numbers[&into], NAMES[name], &is_open);
                            prop_assert_eq!(going, expected);
                            if let Going::Over(_) = going {
                                fn moved<T: Clone>(all: &BTreeMap<String, T>, from: &str, to: &str) -> BTreeMap<String, T> {
                                    let all = all.iter().filter(|(path, _)| path.as_str() != to);
                                    all.map(|(path, it)| {
                                        let rest = below(path, from).map(|rest| alloc::format!("{to}{rest}"));
                                        (rest.unwrap_or_else(|| path.clone()), it.clone())
                                    })
                                    .collect()
                                }
                                there = moved(&there, &from, &to);
                                numbers = moved(&numbers, &from, &to);
                            }
                        }
                    }
                    Act::Settle(all) => {
                        let mut now = BTreeMap::new();
                        for new in all {
                            put(&mut now, new);
                        }
                        let listed: Vec<_> = now
                            .iter()
                            .map(|(path, is_folder)| if *is_folder { alloc::format!("{path}/") } else { path.clone() })
                            .collect();
                        let listed: Vec<_> = listed.iter().map(String::as_str).collect();
                        prop_assert!(tree.settle(ROOT, &nested(&listed), &mut hold, &is_open));
                        // Only what was there, as what it is now, and in
                        // folders that were, keeps its number.
                        numbers.retain(|path, _| {
                            let ends = path.match_indices('/').map(|(at, _)| at).chain([path.len()]);
                            ends.into_iter().all(|end| now.get(&path[..end]) == there.get(&path[..end]))
                        });
                        for (path, number) in all_of(&tree) {
                            let old = numbers.entry(path).or_insert(number);
                            prop_assert_eq!(*old, number);
                        }
                        there = now;
                    }
                }
                let found = all_of(&tree);
                let expected: Vec<_> = numbers.iter().map(|(path, it)| (path.clone(), *it)).collect();
                prop_assert_eq!(&found, &expected);
                prop_assert!(there.keys().eq(numbers.keys()));
                highest = highest.max(tree.next - 1);
                // Nobody has anything open, so nothing else is kept.
                prop_assert_eq!(tree.numbers().count(), found.len() + 1);
            }
        }
    }
}
