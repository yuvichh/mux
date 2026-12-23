//! How a file is cut into the parts a store takes, and which way it goes
//! there.
//!
//! A store puts a large object together from parts, and takes them in any
//! order. It has rules for them: there may be only so many, and none but
//! the last may be small. A part here is a run of chunks that follow one
//! another, as many in each as in every other, except that the last may
//! have fewer.
//!
//! This is translated to Lean and proven (see `proofs/`), so it is written
//! plainly.

/// The most parts an object is put together from.
pub const MOST_PARTS: u64 = 10_000;

/// The fewest bytes a part has, unless it is the last of its file: 8 MiB.
/// Stores ask for 5 MiB. More of them in one request make better use of a
/// link that is long, and all of them are held in memory until they are
/// sent.
pub const LEAST_PART: u64 = 8_388_608;

/// The most bytes of files that are fetched side by side, unless it takes
/// more to make the requests that are asked for in any case: 128 MiB.
pub const SIDE_BY_SIDE: u64 = 134_217_728;

/// How long a chunk may take to come, on average, if the part it is of is to
/// be sent before it is whole. A store gives a request up on which nothing
/// has come for 20 seconds or more.
pub const PACE_MILLIS: u64 = 5000;

/// How the chunks of a file are shared out among parts. Chunks and parts
/// are counted from 0 within the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    chunks: u64,
    /// How many chunks a part has.
    each: u64,
}

impl Cut {
    /// The parts of a file of `chunks` chunks, each of `chunk_size` bytes
    /// except the last. There are as many chunks in a part as it takes for
    /// [`LEAST_PART`], or more if there would be too many parts.
    pub fn of(chunks: u64, chunk_size: u32) -> Self {
        let size = if chunk_size == 0 {
            1
        } else {
            u64::from(chunk_size)
        };
        let enough = (LEAST_PART - 1) / size + 1;
        let few = chunks / MOST_PARTS + 1;
        let each = if enough < few { few } else { enough };
        Self { chunks, each }
    }

    /// How many chunks a part has, except the last.
    pub fn each(self) -> u64 {
        self.each
    }

    /// How many parts there are.
    pub fn count(self) -> u64 {
        if self.chunks == 0 {
            0
        } else {
            (self.chunks - 1) / self.each + 1
        }
    }

    /// The part that has chunk `chunk`.
    pub fn part_of(self, chunk: u64) -> u64 {
        chunk / self.each
    }

    /// The first chunk of part `part`, and the one after its last. There
    /// are none if the file has no such part.
    pub fn chunks_of(self, part: u64) -> (u64, u64) {
        if part >= self.count() {
            return (self.chunks, self.chunks);
        }
        let first = part * self.each;
        let left = self.chunks - first;
        if left < self.each {
            (first, self.chunks)
        } else {
            (first, first + self.each)
        }
    }
}

/// A MiB, of which tools give every part of an object a whole number.
const MIB: u64 = 1_048_576;

/// How large the parts are that tools send if nobody tells them otherwise, the
/// commonest first: `aws` and mux, rclone, the AWS console, `s3cmd`, and then
/// others. If two of them make as many parts, the first is taken, and an
/// object that was sent in the other is read.
const USUAL: [u64; 10] = [
    8 * MIB,
    5 * MIB,
    16 * MIB,
    15 * MIB,
    10 * MIB,
    50 * MIB,
    64 * MIB,
    100 * MIB,
    128 * MIB,
    32 * MIB,
];

/// Whether an object of `size` bytes is sent in `count` parts if each has
/// `part` bytes, except the last, which may have fewer.
fn is_cut(size: u64, count: u64, part: u64) -> bool {
    size > 0 && part > 0 && (size - 1) / part + 1 == count
}

/// How many bytes each part may have had, except the last, of an object of
/// `size` bytes that was sent in `count` parts: what is usual, or else the
/// fewest MiB. `None` if no whole number of MiB makes so many parts.
pub fn sent_in(size: u64, count: u64) -> Option<u64> {
    if size == 0 || count == 0 {
        return None;
    }
    let mut usual = 0;
    let mut next = 0;
    while next < USUAL.len() {
        if usual == 0 && is_cut(size, count, USUAL[next]) {
            usual = USUAL[next];
        }
        next += 1;
    }
    if usual > 0 {
        return Some(usual);
    }
    let least = (size - 1) / count;
    if least > u64::MAX - MIB {
        return None;
    }
    let part = (least / MIB + 1) * MIB;
    if is_cut(size, count, part) {
        Some(part)
    } else {
        None
    }
}

/// Which way a file goes to a store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// It is held in memory and sent in one request.
    Whole,
    /// Each part is sent as soon as its chunks are here, and the store
    /// puts them together.
    Parts,
    /// It is made whole on this machine first, and then sent.
    Staged,
}

