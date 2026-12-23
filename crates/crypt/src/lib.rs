//! Encrypted places, in the format of `rclone crypt`.
//!
//! A folder that is not trusted with what is in it, wherever it is, holds
//! encrypted files under encrypted names. This crate knows the names and
//! the bytes, and nothing of where they are kept: [`Sealed`] is what any
//! other source holds, encrypted, and [`Opened`] is what an encrypted source
//! holds, decrypted. Both are a [`model::place::Source`], so copies from
//! them and to any place are the ones the engine makes anyway.
//!
//! What it does for whoever has the password: nobody without it can read
//! what the files hold or what they are called, or change a block of one
//! without its being noticed. What it does not hide is how many files there
//! are, how large each is, when it was changed, and how the folders lie in
//! one another.

// Every public item is documented.
#![warn(missing_docs)]
// A library must not panic on bad input. Tests may.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod blocks;
mod eme;
mod keys;
mod names;
mod reading;
mod source;
#[cfg(test)]
mod tests;

pub use keys::Keys;
pub use names::Kind;
pub use source::{LeftOut, Opened, Sealed};

use model::location::Protocol;

/// The places this crate gives a build: what is in an encrypted folder.
pub const PROTOCOLS: [Protocol; 1] = [Protocol {
    scheme: "crypt",
    reads: true,
    writes: true,
    about: "a folder that is encrypted, here, over SSH or in cloud storage",
}];
