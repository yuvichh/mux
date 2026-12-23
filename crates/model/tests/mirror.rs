//! The pairing of two trees by a sync, checked on generated trees against
//! a plain model: a map from each path to what is there.

use model::artifact::{
    Entry, EntryKind, EntryMetadata, FileDigest, HardLink, MIN_CHUNK_SIZE, PERMISSION_BITS,
    Timestamp, Tree,
};
use model::mirror::pair::Updates;
use model::mirror::{Plan, Step, plan};
use model::place::Precision;
use proptest::collection::vec;
use proptest::prelude::*;
use std::collections::BTreeMap;

/// What is at one path.
type Item = (EntryKind, EntryMetadata);
/// A tree, as a map from each path to what is there. The root is at "".
type Map = BTreeMap<String, Item>;

fn directory(mode: u16, seconds: i64) -> Item {
    let modified = Some(Timestamp { seconds, nanos: 0 });
    (EntryKind::Directory, EntryMetadata { mode, modified })
}

/// Something that can be at the end of a path: a file, a link, or a
/// directory with nothing in it. Few sizes, times and modes, so that two
/// trees often have the same there.
fn leaf() -> impl Strategy<Value = Item> {
    let mode = prop_oneof![Just(0o644u16), Just(0o755u16)];
    let file = (0u64..3, 0i64..3, mode.clone()).prop_map(|(size, seconds, mode)| {
        let modified = Some(Timestamp { seconds, nanos: 0 });
        (EntryKind::File { size }, EntryMetadata { mode, modified })
    });
    // A link has no permissions or time of its own.
    let link = prop_oneof![Just("x"), Just("y")].prop_map(|target| {
        let kind = EntryKind::Symlink {
            target: target.to_owned(),
        };
        let recorded = EntryMetadata {
            mode: PERMISSION_BITS,
            modified: None,
        };
        (kind, recorded)
    });
    let empty = (mode, 0i64..3).prop_map(|(mode, seconds)| directory(mode, seconds));
    prop_oneof![4 => file, 1 => link, 1 => empty]
}

/// A tree of a few levels, from a few names, so that two of them share
/// many paths and differ in what is at them.
fn tree() -> impl Strategy<Value = Map> {
    let name = prop_oneof![Just("a"), Just("b"), Just("c"), Just("a.x")];
    let path = vec(name, 1..4);
    let root = (prop_oneof![Just(0o755u16), Just(0o700u16)], 0i64..3);
    (root, vec((path, leaf(), 0i64..3), 0..10)).prop_map(|((mode, seconds), leaves)| {
        let mut map = Map::new();
        map.insert(String::new(), directory(mode, seconds));
        for (names, item, seconds) in leaves {
            let path = names.join("/");
            // Nothing goes under a file or a link, or where something is.
            let parents: Vec<String> = (1..names.len()).map(|n| names[..n].join("/")).collect();
            let under_a_leaf = parents.iter().any(|parent| {
                map.get(parent)
                    .is_some_and(|(kind, _)| *kind != EntryKind::Directory)
            });
            if under_a_leaf || map.contains_key(&path) {
                continue;
            }
            for parent in parents {
                map.entry(parent)
                    .or_insert_with(|| directory(0o755, seconds));
            }
            map.insert(path, item);
        }
        map
    })
}

fn tree_of(map: &Map) -> Tree {
    let entries = map.iter().map(|(path, (kind, recorded))| {
        let entry = Entry {
            path: path.clone(),
            kind: kind.clone(),
        };
        (entry, *recorded)
    });
    Tree::new("tree", MIN_CHUNK_SIZE, entries.collect()).unwrap()
}