/// Which way a file goes that has `many` parts. `any_order` says that the store
/// takes parts in any order, and `again` that the bytes of the file are
/// wanted a second time before it may have its name, to check it: what was
/// sent already is not here any more.
pub fn way(many: u64, any_order: bool, again: bool) -> Way {
    if many <= 1 {
        Way::Whole
    } else if any_order && !again {
        Way::Parts
    } else {
        Way::Staged
    }
}

/// How many requests to make at one time for `files` files of `bytes` bytes
/// together, when `asked` are to be made in any case and it pays to write
/// `small` small files at one time.
///
/// Each request fetches a file, or a part of a large one. For a tree of
/// small files the time goes on waiting for answers, and many at once wait
/// together. Of large files, all that are begun arrive at the same pace:
/// the more there are, the longer it is until the first is whole and can be
/// sent on. So there are as many as come to [`SIDE_BY_SIDE`], going by the
/// size the files have on average.
pub fn at_once(bytes: u64, files: u64, asked: u64, small: u64) -> u64 {
    if files == 0 || small <= asked {
        return asked;
    }
    let each = bytes / files;
    let each = if each == 0 { 1 } else { each };
    let many = SIDE_BY_SIDE / each;
    if many <= asked {
        asked
    } else if many < small {
        many
    } else {
        small
    }
}

/// How many chunks one request is to bring that is to bring about `length`,
/// and begins `at` chunks into a file of which `each` chunks leave together.
///
/// It ends where a part ends, the nearest. If two requests shared a part,
/// its first chunks would be the last of the one, and all that the other
/// brings of it would lie and wait for them.
pub fn to_a_seam(at: u64, length: u64, each: u64) -> u64 {
    if each <= 1 || length > u64::MAX - at {
        return length;
    }
    let end = at + length;
    let over = end % each;
    if over == 0 {
        return length;
    }
    let short = each - over;
    if over < short && over < length {
        length - over
    } else if short > u64::MAX - end {
        length
    } else {
        length + short
    }
}

/// How long a chunk takes to come, in milliseconds, going by a part of which
/// `in_a_row` chunks are here, from the first on, and the last of them came
/// `millis` after the first. One chunk by itself does not say it: then it is
/// taken to be what is `usual`.
pub fn pace(in_a_row: u64, millis: u64, usual: u64) -> u64 {
    if in_a_row < 2 {
        usual
    } else {
        millis / (in_a_row - 1)
    }
}

/// Whether to begin sending a part when `in_a_row` of its `all` chunks are
/// here, from the first on, and one comes every `pace` milliseconds.
///
/// A part that is whole is sent. Any other goes if its chunks come so
/// quickly that a store which is waiting for them does not lose patience.
pub fn leaves(in_a_row: u64, all: u64, pace: u64) -> bool {
    in_a_row >= all || in_a_row > 0 && pace <= PACE_MILLIS
}

