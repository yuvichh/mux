//! What a request for a file over the web is answered with.
//!
//! A request may ask for a part of the file, and it may hang on which
//! version of the file there is: only this one, any but this one, or this
//! part if it is still this one and otherwise the whole. This module
//! decides what the answer is, and nothing else. It is translated to Lean
//! and proven (see `proofs/`), so it is written plainly, and it knows
//! nothing of headers: whoever calls it has read them, and has compared
//! the versions they name with the file that is there.

use crate::object::Told;

/// Which part of a file is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    /// All of it. A request that names no part, or none that can be read.
    Whole,
    /// Everything from this byte on.
    From(u64),
    /// The bytes from one to another, both of them included.
    Between {
        /// Where the first of them lies.
        first: u64,
        /// Where the last of them lies.
        last: u64,
    },
    /// This many bytes at the end.
    Last(u64),
}

/// What a request asks, held against the file that is there.
///
/// Each condition is [`Told::Unsaid`] if the request does not make it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    /// The part that is asked for.
    pub range: Range,
    /// The version the client wants and no other: `If-Match`, and
    /// `If-Unmodified-Since`.
    pub only: Told,
    /// The version the client holds already: `If-None-Match`, and
    /// `If-Modified-Since`.
    pub held: Told,
    /// The version the client holds the rest of: `If-Range`.
    pub rest_of: Told,
}

/// What the request is answered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The whole file.
    Whole,
    /// These bytes of it: `len` of them, from `offset`.
    Part {
        /// Where the first of them lies.
        offset: u64,
        /// How many they are.
        len: u64,
    },
    /// No bytes: the client holds this version already.
    Held,
    /// No bytes: this is not the version the client wants.
    Refused,
    /// No bytes: the file has none where the client asked for some.
    Outside,
}

fn between(first: u64, last: u64, size: u64) -> Answer {
    if first >= size {
        return Answer::Outside;
    }
    let end = if last < size { last + 1 } else { size };
    Answer::Part {
        offset: first,
        len: end - first,
    }
}

/// The part of a file of `size` bytes that `range` names. A file with no
/// bytes has no parts, so it is given whole whatever is asked for. A range
/// that ends before it begins is not one, and counts as not given.
fn part(range: Range, size: u64) -> Answer {
    if size == 0 {
        return Answer::Whole;
    }
    match range {
        Range::Whole => Answer::Whole,
        Range::From(first) => between(first, size, size),
        Range::Between { first, last } => {
            if last < first {
                Answer::Whole
            } else {
                between(first, last, size)
            }
        }
        Range::Last(len) => {
            if len == 0 {
                Answer::Outside
            } else {
                let len = if len < size { len } else { size };
                Answer::Part {
                    offset: size - len,
                    len,
                }
            }
        }
    }
}

/// What a request for a file of `size` bytes is answered with.
pub fn to(asked: Asked, size: u64) -> Answer {
    if matches!(asked.only, Told::Different) {
        return Answer::Refused;
    }
    if matches!(asked.held, Told::Same) {
        return Answer::Held;
    }
    if matches!(asked.rest_of, Told::Different) {
        return Answer::Whole;
    }
    part(asked.range, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Told::{Different, Same, Unsaid};

    const PLAIN: Asked = Asked {
        range: Range::Whole,
        only: Told::Unsaid,
        held: Told::Unsaid,
        rest_of: Told::Unsaid,
    };

    fn ranged(range: Range, size: u64) -> Answer {
        to(Asked { range, ..PLAIN }, size)
    }

    fn between(first: u64, last: u64) -> Range {
        Range::Between { first, last }
    }

    #[test]
    fn a_part_is_the_bytes_that_were_asked_for_and_are_there() {
        let part = |offset, len| Answer::Part { offset, len };
        for (range, expected) in [
            (Range::Whole, Answer::Whole),
            (Range::From(0), part(0, 10)),
            (Range::From(9), part(9, 1)),
            (Range::From(10), Answer::Outside),
            (between(2, 4), part(2, 3)),
            (between(9, 9), part(9, 1)),
            (between(8, u64::MAX), part(8, 2)),
            (between(10, 12), Answer::Outside),
            (between(4, 2), Answer::Whole),
            (Range::Last(3), part(7, 3)),
            (Range::Last(10), part(0, 10)),
            (Range::Last(u64::MAX), part(0, 10)),
            (Range::Last(0), Answer::Outside),
        ] {
            assert_eq!(ranged(range, 10), expected, "{range:?}");
        }
    }

    #[test]
    fn a_file_with_no_bytes_is_given_whole() {
        for range in [
            Range::Whole,
            Range::From(0),
            between(0, 0),
            Range::Last(0),
            Range::Last(5),
        ] {
            assert_eq!(ranged(range, 0), Answer::Whole, "{range:?}");
        }
    }

    #[test]
    fn the_conditions_come_before_the_part_and_in_order() {
        let asked = |only, held, rest_of| Asked {
            range: Range::From(4),
            only,
            held,
            rest_of,
        };
        let part = Answer::Part { offset: 4, len: 6 };
        for (only, held, rest_of, expected) in [
            (Unsaid, Unsaid, Unsaid, part),
            (Same, Different, Same, part),
            (Different, Same, Different, Answer::Refused),
            (Same, Same, Different, Answer::Held),
            (Unsaid, Unsaid, Different, Answer::Whole),
        ] {
            assert_eq!(to(asked(only, held, rest_of), 10), expected);
        }
    }
}
