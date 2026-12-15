//! What a place in a store of objects decides.
//!
//! A store of objects is asked what it holds and answers, and a place in
//! one acts on the answers: whether an object is still the one that was
//! found, and what to do with each file as the place is made ready to be
//! written to. This module is those decisions and nothing else. It is
//! translated to Lean and proven (see `proofs/`), so it is written
//! plainly, and it knows nothing of stores, sizes or times: whoever calls
//! it has asked, and compared.

/// What two answers of a store say of one thing that tells a version of an
/// object from another, such as a tag the store gives it, or the time it
/// was last changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    /// One of the two does not say. A listing and a single answer do not
    /// always give the same things.
    Unsaid,
    /// Both say, and say the same.
    Same,
    /// Both say, and differ.
    Different,
}

fn differs(told: Told) -> bool {
    matches!(told, Told::Different)
}

/// Whether what a store says of an object now is what it said when the
/// object was found, as far as both answers say: it is an object, of the
/// same size, and nothing that both give differs.
pub fn still_is(is_object: bool, same_size: bool, tag: Told, time: Told) -> bool {
    is_object && same_size && !differs(tag) && !differs(time)
}

/// How much of a file this machine holds, made ready for the store and
/// not sent yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Here {
    /// None of it.
    Nothing,
    /// Some of its chunks, checked.
    Part,
    /// All of it: an earlier run made it whole, and did not send it.
    Whole,
}

/// What this machine knows of one file as a place in a store is made
/// ready, before the store is asked anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Known {
    /// The file has no bytes, so nothing of it is ever fetched.
    pub empty: bool,
    /// How much of the file this machine holds.
    pub here: Here,
    /// A digest is known for every chunk of the file.
    pub vouched: bool,
}

/// What a store is asked about a file before anything is done with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Nothing.
    Nothing,
    /// Whether it has an object for the file, of the file's size.
    WhetherThere,
    /// Whether the object it has for the file is right: every chunk of it
    /// has its digest. Finding out reads the whole object.
    WhetherRight,
}

/// What is done with a file as a place in a store is made ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// It is sent now, from this machine, where it is whole.
    Send,
    /// It is in the store already and counts as held. Nothing is sent.
    Found,
    /// What this machine holds of it is carried on with.
    CarryOn,
    /// Nothing of it is held anywhere. It is fetched.
    Fetch,
}

/// What the store is asked about a file of which this much is known.
///
/// What is whole on this machine is sent whatever the store has, and what
/// is partly here is carried on with, so nothing is asked of either. A
/// file with no bytes is cheap to ask about. And an object is read back
/// only where every chunk of it could be checked and this machine holds
/// none of them.
pub fn ask(known: Known) -> Ask {
    if known.empty {
        return Ask::WhetherThere;
    }
    match known.here {
        Here::Whole | Here::Part => Ask::Nothing,
        Here::Nothing => {
            if known.vouched {
                Ask::WhetherRight
            } else {
                Ask::Nothing
            }
        }
    }
}

/// What is done with a file of which this much is known, once the store
/// has answered what [`ask`] has it asked. `yes` is the answer, and means
/// nothing if nothing was asked.
pub fn start(known: Known, yes: bool) -> Start {
    if known.empty {
        return if yes { Start::Found } else { Start::Send };
    }
    match known.here {
        Here::Whole => Start::Send,
        Here::Part => Start::CarryOn,
        Here::Nothing => {
            if known.vouched && yes {
                Start::Found
            } else {
                Start::Fetch
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOLD: [Told; 3] = [Told::Unsaid, Told::Same, Told::Different];

    #[test]
    fn an_object_is_the_one_found_unless_something_both_answers_give_differs() {
        for tag in TOLD {
            for time in TOLD {
                let differs = tag == Told::Different || time == Told::Different;
                assert_eq!(
                    still_is(true, true, tag, time),
                    !differs,
                    "{tag:?} {time:?}"
                );
                assert!(!still_is(false, true, tag, time));
                assert!(!still_is(true, false, tag, time));
            }
        }
    }

    const HERE: [Here; 3] = [Here::Nothing, Here::Part, Here::Whole];

    fn known(empty: bool, here: Here, vouched: bool) -> Known {
        Known {
            empty,
            here,
            vouched,
        }
    }

    #[test]
    fn a_file_with_no_bytes_is_sent_once_and_found_from_then_on() {
        for here in HERE {
            for vouched in [false, true] {
                let empty = known(true, here, vouched);
                assert_eq!(ask(empty), Ask::WhetherThere);
                assert_eq!(start(empty, false), Start::Send);
                assert_eq!(start(empty, true), Start::Found);
            }
        }
    }

    #[test]
    fn what_is_whole_here_is_sent_and_what_is_partly_here_is_carried_on_with() {
        for vouched in [false, true] {
            for yes in [false, true] {
                let whole = known(false, Here::Whole, vouched);
                assert_eq!(ask(whole), Ask::Nothing);
                assert_eq!(start(whole, yes), Start::Send);
                let part = known(false, Here::Part, vouched);
                assert_eq!(ask(part), Ask::Nothing);
                assert_eq!(start(part, yes), Start::CarryOn);
            }
        }
    }

    #[test]
    fn what_the_store_holds_is_taken_only_if_it_could_be_checked_and_was_right() {
        let vouched = known(false, Here::Nothing, true);
        assert_eq!(ask(vouched), Ask::WhetherRight);
        assert_eq!(start(vouched, true), Start::Found);
        assert_eq!(start(vouched, false), Start::Fetch);
        let unknown = known(false, Here::Nothing, false);
        assert_eq!(ask(unknown), Ask::Nothing);
        assert_eq!(start(unknown, true), Start::Fetch);
        assert_eq!(start(unknown, false), Start::Fetch);
    }
}
