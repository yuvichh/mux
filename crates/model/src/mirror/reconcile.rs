//! Deciding which side, if either, can be updated or removed without losing an edit.

/// A file compared to the last successful sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// There is no file here, and there was none at the last sync.
    Absent,
    /// There was a file here at the last sync, and it has been removed.
    Deleted,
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
    /// Remove the left copy because the right side deleted it.
    DeleteLeft,
    /// Remove the right copy because the left side deleted it.
    DeleteRight,
    /// Stop or apply the chosen conflict policy.
    Conflict,
}

/// How to handle a conflict between the two folders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Conflict {
    /// Stop before changing either folder.
    #[default]
    Stop,
    /// Keep the first folder's state.
    Left,
    /// Keep the second folder's state.
    Right,
    /// Keep the newer copy by modification time, or stop on a tie.
    Newer,
    /// Keep the older copy by modification time, or stop on a tie.
    Older,
    /// Keep the larger copy in bytes, or stop on a tie.
    Larger,
    /// Keep the smaller copy in bytes, or stop on a tie.
    Smaller,
    /// Preserve both copies under deterministic names so neither edit is lost.
    KeepBoth,
}

/// Comparison of the relevant attribute (time or size) between two existing files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// The left file has the larger value (newer time or more bytes).
    LeftGreater,
    /// The right file has the larger value (newer time or more bytes).
    RightGreater,
    /// Values are equal or unavailable.
    EqualOrUnknown,
}

/// Outcome of resolving a single conflict under a [`Conflict`] policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Stop before modifying either folder.
    Stop,
    /// Copy the left file to the right.
    KeepLeft,
    /// Copy the right file to the left.
    KeepRight,
    /// Delete the left file (only when right deleted it and right wins).
    DeleteLeft,
    /// Delete the right file (only when left deleted it and left wins).
    DeleteRight,
    /// Keep both versions on both sides under distinct paths.
    KeepBoth,
}

/// Decide the reconciliation step for one path.
///
/// With `propagate_deletes` false, absence never deletes the other side.
/// With `propagate_deletes` true, removing a file removes an unchanged
/// copy on the other side, while removing a file edited on the other side
/// is a conflict.
pub fn decide(left: State, right: State, equal: bool, propagate_deletes: bool) -> Action {
    if equal {
        return Action::Keep;
    }
    match (left, right) {
        (State::Absent | State::Deleted, State::Absent | State::Deleted) => Action::Keep,
        (State::Absent, State::Original | State::Changed) | (State::Original, State::Changed) => {
            Action::ToLeft
        }
        (State::Original | State::Changed, State::Absent) | (State::Changed, State::Original) => {
            Action::ToRight
        }
        (State::Deleted, State::Original) => {
            if propagate_deletes {
                Action::DeleteRight
            } else {
                Action::ToLeft
            }
        }
        (State::Original, State::Deleted) => {
            if propagate_deletes {
                Action::DeleteLeft
            } else {
                Action::ToRight
            }
        }
        (State::Deleted, State::Changed) => {
            if propagate_deletes {
                Action::Conflict
            } else {
                Action::ToLeft
            }
        }
        (State::Changed, State::Deleted) => {
            if propagate_deletes {
                Action::Conflict
            } else {
                Action::ToRight
            }
        }
        (State::Changed, State::Changed) | (State::Original, State::Original) => Action::Conflict,
    }
}

/// Resolve a conflict for one path under `policy`.
///
/// Attribute policies (`Newer`, `Older`, `Larger`, `Smaller`) and `KeepBoth`
/// never discard an edited file against a deletion, and stop rather than
/// guess when both files exist with equal or missing attributes.
pub fn resolve(
    policy: Conflict,
    left_present: bool,
    right_present: bool,
    order: Order,
) -> Resolution {
    if !left_present && !right_present {
        return Resolution::Stop;
    }
    match policy {
        Conflict::Stop => Resolution::Stop,
        Conflict::Left => {
            if left_present {
                Resolution::KeepLeft
            } else {
                Resolution::DeleteRight
            }
        }
        Conflict::Right => {
            if right_present {
                Resolution::KeepRight
            } else {
                Resolution::DeleteLeft
            }
        }
        Conflict::Newer | Conflict::Larger => {
            if !right_present {
                Resolution::KeepLeft
            } else if !left_present {
                Resolution::KeepRight
            } else {
                match order {
                    Order::LeftGreater => Resolution::KeepLeft,
                    Order::RightGreater => Resolution::KeepRight,
                    Order::EqualOrUnknown => Resolution::Stop,
                }
            }
        }
        Conflict::Older | Conflict::Smaller => {
            if !right_present {
                Resolution::KeepLeft
            } else if !left_present {
                Resolution::KeepRight
            } else {
                match order {
                    Order::LeftGreater => Resolution::KeepRight,
                    Order::RightGreater => Resolution::KeepLeft,
                    Order::EqualOrUnknown => Resolution::Stop,
                }
            }
        }
        Conflict::KeepBoth => {
            if !right_present {
                Resolution::KeepLeft
            } else if !left_present {
                Resolution::KeepRight
            } else {
                Resolution::KeepBoth
            }
        }
    }
}
