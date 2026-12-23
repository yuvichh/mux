//! When a file that is written to through a mount is saved.
//!
//! What is written goes into a draft on this machine, and the place gets the
//! file when it is whole. Nobody says when that is: programs open and close
//! files, and a mount is told of it. This module decides what is done then.
//! It is translated to Lean and proven (see `proofs/`), so it is written
//! plainly.

/// What is known of a draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Draft {
    /// Something was written to it, or cut from it, that the place does not
    /// have.
    pub written: bool,
    /// The place does not have the file at all, not even with nothing in it.
    pub new: bool,
    /// The file was removed, or another took its place.
    pub gone: bool,
}

/// What a mount is told of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// Somebody who has the file open closes it. That may be one of many,
    /// and waits to hear whether it is saved.
    Closed,
    /// Somebody wants the file to be saved now, and waits to hear of it.
    Synced,
    /// Nobody has the file open any more, and nobody hears what comes of it.
    Left,
}

/// What is done with a draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing, for now.
    Wait,
    /// It is saved.
    Save,
    /// It is thrown away: the place has all that is in it, or is not to
    /// have it.
    Drop,
}

/// What is done with a draft at this moment.
///
/// A new file in which nothing was written yet waits until nobody has it
/// open: a shell closes a file once before the program it starts writes to
/// it, and the place would get it twice.
pub fn step(it: Draft, moment: Moment) -> Step {
    if it.gone {
        return match moment {
            Moment::Left => Step::Drop,
            _ => Step::Wait,
        };
    }
    if it.written {
        return Step::Save;
    }
    match moment {
        Moment::Closed => Step::Wait,
        Moment::Synced => {
            if it.new {
                Step::Save
            } else {
                Step::Wait
            }
        }
        Moment::Left => {
            if it.new {
                Step::Save
            } else {
                Step::Drop
            }
        }
    }
}

/// What a draft is once it was saved.
pub fn saved(it: Draft) -> Draft {
    Draft {
        written: false,
        new: false,
        gone: it.gone,
    }
}

/// Whether a draft that could not be saved when nobody had it open any more
/// is put aside for whoever wrote it, and not thrown away.
pub fn is_put_aside(it: Draft) -> bool {
    it.written && !it.gone
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(written: bool, new: bool) -> Draft {
        Draft {
            written,
            new,
            gone: false,
        }
    }

    #[test]
    fn a_file_is_saved_when_it_is_closed_and_nothing_twice() {
        // `cp`: made, written, closed, and nobody has it open any more.
        let made = draft(false, true);
        assert_eq!(step(made, Moment::Closed), Step::Wait);
        let written = draft(true, true);
        assert_eq!(step(written, Moment::Closed), Step::Save);
        let done = saved(written);
        assert_eq!(done, draft(false, false));
        assert_eq!(step(done, Moment::Closed), Step::Wait);
        assert_eq!(step(done, Moment::Synced), Step::Wait);
        assert_eq!(step(done, Moment::Left), Step::Drop);
        // `touch`: nothing is ever written.
        assert_eq!(step(made, Moment::Left), Step::Save);
        assert_eq!(step(made, Moment::Synced), Step::Save);
        // It could not be saved when it was closed, and is tried once more.
        assert_eq!(step(written, Moment::Left), Step::Save);
        assert!(is_put_aside(written) && !is_put_aside(made));
    }

    #[test]
    fn a_file_that_was_removed_does_not_come_back() {
        for (written, new) in [(false, false), (false, true), (true, false), (true, true)] {
            let gone = Draft {
                gone: true,
                ..draft(written, new)
            };
            assert_eq!(step(gone, Moment::Closed), Step::Wait);
            assert_eq!(step(gone, Moment::Synced), Step::Wait);
            assert_eq!(step(gone, Moment::Left), Step::Drop);
            assert!(!is_put_aside(gone));
            assert!(saved(gone).gone);
        }
    }
}
