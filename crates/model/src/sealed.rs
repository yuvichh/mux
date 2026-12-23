//! Where the bytes of a file are in its encrypted form: pure arithmetic.
//!
//! An encrypted file is a header and then blocks. Each block holds
//! [`BLOCK`] bytes of the file, the last one what is left of them, and
//! [`TAG`] bytes more that show it is as it was written. So the size of
//! either form says the size of the other, and a range of either is in a
//! run of blocks that can be read without the rest.
//!
//! This is the layout of `rclone crypt`.
//!
//! This module is translated to Lean and proven (see `proofs/`), so it is
//! written plainly.

/// The bytes before the first block: what kind of file it is, and the
/// number its encryption starts from.
pub const HEADER: u64 = 32;

/// The bytes of a file that a block holds, unless it is the last.
pub const BLOCK: u64 = 65_536;

/// The bytes a block has more than it holds.
pub const TAG: u64 = 16;

/// The bytes of a block in an encrypted file, unless it is the last: what
/// it holds, and the tag.
pub const SEALED_BLOCK: u64 = 65_552;

/// The largest file there can be an encrypted form of. The encrypted form
/// has more bytes, and it has to be a size as well.
pub const LARGEST: u64 = 4_611_686_018_427_387_904;

/// Some blocks that follow one another, and where in the first of them
/// something begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// The first block.
    pub first: u64,
    /// How many there are.
    pub count: u64,
    /// The bytes of the first block that come before.
    pub skip: u64,
}

/// A range of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    /// The first byte.
    pub offset: u64,
    /// How many there are.
    pub len: u64,
}

/// The size of the encrypted form of a file of `size` bytes. `None` for a
/// file larger than [`LARGEST`].
pub fn sealed_size(size: u64) -> Option<u64> {
    if size > LARGEST {
        return None;
    }
    let blocks = size / BLOCK * SEALED_BLOCK;
    let rest = size % BLOCK;
    if rest == 0 {
        Some(HEADER + blocks)
    } else {
        Some(HEADER + blocks + rest + TAG)
    }
}

/// The size of the file whose encrypted form has `encrypted` bytes. `None` if
/// no file has one of that size, as when the end was cut off.
pub fn opened_size(encrypted: u64) -> Option<u64> {
    if encrypted < HEADER {
        return None;
    }
    let blocks = encrypted - HEADER;
    let whole = blocks / SEALED_BLOCK;
    let rest = blocks % SEALED_BLOCK;
    let size = if rest == 0 {
        whole * BLOCK
    } else if rest <= TAG {
        return None;
    } else {
        whole * BLOCK + (rest - TAG)
    };
    if size > LARGEST { None } else { Some(size) }
}

/// The blocks of `block` bytes that `range` is in. `block` is not zero, and
/// `range` is not empty.
fn run_of(range: Range, block: u64) -> Run {
    let first = range.offset / block;
    let last = (range.offset + (range.len - 1)) / block;
    Run {
        first,
        count: last - first + 1,
        skip: range.offset % block,
    }
}

/// The blocks that hold `range` of a file. `range` is not empty.
pub fn blocks_of(range: Range) -> Run {
    run_of(range, BLOCK)
}

/// The blocks that hold `range` of an encrypted file, which is not empty
/// and is counted from the end of the header.
pub fn blocks_of_sealed(range: Range) -> Run {
    run_of(range, SEALED_BLOCK)
}

/// Where the blocks of `run` begin, and where they or the file end, for
/// blocks of `block` bytes in a file whose last byte is before `end`.
fn range_of(run: Run, block: u64, end: u64) -> Range {
    let offset = run.first * block;
    let after = (run.first + run.count) * block;
    if after < end {
        Range {
            offset,
            len: after - offset,
        }
    } else {
        Range {
            offset,
            len: end - offset,
        }
    }
}

/// What the blocks of `run` hold of a file of `size` bytes. The run is one
/// of blocks the file has.
pub fn held_by(run: Run, size: u64) -> Range {
    range_of(run, BLOCK, size)
}

/// Where the blocks of `run` are in the encrypted form, which has
/// `encrypted` bytes. The run is one of blocks it has.
pub fn sealed_in(run: Run, encrypted: u64) -> Range {
    let blocks = range_of(run, SEALED_BLOCK, encrypted - HEADER);
    Range {
        offset: HEADER + blocks.offset,
        len: blocks.len,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_is_what_it_holds_and_the_tag() {
        assert_eq!(SEALED_BLOCK, BLOCK + TAG);
    }

    #[test]
    fn the_sizes_are_those_rclone_gives() {
        // From `TestEncryptedSize` of rclone.
        for (size, sealed) in [
            (0, 32),
            (1, 32 + 16 + 1),
            (65_536, 32 + 16 + 65_536),
            (65_537, 32 + 16 + 65_536 + 16 + 1),
            (1 << 20, 32 + 16 * (16 + 65_536)),
            ((1 << 20) + 65_535, 32 + 16 * (16 + 65_536) + 16 + 65_535),
            (1 << 30, 32 + 16_384 * (16 + 65_536)),
            ((1 << 40) + 1, 32 + 16_777_216 * (16 + 65_536) + 16 + 1),
        ] {
            assert_eq!(sealed_size(size), Some(sealed), "{size}");
            assert_eq!(opened_size(sealed), Some(size), "{sealed}");
        }
    }

    #[test]
    fn a_size_no_encrypted_file_has_is_refused() {
        // From `TestDecryptedSize`: no header, and a block with no bytes.
        for sealed in [0, 1, 31, 33, 32 + 16, 32 + 16 + 65_536 + 1] {
            assert_eq!(opened_size(sealed), None, "{sealed}");
        }
        assert_eq!(sealed_size(LARGEST + 1), None);
        assert!(sealed_size(LARGEST).is_some());
        assert_eq!(opened_size(u64::MAX), None);
    }

    #[test]
    fn a_range_is_in_the_blocks_that_are_read_for_it() {
        let size = 3 * BLOCK + 5;
        let sealed = sealed_size(size).unwrap();
        for offset in [0, 1, BLOCK - 1, BLOCK, 3 * BLOCK, size - 1] {
            for len in [1, 2, BLOCK, BLOCK + 1, size - offset] {
                if offset + len > size {
                    continue;
                }
                let run = blocks_of(Range { offset, len });
                let held = held_by(run, size);
                assert_eq!(held.offset + run.skip, offset);
                assert!(run.skip + len <= held.len);
                let there = sealed_in(run, sealed);
                assert_eq!(there.len, held.len + run.count * TAG);
            }
        }
        // Two bytes that are on both sides of an edge are in two blocks.
        let run = blocks_of(Range {
            offset: BLOCK - 1,
            len: 2,
        });
        assert_eq!((run.first, run.count, run.skip), (0, 2, BLOCK - 1));
    }
}