#[test]
fn a_snapshot_without_directory_times_has_nothing_to_retime() {
    let mut root = directory(0o755, 100);
    let destination = tree_of(&Map::from([(String::new(), root.clone())]));
    root.1.modified = None;
    let source = tree_of(&Map::from([(String::new(), root.clone())]));
    assert!(plan(&source, Some(&destination), false).is_done());
    root.1.mode = 0o700;
    let private = tree_of(&Map::from([(String::new(), root)]));
    assert_eq!(
        plan(&private, Some(&destination), false).count(Step::Touch),
        1
    );
}

/// The path each step is about, which is the same in both trees.
fn paths(plan: &Plan, source: &Tree, destination: &Tree) -> Vec<String> {
    let path = |tree: &Tree, entry: Option<usize>| Some(tree.entries()[entry?].path.clone());
    plan.steps
        .iter()
        .map(|planned| {
            let ours = path(source, planned.source);
            let theirs = path(destination, planned.destination);
            if let (Some(ours), Some(theirs)) = (&ours, &theirs) {
                let is_one = ours == theirs;
                assert_eq!(is_one, planned.step != Step::Move, "two paths were paired");
            }
            ours.or(theirs).expect("a step is about a path")
        })
        .collect()
}

/// What the destination holds once every step of the plan is taken.
fn carried_out(plan: &Plan, paths: &[String], source: &Map, destination: &Map) -> Map {
    let mut after = destination.clone();
    for (planned, path) in plan.steps.iter().zip(paths) {
        match planned.step {
            // What is moved is moved before anything else is done.
            Step::Keep | Step::Blocked | Step::Move => {}
            Step::Add | Step::Replace => {
                after.insert(path.clone(), source[path].clone());
            }
            Step::Touch => {
                after.get_mut(path).expect("touched what is there").1 = source[path].1;
            }
            Step::Remove => {
                after.remove(path);
            }
        }
    }
    after
}

