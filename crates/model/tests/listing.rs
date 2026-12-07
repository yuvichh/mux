//! Properties of the tree that is made of what a store lists, checked on
//! generated listings: whatever a store holds, what comes out is a tree,
//! and everything that went in is accounted for.

use model::artifact::path::is_safe_path;
use model::artifact::{EntryKind, MIN_CHUNK_SIZE, Timestamp, Tree};
use model::listing::{FILE_MODE, FOLDER_MODE, Listed, Made, folder};
use proptest::collection::vec;
use proptest::prelude::*;
use std::collections::BTreeSet;

/// One name of a path: mostly a few short ones, so that paths meet, and
/// some that no folder could hold.
fn name() -> impl Strategy<Value = String> {
    prop_oneof![
        6 => prop_oneof![Just("a"), Just("b"), Just("c"), Just("A"), Just("a.txt")]
            .prop_map(str::to_owned),
        2 => "[a-z0-9._ -]{1,6}",
        1 => prop_oneof![
            Just(""),
            Just("."),
            Just(".."),
            Just("c:d"),
            Just("back\\slash"),
            Just("half.mux-part"),
            Just("nul\0"),
            Just("é")
        ]
        .prop_map(str::to_owned),
    ]
}

/// One thing a store lists: a path of some names, which may be written as
/// a folder, a size and perhaps a time.
fn listed() -> impl Strategy<Value = Listed> {
    let time = (any::<i64>(), 0u32..1_000_000_000);
    let time = prop::option::of(time.prop_map(|(seconds, nanos)| Timestamp { seconds, nanos }));
    (vec(name(), 0..5), any::<bool>(), any::<u64>(), time).prop_map(
        |(names, as_folder, size, modified)| {
            let mut path = names.join("/");
            if as_folder {
                path.push('/');
            }
            Listed {
                path,
                // Sizes that add up in a tree of many files.
                size: size >> 24,
                modified,
            }
        },
    )
}

/// The path of what is listed without the `/` that marks a folder, and
/// whether it had one.
fn split(listed: &Listed) -> (&str, bool) {
    match listed.path.strip_suffix('/') {
        Some(path) => (path, true),
        None => (listed.path.as_str(), false),
    }
}

/// The paths of a tree that was made, a folder with `/` at its end.
fn shape(made: &Made) -> Vec<String> {
    let entries = made.entries.iter();
    entries
        .map(|(entry, _)| match entry.kind {
            EntryKind::Directory => format!("{}/", entry.path),
            _ => entry.path.clone(),
        })
        .collect()
}

proptest! {
    /// Whatever a store lists, what is made of it is a tree.
    #[test]
    fn what_is_made_is_always_a_tree(listing in vec(listed(), 0..40)) {
        let made = folder(&listing);
        let tree = Tree::new("name", MIN_CHUNK_SIZE, made.entries.clone());
        prop_assert!(tree.is_ok(), "{:?}: {:?}", tree.err(), shape(&made));
        prop_assert_eq!(made.entries.len(), made.from.len());
    }

    /// Each file of the tree is one thing that was listed, as it was
    /// listed, and nothing listed is two files. A folder is no one thing.
    #[test]
    fn a_file_is_the_thing_listed_that_it_is_said_to_be(listing in vec(listed(), 0..40)) {
        let made = folder(&listing);
        let mut used = BTreeSet::new();
        for ((entry, recorded), from) in made.entries.iter().zip(&made.from) {
            match (&entry.kind, from) {
                (EntryKind::File { size }, Some(index)) => {
                    let was = &listing[*index];
                    prop_assert_eq!(&was.path, &entry.path);
                    prop_assert_eq!(was.size, *size);
                    prop_assert_eq!(was.modified, recorded.modified);
                    prop_assert_eq!(recorded.mode, FILE_MODE);
                    prop_assert!(used.insert(*index), "listed thing {} is two files", index);
                }
                (EntryKind::Directory, None) => {
                    prop_assert_eq!(recorded.mode, FOLDER_MODE);
                    prop_assert_eq!(recorded.modified, None);
                }
                other => prop_assert!(false, "{:?} at {:?}", other, entry.path),
            }
        }
    }

    /// Everything listed is a file of the tree, a folder of it, or counted
    /// as left out: nothing is dropped without being counted, and nothing
    /// is counted that was kept.
    #[test]
    fn everything_listed_is_kept_or_counted(listing in vec(listed(), 0..40)) {
        let made = folder(&listing);
        let files = made.from.iter().flatten().count();
        let folders = listing
            .iter()
            .map(split)
            .filter(|(path, is_folder)| *is_folder && (path.is_empty() || is_safe_path(path.as_bytes())))
            .count();
        prop_assert_eq!(files + folders + made.left_out, listing.len());

        // What is left out is what could not be kept: an unsafe path, a
        // second file of one path, or a file where there is a folder.
        let kept: BTreeSet<&str> = made.entries.iter().map(|(entry, _)| entry.path.as_str()).collect();
        for (index, thing) in listing.iter().enumerate() {
            let (path, is_folder) = split(thing);
            let safe = is_safe_path(path.as_bytes());
            if safe {
                prop_assert!(kept.contains(path), "{path:?} is safe and not in the tree");
            }
            if safe && !is_folder && !made.from.contains(&Some(index)) {
                let earlier = listing[..index].iter().map(split).any(|other| other == (path, false));
                let folder_there = made.entries.iter().any(|(entry, _)| {
                    entry.path == path && entry.kind == EntryKind::Directory
                });
                prop_assert!(earlier || folder_there, "{path:?} was left out for no reason");
            }
        }
    }

    /// The first of two files of one path is the one that is kept.
    #[test]
    fn the_first_of_two_is_kept(listing in vec(listed(), 0..40)) {
        let made = folder(&listing);
        for index in made.from.iter().flatten() {
            let path = &listing[*index].path;
            let earlier = listing[..*index].iter().any(|other| &other.path == path);
            prop_assert!(!earlier, "{path:?} was listed before the one that was kept");
        }
    }

    /// The tree does not depend on the order a store lists in: the same
    /// things in another order make the same folders and the same files.
    #[test]
    fn the_order_of_a_listing_does_not_change_the_tree(
        (listing, shuffled) in vec(listed(), 0..30).prop_flat_map(|listing| {
            let shuffled = Just(listing.clone()).prop_shuffle();
            (Just(listing), shuffled)
        })
    ) {
        let (one, other) = (folder(&listing), folder(&shuffled));
        prop_assert_eq!(shape(&one), shape(&other));
        prop_assert_eq!(one.left_out, other.left_out);
    }
}
