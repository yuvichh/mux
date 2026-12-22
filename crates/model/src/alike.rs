//! Whether two files have the same bytes, by reading as little as will
//! tell.
//!
//! A place may say something of the bytes of a file without their being
//! read. This module says by what kind of digest two files are compared
//! first, and what it means that the two digests are the same or are not.
//! It is translated to Lean and proven (see `proofs/`), so it is written
//! plainly, and it knows nothing of places or bytes: whoever calls it works
//! out the digests, and compares them.

use crate::artifact::DigestKind;

/// What a place says of the bytes of one file without their being read, by
/// the kind of digest it gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// Nothing.
    Nothing,
    /// The digest they have.
    Digest(DigestKind),
    /// A digest they may have. The place cannot tell whether it is theirs
    /// or something else.
    Hint(DigestKind),
}

/// A comparison of two files by one kind of digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// The kind of digest both are compared by.
    pub kind: DigestKind,
    /// Whether it settles the matter if the two differ. If not, one of the
    /// two may be a hint, which says nothing unless it is the same as the
    /// other. If so, a hint must not be used: what a place does not give
    /// as the digest of the bytes is worked out by reading them.
    pub settles: bool,
}

/// The comparison that settles the matter whatever the places say: both
/// files are read.
pub const READ: Look = Look {
    kind: DigestKind::Sha256,
    settles: true,
};

/// How two files are compared first. By a digest that one of them has, so
/// that at most the other is read. If neither has one, by a hint. If there
/// is no hint either, both are read.
pub fn first(ours: Said, theirs: Said) -> Look {
    match (theirs, ours) {
        (Said::Digest(kind), _) | (_, Said::Digest(kind)) => Look {
            kind,
            settles: true,
        },
        (Said::Hint(kind), _) | (_, Said::Hint(kind)) => Look {
            kind,
            settles: false,
        },
        (Said::Nothing, Said::Nothing) => READ,
    }
}

/// Whether the two files are the same, when their digests in `look` are
/// `equal` or are not. `None` if that does not tell. Then [`READ`] does.
pub fn verdict(look: Look, equal: bool) -> Option<bool> {
    if equal {
        Some(true)
    } else if look.settles {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DigestKind::{Dropbox, Md5, Sha256};
    use Said::{Digest, Hint, Nothing};

    #[test]
    fn a_digest_goes_before_a_hint_and_a_hint_before_reading_both() {
        for (ours, theirs, kind, settles) in [
            (Nothing, Nothing, Sha256, true),
            (Digest(Dropbox), Nothing, Dropbox, true),
            (Nothing, Digest(Dropbox), Dropbox, true),
            (Digest(Sha256), Digest(Dropbox), Dropbox, true),
            (Digest(Sha256), Hint(Md5), Sha256, true),
            (Hint(Md5), Digest(Sha256), Sha256, true),
            (Hint(Md5), Nothing, Md5, false),
            (Nothing, Hint(Md5), Md5, false),
            (Hint(Md5), Hint(Md5), Md5, false),
        ] {
            let look = first(ours, theirs);
            assert_eq!(look, Look { kind, settles }, "{ours:?} {theirs:?}");
        }
    }

    #[test]
    fn a_hint_that_differs_does_not_tell() {
        let look = first(Nothing, Hint(Md5));
        assert_eq!(verdict(look, true), Some(true));
        assert_eq!(verdict(look, false), None);
        assert_eq!(verdict(READ, true), Some(true));
        assert_eq!(verdict(READ, false), Some(false));
    }
}
