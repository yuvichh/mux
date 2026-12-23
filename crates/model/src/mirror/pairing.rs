//! Which file of a destination is one that the source has under another
//! path.
//!
//! A file that was moved in the source looks like one that is new and one
//! that is gone. This module pairs the two off by what is known of them
//! without reading them. Whoever calls it then finds out whether the two of
//! a pair hold the same, which this cannot tell. It is translated to Lean
//! and proven (see `proofs/`): however many files look alike, none is moved
//! to two places, and no two are moved to one.

use alloc::vec::Vec;

/// Up to so many bytes a file is read to find out what it holds, wherever it
/// is. That takes no longer than sending it, which it may save.
const SMALL: u64 = 1_048_576;

/// What tells one file from another without reading either.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Traits {
    /// How many bytes it has.
    pub size: u64,
    /// When it was last changed, in whole seconds.
    pub seconds: i64,
    /// And the rest, as finely as both places keep it.
    pub nanos: u32,
    /// A number that stands for its name, or for whatever else is known.
    pub label: usize,
}

/// Whether `a` comes before `b`: by the size, then the time, then the label.
fn precedes(a: Traits, b: Traits) -> bool {
    if a.size != b.size {
        a.size < b.size
    } else if a.seconds != b.seconds {
        a.seconds < b.seconds
    } else if a.nanos != b.nanos {
        a.nanos < b.nanos
    } else {
        a.label < b.label
    }
}

/// Pairs off the files of `added` with those of `removed` that have the same
/// traits, the first with the first. Both are in order. Gives the places of
/// each pair in the two.
pub fn pair_off(added: &[Traits], removed: &[Traits]) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut new = 0;
    let mut old = 0;
    while new < added.len() && old < removed.len() {
        if precedes(added[new], removed[old]) {
            new += 1;
        } else if precedes(removed[old], added[new]) {
            old += 1;
        } else {
            pairs.push((new, old));
            new += 1;
            old += 1;
        }
    }
    pairs
}

/// Whether a file of `size` bytes is read to find out what it holds, if its
/// place does not say. `near` is a file of this machine.
pub fn may_read(near: bool, size: u64) -> bool {
    near || size <= SMALL
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// So few that many are the same.
    fn few() -> impl Strategy<Value = Vec<Traits>> {
        let one = (1..3_u64, 0..2_i64, 0..2_u32, 0..3_usize);
        let one = one.prop_map(|(size, seconds, nanos, label)| Traits {
            size,
            seconds,
            nanos,
            label,
        });
        proptest::collection::vec(one, 0..12).prop_map(|mut all| {
            all.sort();
            all
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        #[cfg_attr(miri, ignore = "proptest looks for files, and there is no unsafe code here")]
        fn one_comes_before_another_as_their_parts_say(all in few()) {
            for &a in &all {
                for &b in &all {
                    prop_assert_eq!(precedes(a, b), a < b);
                }
            }
        }

        /// As many are paired off as can be: of those that are alike, as many
        /// as the side has that has fewer.
        #[test]
        #[cfg_attr(miri, ignore = "proptest looks for files, and there is no unsafe code here")]
        fn all_that_have_a_partner_are_paired_off(added in few(), removed in few()) {
            let pairs = pair_off(&added, &removed);
            for &(new, old) in &pairs {
                prop_assert_eq!(added[new], removed[old]);
            }
            for two in pairs.windows(2) {
                prop_assert!(two[0].0 < two[1].0 && two[0].1 < two[1].1);
            }
            let count = |all: &[Traits], one: Traits| all.iter().filter(|&&it| it == one).count();
            let mut different = added.clone();
            different.dedup();
            let most: usize = different
                .into_iter()
                .map(|one| count(&added, one).min(count(&removed, one)))
                .sum();
            prop_assert_eq!(pairs.len(), most);
        }
    }

    #[test]
    fn a_large_file_is_read_only_here() {
        for (near, size, read) in [
            (true, u64::MAX, true),
            (false, SMALL, true),
            (false, SMALL + 1, false),
        ] {
            assert_eq!(may_read(near, size), read);
        }
    }
}
