//! The sums of how much room a place has.
//!
//! A disk says it in blocks, and a drive in bytes. Some say how much there
//! is and how much is used, others how much is used and how much is free,
//! and the third number is worked out from the two. What these are the
//! numbers of is a [`Room`](crate::place::Room).
//!
//! This is translated to Lean and proven (see `proofs/`), so it is written
//! plainly.

/// `blocks` of `size` bytes, unless no number is as large.
pub fn times(blocks: u64, size: u64) -> Option<u64> {
    if size > 0 && blocks > u64::MAX / size {
        None
    } else {
        Some(blocks * size)
    }
}

/// Two numbers that are known, together.
pub fn sum(one: Option<u64>, other: Option<u64>) -> Option<u64> {
    match (one, other) {
        (Some(one), Some(other)) => {
            if one > u64::MAX - other {
                None
            } else {
                Some(one + other)
            }
        }
        _ => None,
    }
}

/// What is left of `total` without `part`: nothing if that is more, as in a
/// drive that holds more than it may.
pub fn rest(total: Option<u64>, part: Option<u64>) -> Option<u64> {
    match (total, part) {
        (Some(total), Some(part)) => {
            if part > total {
                Some(0)
            } else {
                Some(total - part)
            }
        }
        _ => None,
    }
}
