//! What a request that would change a place over the web is answered with.
//!
//! Somebody asks for a file to be saved, a folder to be made, or something
//! to be removed, moved or copied. Whether that is done hangs on what is
//! there, on what the request makes a condition, and on whether somebody
//! else holds a lock. This module decides it, and which locks count. It is
//! translated to Lean and proven (see `proofs/`), so it is written plainly,
//! and it knows nothing of headers: whoever calls it has read them, and has
//! looked at the place.

use crate::object::Told;

/// What is at an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum There {
    /// Nothing.
    Nothing,
    /// A file.
    File,
    /// A folder.
    Folder,
}

/// The address that would change, and what stands in the way of that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
    /// What is there.
    pub there: There,
    /// Whether what it lies in is a folder that is there.
    pub in_folder: bool,
    /// Whether somebody else holds a lock on it: one that the request does
    /// not show the token of.
    pub locked: bool,
    /// The version the client wants to be there and no other: `If-Match`,
    /// `If-Unmodified-Since` and `If`.
    pub only: Told,
    /// The version the client wants not to be there: `If-None-Match`.
    pub held: Told,
}

/// What the request is answered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It is to be done, and something is then where nothing was.
    Made,
    /// It is to be done, and nothing new is there then.
    Done,
    /// There is nothing to do it with.
    Absent,
    /// There is no folder to put it in.
    NoFolder,
    /// What is there does not allow it.
    Taken,
    /// It would be put where it is, or into itself.
    Itself,
    /// Somebody else holds a lock.
    Locked,
    /// What the request made a condition is not so.
    Refused,
}

/// What the lock and the conditions leave of `verdict`. They are looked at
/// last: whoever asks for what cannot be done is told that first. And a
/// client that shows a lock which is none any more learns that, and not only
/// that somebody has one.
fn unless_kept(spot: Spot, verdict: Verdict) -> Verdict {
    if matches!(spot.only, Told::Different) {
        return Verdict::Refused;
    }
    if matches!(spot.held, Told::Same) {
        return Verdict::Refused;
    }
    if spot.locked {
        return Verdict::Locked;
    }
    verdict
}

/// Whether a file is to be saved at `spot`: over one that is there, or
/// where nothing is.
pub fn save(spot: Spot) -> Verdict {
    if !spot.in_folder {
        return Verdict::NoFolder;
    }
    match spot.there {
        There::Folder => Verdict::Taken,
        There::File => unless_kept(spot, Verdict::Done),
        There::Nothing => unless_kept(spot, Verdict::Made),
    }
}

/// Whether a folder is to be made at `spot`, where nothing may be.
pub fn make_folder(spot: Spot) -> Verdict {
    if !matches!(spot.there, There::Nothing) {
        return Verdict::Taken;
    }
    if !spot.in_folder {
        return Verdict::NoFolder;
    }
    unless_kept(spot, Verdict::Made)
}

/// Whether what is at `spot` is to be removed.
pub fn remove(spot: Spot) -> Verdict {
    if matches!(spot.there, There::Nothing) {
        return Verdict::Absent;
    }
    unless_kept(spot, Verdict::Done)
}

/// Whether what is `from` one address is to be brought to `spot`, by moving
/// or by copying it. `apart` says that neither address is the other or lies
/// in it, and `over` that what is at `spot` may be removed for it.
pub fn bring(from: There, spot: Spot, apart: bool, over: bool) -> Verdict {
    if matches!(from, There::Nothing) {
        return Verdict::Absent;
    }
    if !apart {
        return Verdict::Itself;
    }
    if !spot.in_folder {
        return Verdict::NoFolder;
    }
    if matches!(spot.there, There::Nothing) {
        return unless_kept(spot, Verdict::Made);
    }
    if !over {
        return Verdict::Refused;
    }
    unless_kept(spot, Verdict::Done)
}

