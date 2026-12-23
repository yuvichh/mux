//! The mux data model: content hashes, manifests and chunk layout.
//!
//! Nothing in this crate touches a disk, a network or a clock, and it does
//! not use `std`. That keeps its logic small enough to prove and lets it run
//! anywhere.

#![cfg_attr(not(test), no_std)]
// Every public item is documented.
#![warn(missing_docs)]
// A library must not panic on bad input. Tests may.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

extern crate alloc;

pub mod access;
pub mod ahead;
pub mod alike;
pub mod answer;
pub mod artifact;
pub mod assembly;
pub mod change;
pub mod code;
pub mod draft;
mod error;
pub mod filter;
pub mod fresh;
pub mod hex;
pub mod keeper;
pub mod listing;
pub mod location;
pub mod mirror;
pub mod notes;
pub mod object;
pub mod pace;
pub mod parts;
pub mod place;
pub mod retry;
pub mod rolling;
pub mod room;
pub mod run;
pub mod schedule;
pub mod sealed;
pub mod search;
pub mod ticket;

pub use error::{Error, Result};