/// Moves what the plan moves. Nothing may be where a file goes, and it has to
/// be able to go there.
fn moved(plan: &Plan, source: &Tree, destination: &Tree, there: &Map) -> Map {
    let mut after = there.clone();
    for step in plan.steps.iter().filter(|step| step.step == Step::Move) {
        let to = &source.entries()[step.source.unwrap()].path;
        let from = &destination.entries()[step.destination.unwrap()].path;
        for (end, _) in to.match_indices('/') {
            let above = after.get(&to[..end]);
            assert!(above.is_none_or(|(kind, _)| *kind == EntryKind::Directory));
        }
        let mut file = after.remove(from).expect("a file is moved once");
        file.1.mode = source.metadata(step.source.unwrap()).unwrap().mode;
        assert_eq!(after.insert(to.clone(), file), None);
    }
    after
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Every path that either tree has gets one step, in the order of the
    /// paths, and the step is about what the two trees have at that path.
    #[test]
    fn every_path_of_either_tree_gets_one_step(
        source in tree(),
        destination in tree(),
        remove in any::<bool>(),
    ) {
        let (ours, theirs) = (tree_of(&source), tree_of(&destination));
        let planned = plan(&ours, Some(&theirs), remove);
        let paths = paths(&planned, &ours, &theirs);

        let mut every: Vec<&String> = source.keys().chain(destination.keys()).collect();
        every.sort();
        every.dedup();
        prop_assert_eq!(paths.iter().collect::<Vec<_>>(), every);
        for (step, path) in planned.steps.iter().zip(&paths) {
            prop_assert_eq!(step.source.is_some(), source.contains_key(path));
            prop_assert_eq!(step.destination.is_some(), destination.contains_key(path));
        }
    }

    /// With leave to remove, the destination ends up holding exactly what
    /// the source holds. Only what the source has not is removed. And a
    /// second sync finds nothing to do.
    #[test]
    fn a_sync_that_may_remove_makes_the_destination_the_source(
        source in tree(),
        destination in tree(),
    ) {
        let (ours, theirs) = (tree_of(&source), tree_of(&destination));
        let planned = plan(&ours, Some(&theirs), true);
        let paths = paths(&planned, &ours, &theirs);
        prop_assert_eq!(planned.count(Step::Blocked), 0);
        for (step, path) in planned.steps.iter().zip(&paths) {
            if step.step == Step::Remove {
                prop_assert!(!source.contains_key(path), "{} was removed", path);
            }
        }

        let after = carried_out(&planned, &paths, &source, &destination);
        prop_assert_eq!(&after, &source);
        let again = plan(&ours, Some(&tree_of(&after)), true);
        prop_assert!(again.is_done(), "{:?}", again);
    }

    /// Without leave to remove, everything the source has is at the
    /// destination afterwards, unless a directory was in its way. What the
    /// destination had of its own is still there. And a second sync finds
    /// nothing more to do.
    #[test]
    fn a_sync_that_may_not_remove_takes_nothing_of_the_destinations_own(
        source in tree(),
        destination in tree(),
    ) {
        let (ours, theirs) = (tree_of(&source), tree_of(&destination));
        let planned = plan(&ours, Some(&theirs), false);
        let paths = paths(&planned, &ours, &theirs);
        prop_assert_eq!(planned.count(Step::Remove), 0);

        let after = carried_out(&planned, &paths, &source, &destination);
        for (step, path) in planned.steps.iter().zip(&paths) {
            match (source.get(path), step.step) {
                (Some(_), Step::Blocked) => {
                    prop_assert_eq!(&destination[path].0, &EntryKind::Directory);
                    prop_assert_eq!(after.get(path), destination.get(path));
                }
                (Some(item), _) => prop_assert_eq!(after.get(path), Some(item)),
                (None, _) => prop_assert_eq!(after.get(path), destination.get(path)),
            }
        }
        // The tree that is left is one a file system can hold.
        let again = plan(&ours, Some(&tree_of(&after)), false);
        for step in &again.steps {
            prop_assert!(matches!(step.step, Step::Keep | Step::Blocked), "{:?}", step);
        }
        prop_assert_eq!(again.count(Step::Blocked), planned.count(Step::Blocked));
    }

    /// Moving what may have been moved comes to the same as adding and
    /// removing it, if it holds the same. Nothing is left to be sent that
    /// is there with the same size and time and is to go.
    #[test]
    fn what_was_moved_is_moved(source in tree(), destination in tree()) {
        let (ours, theirs) = (tree_of(&source), tree_of(&destination));
        let mut planned = plan(&ours, Some(&theirs), true);
        let (added, removed) = (planned.count(Step::Add), planned.count(Step::Remove));
        let found = planned.perhaps_moved(&ours, &theirs, Precision::Seconds);
        planned.move_instead(&found);
        prop_assert_eq!(planned.count(Step::Move), found.len());
        prop_assert_eq!(planned.count(Step::Add) + found.len(), added);
        prop_assert_eq!(planned.count(Step::Remove) + found.len(), removed);

        let after = moved(&planned, &ours, &theirs, &destination);
        let paths = paths(&planned, &ours, &theirs);
        prop_assert_eq!(carried_out(&planned, &paths, &source, &after), source);
    }

    /// Of two folders that were compared by their digests it is known what was
    /// moved, whatever the times say.
    #[test]
    fn what_was_moved_is_known_by_its_digest(source in tree(), destination in tree()) {
        // What a file holds is its size here.
        let digests = |map: &Map| -> BTreeMap<String, FileDigest> {
            let files = map.iter().filter_map(|(path, (kind, _))| match kind {
                EntryKind::File { size } => {
                    let digest = FileDigest::Sha256([u8::try_from(*size).unwrap(); 32]);
                    Some((path.clone(), digest))
                }
                _ => None,
            });
            files.collect()
        };
        let (ours, theirs) = (tree_of(&source), tree_of(&destination));
        let updates = Updates {
            files: digests(&source),
            replace: BTreeMap::new(),
            remove: digests(&destination),
        };
        let mut planned = plan(&ours, Some(&theirs), true);
        let found = planned.surely_moved(&ours, &theirs, &updates);
        prop_assert!(found.len() >= planned.perhaps_moved(&ours, &theirs, Precision::Seconds).len());
        planned.move_instead(&found);
        for step in planned.steps.iter().filter(|step| step.step == Step::Move) {
            let (new, old) = (step.source.unwrap(), step.destination.unwrap());
            prop_assert_eq!(ours.entries()[new].size(), theirs.entries()[old].size());
        }
        moved(&planned, &ours, &theirs, &destination);
    }

    /// With nothing at the destination, everything is added, and the bytes
    /// to bring are the bytes of the source.
    #[test]
    fn with_no_destination_everything_is_added(source in tree(), remove in any::<bool>()) {
        let ours = tree_of(&source);
        let planned = plan(&ours, None, remove);
        prop_assert_eq!(planned.count(Step::Add), source.len());
        prop_assert_eq!(planned.steps.len(), source.len());
        prop_assert_eq!(planned.bytes(&ours), ours.total_size());
        prop_assert_eq!(planned.is_done(), false);
    }
}