/// Whether `more` bytes fit in memory beside the `held` that are there, if
/// `most` may be.
pub fn fits(held: u64, more: u64, most: u64) -> bool {
    held <= most && more <= most - held
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn a_file_is_cut_as_a_store_takes_it() {
        for (chunks, chunk_size, each, parts) in [
            (0, 1024 * 1024, 8, 0),
            (1, 1024 * 1024, 8, 1),
            (8, 1024 * 1024, 8, 1),
            (9, 1024 * 1024, 8, 2),
            // Chunks that are parts already, and that are not quite.
            (3, 16 * 1024 * 1024, 1, 3),
            (4, 3 * 1024 * 1024, 3, 2),
            (5000, 4096, 2048, 3),
            // 1 TiB, which would be 131,072 parts of 8 MiB.
            (1024 * 1024, 1024 * 1024, 105, 9987),
            (u64::MAX, 1, u64::MAX / MOST_PARTS + 1, MOST_PARTS),
            (1, 0, LEAST_PART, 1),
        ] {
            let cut = Cut::of(chunks, chunk_size);
            assert_eq!((cut.each(), cut.count()), (each, parts), "{chunks}");
        }
    }

    #[test]
    fn every_chunk_is_in_one_part() {
        for chunk_size in [1024 * 1024, 3 * 1024 * 1024, 16 * 1024 * 1024] {
            for chunks in 0..40 {
                let cut = Cut::of(chunks, chunk_size);
                let mut next = 0;
                for part in 0..cut.count() {
                    let (first, end) = cut.chunks_of(part);
                    assert_eq!(first, next);
                    assert!(first < end);
                    assert!((first..end).all(|chunk| cut.part_of(chunk) == part));
                    let bytes = (end - first) * u64::from(chunk_size);
                    assert!(bytes >= 5 * MIB || part + 1 == cut.count());
                    next = end;
                }
                assert_eq!(next, chunks);
                assert_eq!(cut.chunks_of(cut.count()), (chunks, chunks));
            }
        }
    }

    #[test]
    fn the_size_of_the_parts_is_found_from_how_many_there_are() {
        for (size, count, part) in [
            (9 * MIB, 2, Some(8 * MIB)),
            (1024 * MIB, 128, Some(8 * MIB)),
            (1024 * MIB, 205, Some(5 * MIB)),
            (1024 * MIB + 1, 69, Some(15 * MIB)),
            (1024 * MIB, 21, Some(50 * MIB)),
            (1024 * MIB, 11, Some(100 * MIB)),
            // As mux cuts 1 TiB, and rclone a file of 60 GiB.
            (1024 * 1024 * MIB, 9987, Some(105 * MIB)),
            (60 * 1024 * MIB, 8778, Some(7 * MIB)),
            // In one part, which may have been larger than the object.
            (3, 1, Some(8 * MIB)),
            (700 * MIB, 1, Some(700 * MIB)),
            (u64::MAX, 1, None),
            // Parts of a MB, and none at all.
            (1_000_000_000, 1000, None),
            (0, 1, None),
            (5, 0, None),
        ] {
            assert_eq!(sent_in(size, count), part, "{size} in {count}");
        }
    }

    #[test]
    fn a_file_goes_in_parts_if_the_store_and_the_check_let_it() {
        for (any_order, again) in [(true, true), (true, false), (false, true), (false, false)] {
            assert_eq!(way(0, any_order, again), Way::Whole);
            assert_eq!(way(1, any_order, again), Way::Whole);
            let large = if any_order && !again {
                Way::Parts
            } else {
                Way::Staged
            };
            assert_eq!(way(2, any_order, again), large);
        }
    }

    #[test]
    fn many_requests_are_made_for_small_files_only() {
        // A tree of small files, of none at all, and of empty ones.
        assert_eq!(at_once(2000 * 10_240, 2000, 8, 32), 32);
        assert_eq!(at_once(0, 0, 8, 32), 8);
        assert_eq!(at_once(0, 5, 8, 32), 32);
        // One large file, and many of them.
        assert_eq!(at_once(512 * MIB, 1, 8, 32), 8);
        assert_eq!(at_once(u64::MAX, 1000, 8, 32), 8);
        // In between, what comes to 128 MiB.
        assert_eq!(at_once(100 * 4 * MIB, 100, 8, 32), 32);
        assert_eq!(at_once(100 * 10 * MIB, 100, 8, 32), 12);
        // What is asked for is made in any case.
        assert_eq!(at_once(2000 * 10_240, 2000, 64, 32), 64);
        assert_eq!(at_once(512 * MIB, 1, 1, 32), 1);
        assert_eq!(at_once(2000 * 10_240, 2000, 8, 0), 8);
    }

    #[test]
    fn a_request_ends_where_a_part_ends() {
        // Nothing leaves together.
        assert_eq!(to_a_seam(3, 5, 1), 5);
        assert_eq!(to_a_seam(3, 5, 0), 5);
        for (at, length, end) in [
            (0, 8, 8),
            // The nearest: forward if both are as near.
            (0, 11, 8),
            (0, 12, 16),
            (8, 9, 16),
            (5, 13, 16),
            // The part it begins in is brought to its end in any case.
            (0, 1, 8),
            (5, 1, 8),
            (7, 2, 8),
            (15, 1, 16),
        ] {
            assert_eq!(at + to_a_seam(at, length, 8), end, "{at} {length}");
        }
        // There is no such end that a number could say.
        assert_eq!(to_a_seam(u64::MAX, 1, 8), 1);
        assert_eq!(to_a_seam(u64::MAX - 5, 5, 8), 5);
    }

    #[test]
    fn a_part_leaves_early_if_its_chunks_come_quickly() {
        // Whole, however long it took.
        assert!(leaves(8, 8, u64::MAX));
        assert!(leaves(1, 1, 0));
        // Not without its first chunk.
        assert!(!leaves(0, 8, 0));
        assert!(leaves(1, 8, 5000));
        assert!(!leaves(1, 8, 5001));
        assert!(!leaves(7, 8, u64::MAX));
    }

    #[test]
    fn a_pace_is_known_from_two_chunks_on() {
        assert_eq!(pace(0, 5000, 7), 7);
        assert_eq!(pace(1, 5000, 7), 7);
        assert_eq!(pace(2, 5000, 7), 5000);
        assert_eq!(pace(6, 5000, 7), 1000);
    }

    #[test]
    fn memory_is_given_up_to_its_limit() {
        assert!(fits(0, 10, 10));
        assert!(fits(4, 6, 10));
        assert!(!fits(4, 7, 10));
        assert!(!fits(11, 0, 10));
        assert!(!fits(1, u64::MAX, u64::MAX - 1));
    }
}