/// How something that is locked lies to what would change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lies {
    /// Neither lies in the other.
    Apart,
    /// They are the same.
    Here,
    /// It is the folder that what would change lies right in.
    Holds,
    /// It is a folder further up.
    Above,
    /// It lies in what would change.
    Below,
}

/// Whether a lock on something that `lies` there is one on what would
/// change. A lock that is `deep` is on all that lies in a folder. One that
/// is not is on the folder, which is changed by what `adds` a name to it or
/// takes one away. A change is `whole` if all that lies in the thing changes
/// with it.
pub fn bars(lies: Lies, deep: bool, adds: bool, whole: bool) -> bool {
    match lies {
        Lies::Apart => false,
        Lies::Here => true,
        Lies::Holds => deep || adds,
        Lies::Above => deep,
        Lies::Below => whole,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use There::{File, Folder, Nothing};
    use Verdict::{Absent, Done, Itself, Locked, Made, NoFolder, Refused, Taken};

    const FREE: Spot = Spot {
        there: Nothing,
        in_folder: true,
        locked: false,
        only: Told::Unsaid,
        held: Told::Unsaid,
    };

    fn with(there: There) -> Spot {
        Spot { there, ..FREE }
    }

    #[test]
    fn what_can_be_done_is_done() {
        assert_eq!([save(FREE), save(with(File))], [Made, Done]);
        assert_eq!(make_folder(FREE), Made);
        assert_eq!([remove(with(File)), remove(with(Folder))], [Done, Done]);
        assert_eq!(bring(File, FREE, true, false), Made);
        assert_eq!(bring(Folder, with(File), true, true), Done);
    }

    #[test]
    fn what_cannot_be_done_is_said() {
        let nowhere = Spot {
            in_folder: false,
            ..FREE
        };
        assert_eq!(save(with(Folder)), Taken);
        assert_eq!([save(nowhere), make_folder(nowhere)], [NoFolder, NoFolder]);
        assert_eq!(
            [make_folder(with(File)), make_folder(with(Folder))],
            [Taken, Taken]
        );
        assert_eq!(remove(FREE), Absent);
        assert_eq!(bring(Nothing, FREE, true, true), Absent);
        assert_eq!(bring(File, nowhere, true, true), NoFolder);
        assert_eq!(bring(File, with(File), false, true), Itself);
        assert_eq!(bring(File, with(File), true, false), Refused);
    }

    #[test]
    fn a_lock_is_on_what_it_is_said_to_be_on() {
        let of = |lies| {
            [(false, false), (false, true), (true, false), (true, true)]
                .map(|(adds, whole)| bars(lies, false, adds, whole))
        };
        assert_eq!(of(Lies::Apart), [false; 4]);
        assert_eq!(of(Lies::Here), [true; 4]);
        assert_eq!(of(Lies::Holds), [false, false, true, true]);
        assert_eq!(of(Lies::Above), [false; 4]);
        assert_eq!(of(Lies::Below), [false, true, false, true]);
        assert!(bars(Lies::Above, true, false, false));
        assert!(!bars(Lies::Apart, true, true, true));
    }

    #[test]
    fn locks_and_conditions_are_kept_everywhere() {
        let ways: [fn(Spot) -> Verdict; 4] = [
            save,
            make_folder,
            |spot| {
                remove(Spot {
                    there: File,
                    ..spot
                })
            },
            |spot| bring(File, spot, true, true),
        ];
        let locked = Spot {
            locked: true,
            ..FREE
        };
        let both = Spot {
            only: Told::Different,
            ..locked
        };
        let another = Spot {
            only: Told::Different,
            ..FREE
        };
        let held = Spot {
            held: Told::Same,
            ..FREE
        };
        let fits = Spot {
            only: Told::Same,
            held: Told::Different,
            ..FREE
        };
        for way in ways {
            assert_eq!([way(locked), way(both)], [Locked, Refused]);
            assert_eq!([way(another), way(held)], [Refused, Refused]);
            assert!(matches!(way(fits), Made | Done));
        }
    }
}