/// What tells two files apart, and what does not.
#[test]
fn files_are_compared_by_size_and_time_and_touched_for_their_permissions() {
    let file = |size, seconds: Option<i64>, mode| {
        let modified = seconds.map(|seconds| Timestamp { seconds, nanos: 7 });
        let entry = Entry {
            path: String::new(),
            kind: EntryKind::File { size },
        };
        let recorded = EntryMetadata { mode, modified };
        Tree::new("f", MIN_CHUNK_SIZE, vec![(entry, recorded)]).unwrap()
    };
    let step = |a: &Tree, b: &Tree| plan(a, Some(b), true).steps[0].step;
    let base = file(5, Some(10), 0o644);

    assert_eq!(step(&base, &file(5, Some(10), 0o644)), Step::Keep);
    // Parts of a second are not compared: file systems keep them to
    // different lengths.
    let mut coarser = file(5, Some(10), 0o644);
    coarser = {
        let (entry, mut recorded) = (coarser.entries()[0].clone(), coarser.metadata(0).unwrap());
        recorded.modified = Some(Timestamp {
            seconds: 10,
            nanos: 0,
        });
        Tree::new("f", MIN_CHUNK_SIZE, vec![(entry, recorded)]).unwrap()
    };
    assert_eq!(step(&base, &coarser), Step::Keep);
    assert_eq!(step(&base, &file(6, Some(10), 0o644)), Step::Replace);
    assert_eq!(step(&base, &file(5, Some(11), 0o644)), Step::Replace);
    assert_eq!(step(&base, &file(5, Some(10), 0o755)), Step::Touch);
    // With no time, nothing says a file was not changed, on either side.
    assert_eq!(step(&base, &file(5, None, 0o644)), Step::Replace);
    assert_eq!(step(&file(5, None, 0o644), &base), Step::Replace);
    let timeless = file(5, None, 0o644);
    assert_eq!(step(&timeless, &timeless), Step::Replace);

    // Only the files that are brought are counted.
    assert_eq!(
        plan(&base, Some(&file(6, Some(10), 0o644)), true).bytes(&base),
        5
    );
    assert_eq!(
        plan(&base, Some(&file(5, Some(10), 0o755)), true).bytes(&base),
        0
    );
}

