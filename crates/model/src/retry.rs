//! When to try again.
//!
//! One rule for every supplier and one for every store, whatever it is, so
//! that no backend invents its own. They are translated to Lean and proven
//! (see `proofs/`), so they are written plainly.

/// The longest wait between two attempts, in seconds.
pub const LONGEST_WAIT: u64 = 30;

/// How long to wait, in seconds, before trying a supplier again after it
/// has failed `failures` times in a row: twice as long each time, up to
/// [`LONGEST_WAIT`].
pub fn wait_seconds(failures: u32) -> u64 {
    // Thirty-two seconds is already past the longest wait, so the doubling
    // need go no further, and the shift cannot overflow.
    let doubled = 1u64 << if failures < 5 { failures } else { 5 };
    if doubled < LONGEST_WAIT {
        doubled
    } else {
        LONGEST_WAIT
    }
}

/// How many times a request to a store is made again.
pub const TIMES: u32 = 5;

/// What was wrong with the answer to a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The store says that it is asked too much, or by too many at once.
    Busy,
    /// The store met with a fault of its own.
    Broken,
    /// No answer came, or not all of it.
    Cut,
}

/// A request to a store that has gone wrong, and would do no harm if it
/// were made again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Met {
    /// What was wrong.
    pub trouble: Trouble,
    /// Whether it asked for the bytes of a file. The engine makes many of
    /// those at once.
    pub reads: bool,
    /// Whether the store was ever reached: it has answered a request, or a
    /// connection to it was made.
    pub reached: bool,
    /// How many times it was made again already.
    pub tried: u32,
}

/// How many thousandths of a second to wait before a request is made again
/// for the first time, if the store does not say. Most of what goes wrong
/// is over by then, and a copy of many small files should not notice it.
const FIRST_PAUSE: u64 = 100;

/// How many thousandths of a second to wait before a request is made again
/// that was made again `tried` times already: four times as long each time.
/// All of them together are half a minute, which is less than the time a
/// transfer waits before it says that nothing moves.
fn pause(tried: u32) -> u64 {
    match tried {
        0 => FIRST_PAUSE,
        1 => 4 * FIRST_PAUSE,
        2 => 16 * FIRST_PAUSE,
        3 => 64 * FIRST_PAUSE,
        _ => 256 * FIRST_PAUSE,
    }
}

/// How many thousandths of a second to wait before a request is made again,
/// or `None` if it is not. `said` is how many seconds the store says to
/// wait, if it says so.
///
/// A store that is busy is not asked for the same bytes again: the engine is
/// told, and asks for fewer at once. A store that was never reached may well
/// not be there, and whoever wrote its address wrong should know it now.
pub fn again(met: Met, said: Option<u64>) -> Option<u64> {
    let pointless = match met.trouble {
        Trouble::Busy => met.reads,
        Trouble::Broken => false,
        Trouble::Cut => !met.reached,
    };
    if pointless || met.tried >= TIMES {
        return None;
    }
    match said {
        Some(wait) => {
            if wait <= LONGEST_WAIT {
                Some(wait * 1000)
            } else {
                None
            }
        }
        None => Some(pause(met.tried)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_made_again_a_few_times_after_longer_and_longer_waits() {
        let met = |trouble, tried| Met {
            trouble,
            reads: false,
            reached: true,
            tried,
        };
        for trouble in [Trouble::Busy, Trouble::Broken, Trouble::Cut] {
            let waits: Vec<_> = (0..7)
                .map(|tried| again(met(trouble, tried), None))
                .collect();
            let expected = [100, 400, 1600, 6400, 25_600].map(Some);
            assert_eq!(waits[..5], expected, "{trouble:?}");
            assert_eq!(waits[5..], [None, None], "{trouble:?}");
        }
        let busy = met(Trouble::Busy, 0);
        for (said, wait) in [(0, Some(0)), (30, Some(30_000)), (31, None)] {
            assert_eq!(again(busy, Some(said)), wait, "{said}");
        }
        // The engine is told, and asks for less.
        let reads = Met {
            reads: true,
            ..busy
        };
        assert_eq!(again(reads, None), None);
        // Nothing may be there at all.
        let nobody = Met {
            reached: false,
            ..met(Trouble::Cut, 0)
        };
        assert_eq!(again(nobody, None), None);
    }

    #[test]
    fn the_wait_doubles_up_to_a_limit() {
        let waits: Vec<u64> = (0..8).map(wait_seconds).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(wait_seconds(u32::MAX), LONGEST_WAIT);
    }
}

/// Bounded proof, run by `just kani`: for every count of failures, the wait
/// is at least a second, never past the limit, and never shorter than the
/// wait before it.
#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn the_wait_never_shrinks_and_stays_in_bounds() {
        let failures: u32 = kani::any();
        let wait = wait_seconds(failures);
        assert!(1 <= wait && wait <= LONGEST_WAIT);
        if failures > 0 {
            assert!(wait_seconds(failures - 1) <= wait);
        }
    }
}
