//! Web addresses and Hugging Face Hub snapshots as places to read from.
//!
//! This crate knows how to ask a web server for a file. It does no
//! scheduling, retrying or checking of its own: [`Origin`] and [`Snapshot`]
//! implement [`model::place::Source`], and the engine does the rest.

// Every public item is documented.
#![warn(missing_docs)]
// A library must not panic on bad input. Tests may.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod headers;
mod hub;
mod origin;

pub use hub::Snapshot;
pub use origin::{Options, Origin, client, client_with_redirects};

use model::location::Protocol;

/// The kinds of place this crate provides.
pub const PROTOCOLS: [Protocol; 3] = [
    Protocol {
        scheme: "http",
        reads: true,
        writes: false,
        about: "a file at a web address, sent in the clear",
    },
    Protocol {
        scheme: "https",
        reads: true,
        writes: false,
        about: "a file at a web address",
    },
    Protocol {
        scheme: "hf",
        reads: true,
        writes: false,
        about: "a model, dataset or Space on the Hugging Face Hub",
    },
];