/// A sync that would take away more than half of what is there is one to
/// stop and ask about.
#[test]
fn a_plan_that_removes_more_than_half_says_so() {
    let folder = |names: &[&str]| {
        let recorded = EntryMetadata {
            mode: 0o644,
            modified: Some(Timestamp {
                seconds: 1,
                nanos: 0,
            }),
        };
        let root = Entry {
            path: String::new(),
            kind: EntryKind::Directory,
        };
        let files = names.iter().map(|name| Entry {
            path: (*name).to_owned(),
            kind: EntryKind::File { size: 1 },
        });
        let entries = std::iter::once(root)
            .chain(files)
            .map(|entry| (entry, recorded));
        Tree::new("f", MIN_CHUNK_SIZE, entries.collect()).unwrap()
    };
    let removes_most = |source: &[&str], destination: &[&str], remove| {
        plan(&folder(source), Some(&folder(destination)), remove).removes_most()
    };

    // Half is not more than half.
    assert!(!removes_most(&["a", "b"], &["a", "b", "c", "d"], true));
    assert!(removes_most(&["a"], &["a", "b", "c", "d"], true));
    // A source with nothing in it would empty the destination.
    assert!(removes_most(&[], &["a"], true));
    assert!(removes_most(&[], &["a", "b", "c"], true));
    // Nothing is removed without leave, and nothing from nothing.
    assert!(!removes_most(&[], &["a", "b", "c"], false));
    assert!(!removes_most(&["a"], &[], true));
    assert!(!plan(&folder(&["a"]), None, true).removes_most());
}

#[test]
fn compare_modes_handle_size_only_update_ignore_existing_and_checksum() {
    use model::mirror::{Compare, Match, for_store_with, is_newer, plan_with};
    use model::place::Precision;

    let file = |size, seconds, nanos, mode| {
        let entry = Entry {
            path: String::new(),
            kind: EntryKind::File { size },
        };
        let recorded = EntryMetadata {
            mode,
            modified: Some(Timestamp { seconds, nanos }),
        };
        Tree::new("f", MIN_CHUNK_SIZE, vec![(entry, recorded)]).unwrap()
    };
    let older = file(10, 100, 0, 0o644);
    let newer_same_size = file(10, 200, 0, 0o644);
    let newer_diff_size = file(20, 200, 0, 0o644);

    // --size-only keeps matching size even when timestamps differ, replaces different size.
    let size_only = Compare {
        method: Match::SizeOnly,
        ..Compare::default()
    };
    assert_eq!(
        plan_with(&older, Some(&newer_same_size), false, size_only).steps[0].step,
        Step::Keep
    );
    assert_eq!(
        plan_with(&older, Some(&newer_diff_size), false, size_only).steps[0].step,
        Step::Replace
    );

    // --update skips strictly newer destination files regardless of size.
    let update = Compare {
        update: true,
        ..Compare::default()
    };
    assert_eq!(
        plan_with(&older, Some(&newer_diff_size), false, update).steps[0].step,
        Step::Keep
    );
    assert_eq!(
        plan_with(&newer_diff_size, Some(&older), false, update).steps[0].step,
        Step::Replace
    );
    // Precision rules for is_newer: seconds, Drive milliseconds, bucket nanoseconds.
    let t1 = Some(Timestamp {
        seconds: 100,
        nanos: 1_000_000,
    });
    let t2 = Some(Timestamp {
        seconds: 100,
        nanos: 2_000_000,
    });
    assert!(!is_newer(t2, t1, Precision::Seconds));
    assert!(is_newer(t2, t1, Precision::Milliseconds));
    assert!(is_newer(t2, t1, Precision::Nanoseconds));
    assert_eq!(
        for_store_with(
            &file(10, 100, 1_000_000, 0o644),
            Some(&file(20, 100, 2_000_000, 0o644)),
            false,
            true,
            update
        )
        .steps[0]
            .step,
        Step::Keep
    );

    // --ignore-existing keeps every existing destination file.
    let ignore = Compare {
        ignore_existing: true,
        ..Compare::default()
    };
    assert_eq!(
        plan_with(&newer_diff_size, Some(&older), false, ignore).steps[0].step,
        Step::Keep
    );

    // --checksum marks matching-size non-empty files as candidates, then applies digest results.
    let checksum = Compare {
        method: Match::Checksum,
        ..Compare::default()
    };
    let mut planned = plan_with(&older, Some(&newer_same_size), false, checksum);
    assert_eq!(planned.steps[0].step, Step::Replace);
    let candidates = planned.checksum_candidates(&older, Some(&newer_same_size));
    assert_eq!(candidates, vec![(0, 0, 0)]);
    planned.apply_checksums(&older, &newer_same_size, &[(0, true)], true);
    assert_eq!(planned.steps[0].step, Step::Keep);
}

