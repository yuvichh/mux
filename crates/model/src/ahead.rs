//! How far a mount reads ahead.
//!
//! A system asks a mount for a small piece of a file at a time, and from far
//! away each takes a while. Whoever reads a file in order will want what
//! comes next, so it is fetched before it is asked for. Whoever jumps about
//! will not. This module decides how much is fetched when somebody reads. It
//! is translated to Lean and proven (see `proofs/`), so it is written
//! plainly.

/// A stretch of a file that somebody reads in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    /// Where the reading began.
    pub start: u64,
    /// How far it has come.
    pub next: u64,
    /// How far the file was asked for, all of it from `start` on.
    pub till: u64,
}

/// A stretch that begins at `offset`.
pub fn begin(offset: u64) -> Stretch {
    Stretch {
        start: offset,
        next: offset,
        till: offset,
    }
}

/// Whether somebody who reads from `offset` goes on with a stretch. A system
/// asks for more than one piece at once, and not always in order, so they
/// may be up to `behind` bytes behind how far it has come.
pub fn goes_on(it: Stretch, offset: u64, behind: u64) -> bool {
    if offset > it.till {
        return false;
    }
    if offset >= it.next {
        return true;
    }
    offset >= it.start && it.next - offset <= behind
}

/// Where `len` bytes from `offset` end in a file of `size` bytes.
fn end_of(offset: u64, len: u64, size: u64) -> u64 {
    if offset >= size {
        return offset;
    }
    if len > size - offset {
        return size;
    }
    offset + len
}

fn larger(one: u64, other: u64) -> u64 {
    if one > other { one } else { other }
}

fn smaller(one: u64, other: u64) -> u64 {
    if one < other { one } else { other }
}

/// The stretch once `len` bytes from `offset` were read of a file of `size`
/// bytes. What is to be fetched for that is what lies between how far it was
/// asked for before and how far it is now.
///
/// As much is fetched ahead as was read in order before, up to `limit`. Each
/// time an eighth of that is used up, that much is asked for again. So there
/// are several requests on their way at once, which grow and do not get many.
pub fn read(it: Stretch, offset: u64, len: u64, size: u64, limit: u64) -> Stretch {
    let next = larger(it.next, end_of(offset, len, size));
    let most = smaller(it.next - it.start, limit);
    if it.till >= next && it.till - next >= most - most / 8 {
        return Stretch {
            start: it.start,
            next,
            till: it.till,
        };
    }
    Stretch {
        start: it.start,
        next,
        till: larger(it.till, end_of(next, most, size)),
    }
}

/// How far each of `readers` may read ahead if all of them together may have
/// `all` bytes, and none more than `most`.
pub fn share(readers: u64, all: u64, most: u64) -> u64 {
    if readers == 0 {
        return smaller(all, most);
    }
    smaller(all / readers, most)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const KIB: u64 = 1 << 10;
    const PIECE: u64 = 128 * KIB;

    /// What is fetched, when the file is read in order in pieces.
    fn in_order(size: u64, limit: u64) -> Vec<(u64, u64)> {
        let mut it = begin(0);
        let mut fetched = Vec::new();
        for offset in (0..size).step_by(128 << 10) {
            assert!(goes_on(it, offset, 0));
            let after = read(it, offset, PIECE, size, limit);
            if after.till > it.till {
                fetched.push((it.till, after.till));
            }
            it = after;
        }
        assert_eq!((it.next, it.till), (size, size));
        fetched
    }

    #[test]
    fn the_longer_a_file_is_read_the_further_ahead_it_is_fetched() {
        let fetched = in_order(100 * PIECE, 16 * PIECE);
        let pieces: Vec<_> = fetched
            .iter()
            .map(|(from, till)| (from / PIECE, till / PIECE))
            .collect();
        assert_eq!(pieces[..5], [(0, 1), (1, 3), (3, 5), (5, 7), (7, 9)]);
        let largest = pieces.iter().map(|(from, till)| till - from).max();
        assert!(largest <= Some(3), "{pieces:?}");
        assert!(pieces.len() < 50, "{pieces:?}");
        // One after the other, without a gap.
        assert!(pieces.windows(2).all(|it| it[0].1 == it[1].0), "{pieces:?}");
        // A small file is one request.
        assert_eq!(in_order(5, PIECE), [(0, 5)]);
    }

    #[test]
    fn whoever_jumps_about_fetches_what_they_read() {
        let it = read(begin(7 * PIECE), 7 * PIECE, 4 * KIB, 100 * PIECE, PIECE);
        assert_eq!(it.till, 7 * PIECE + 4 * KIB);
        assert!(!goes_on(it, 0, PIECE) && !goes_on(it, 9 * PIECE, PIECE));
        assert!(goes_on(it, it.till, 0));
        // A piece that is asked for late still belongs to it.
        assert!(goes_on(it, 7 * PIECE, 4 * KIB) && !goes_on(it, 7 * PIECE, KIB));
        // Past the end there is nothing.
        assert_eq!(read(begin(9), 9, 5, 9, PIECE), begin(9));
    }

    #[test]
    fn all_readers_share_what_there_is() {
        assert_eq!(share(0, 128, 16), 16);
        assert_eq!(share(1, 128, 16), 16);
        assert_eq!(share(9, 128, 16), 14);
        assert_eq!(share(200, 128, 16), 0);
    }

    proptest! {
        /// Whatever is read, all of it was asked for, and never more than
        /// twice as much as the reading has come along.
        #[cfg_attr(miri, ignore = "proptest looks for files, and there is no unsafe code here")]
        #[test]
        fn what_is_read_is_fetched_and_little_else(
            size in 0_u64..5000,
            reads in proptest::collection::vec((0_u64..5000, 0_u64..700, 0_u64..900), 1..40),
        ) {
            let mut it = begin(reads[0].0);
            for (offset, len, limit) in reads {
                if !goes_on(it, offset, 300) {
                    it = begin(offset);
                }
                let ahead = it.till - it.next;
                let after = read(it, offset, len, size, limit);
                prop_assert!(offset >= size || after.till >= size.min(offset + len));
                prop_assert!(after.till >= it.till && after.next >= it.next);
                prop_assert!(after.till - after.start <= 2 * (after.next - after.start));
                prop_assert!(after.till - after.next <= ahead.max(limit));
                it = after;
            }
        }
    }
}
