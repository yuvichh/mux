//! When a place that is shown is listed again.
//!
//! What others change in a place is seen only by looking again, and that
//! takes a while. So a listing is taken to be right for some time: the
//! longer it took to make, the longer. This module decides what is done when
//! somebody wants to see one. Times are in milliseconds. It is translated to
//! Lean and proven (see `proofs/`), so it is written plainly.

/// What is done with a listing that somebody wants to see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fresh {
    /// It is shown as it is.
    Right,
    /// It is made again first.
    Again,
    /// It is shown as it is, and made again meanwhile.
    Meanwhile,
}

/// For how long a listing that took `took` is taken to be right: a second,
/// or ten times as long as it took. So whoever shows a place that is far away
/// or large is not busy listing it.
pub fn lasts(took: u64) -> u64 {
    if took <= 100 {
        return 1000;
    }
    if took > 1_844_674_407_370_955_161 {
        return u64::MAX;
    }
    took * 10
}

/// What is done with a listing of the age `age` that took `took`.
///
/// It is waited for if that takes less than `patience`, or no more than a
/// thousandth of its age: a place that nobody has looked at since yesterday is
/// not shown as it was then. Whoever goes from folder to folder would wait
/// for each of them, so what is one of many is given less `patience`.
pub fn look(age: u64, took: u64, patience: u64) -> Fresh {
    if age < lasts(took) {
        return Fresh::Right;
    }
    if took < patience {
        return Fresh::Again;
    }
    if took <= age / 1000 {
        Fresh::Again
    } else {
        Fresh::Meanwhile
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_lasts_the_longer_the_longer_it_took() {
        for (took, expected) in [(0, 1000), (100, 1000), (101, 1010), (30_000, 300_000)] {
            assert_eq!(lasts(took), expected);
            for patience in [0, 250, u64::MAX] {
                assert_eq!(look(expected - 1, took, patience), Fresh::Right);
                assert_ne!(look(expected, took, patience), Fresh::Right);
            }
        }
        assert_eq!(lasts(u64::MAX / 10), u64::MAX / 10 * 10);
        assert_eq!(lasts(u64::MAX / 10 + 1), u64::MAX);
    }

    #[test]
    fn only_what_is_quick_or_very_old_is_waited_for() {
        assert_eq!(look(2490, 249, 250), Fresh::Again);
        assert_eq!(look(2500, 250, 250), Fresh::Meanwhile);
        assert_eq!(look(249_999, 250, 250), Fresh::Meanwhile);
        assert_eq!(look(250_000, 250, 250), Fresh::Again);
        assert_eq!(look(1000, 0, 0), Fresh::Again);
        assert_eq!(look(39_999, 40, 0), Fresh::Meanwhile);
        assert_eq!(look(40_000, 40, 0), Fresh::Again);
        assert_eq!(look(u64::MAX, u64::MAX, 0), Fresh::Meanwhile);
    }
}