/// A folder of files with a time and as many bytes as the number says.
fn files(all: &[(&str, u64, i64)]) -> Tree {
    let mut map = Map::from([(String::new(), directory(0o755, 1))]);
    for &(path, size, seconds) in all {
        for (end, _) in path.match_indices('/') {
            map.insert(path[..end].to_owned(), directory(0o755, 1));
        }
        let modified = Some(Timestamp { seconds, nanos: 0 });
        let mode = 0o644;
        let file = (EntryKind::File { size }, EntryMetadata { mode, modified });
        map.insert(path.to_owned(), file);
    }
    tree_of(&map)
}

/// Where each file that is moved comes from and goes to.
fn moves(source: &Tree, destination: &Tree) -> Vec<(String, String)> {
    let mut planned = plan(source, Some(destination), true);
    let found = planned.perhaps_moved(source, destination, Precision::Seconds);
    planned.move_instead(&found);
    let steps = planned.steps.iter().filter(|step| step.step == Step::Move);
    let path = |tree: &Tree, entry: Option<usize>| tree.entries()[entry.unwrap()].path.clone();
    steps
        .map(|step| {
            (
                path(destination, step.destination),
                path(source, step.source),
            )
        })
        .collect()
}

#[test]
fn a_file_that_kept_its_name_goes_before_one_that_did_not() {
    let pairs = |all: &[(&str, &str)]| -> Vec<(String, String)> {
        let all = all.iter();
        all.map(|&(a, b)| (a.to_owned(), b.to_owned())).collect()
    };
    // All of these look alike.
    let there = files(&[("old/a", 5, 9), ("old/b", 5, 9), ("old/c", 5, 9)]);
    let here = files(&[("new/b", 5, 9), ("new/c", 5, 9), ("new/d", 5, 9)]);
    assert_eq!(
        moves(&here, &there),
        pairs(&[("old/b", "new/b"), ("old/c", "new/c"), ("old/a", "new/d")])
    );
    // One that is left where it is, is not taken from there.
    let here = files(&[("new/a", 5, 9), ("old/a", 5, 9), ("old/b", 5, 9)]);
    assert_eq!(moves(&here, &there), pairs(&[("old/c", "new/a")]));
    // Another size, another time and no bytes at all.
    let here = files(&[("a", 6, 9), ("b", 5, 8), ("c", 0, 9)]);
    let there = files(&[("d", 5, 9), ("e", 0, 9)]);
    assert_eq!(moves(&here, &there), []);
}

#[test]
fn a_file_is_not_moved_onto_one_whose_name_differs_only_in_its_letters() {
    // Where `a` and `A` are one name, `A` still stands there.
    let there = files(&[("A", 7, 1), ("b", 5, 9)]);
    assert_eq!(moves(&files(&[("a", 5, 9)]), &there), []);
    // The file itself does not stand in its own way.
    let there = files(&[("Photo.JPG", 5, 9)]);
    let expected = [("Photo.JPG".to_owned(), "photo.jpg".to_owned())];
    assert_eq!(moves(&files(&[("photo.jpg", 5, 9)]), &there), expected);
}

#[test]
fn a_file_that_shares_its_bytes_with_another_name_is_not_moved() {
    let there = files(&[("old", 5, 9)]);
    let here = files(&[("a", 5, 9), ("b", 5, 9)]);
    assert_eq!(moves(&here, &there).len(), 1);
    let links = vec![HardLink {
        alias: 2,
        target: 1,
    }];
    let linked = here.with_hard_links(links).unwrap();
    assert_eq!(moves(&linked, &there), []);
}
