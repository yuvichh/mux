//! Deciding which side, if either, can be updated without losing an edit.
//! Absence is never authority to delete a file on the other side.

/// A file compared to the last successful sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// There is no file here.
    Missing,
    /// The file still has the common digest.
    Original,
    /// Its digest differs or there is no common digest yet.
    Changed,
}

/// A two-way decision for one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Leave both copies alone.
    Keep,
    /// Copy the right file to the left.
    ToLeft,
    /// Copy the left file to the right.
    ToRight,
    /// Stop before applying the plan.
    Conflict,
}

/// A change may only replace an original, or fill a missing path.
pub fn decide(left: State, right: State, equal: bool) -> Action {
    if equal {
        return Action::Keep;
    }
    match (left, right) {
        (State::Missing, State::Missing) => Action::Keep,
        (State::Missing | State::Original, State::Changed) | (State::Missing, State::Original) => {
            Action::ToLeft
        }
        (State::Changed, State::Missing | State::Original) | (State::Original, State::Missing) => {
            Action::ToRight
        }
        (State::Changed, State::Changed) | (State::Original, State::Original) => Action::Conflict,
    }
}
