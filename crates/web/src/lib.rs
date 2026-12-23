//! Web addresses, Hugging Face Hub snapshots and container registries as
//! places to read from, and web addresses as places a file is sent to.
//! [`serve`] is the other way round: it shows any place over the web.
//!
//! This crate knows how to ask a web server for a file. It does no
//! scheduling, retrying or checking of its own: [`Origin`], [`Snapshot`]
//! and [`Pulled`] implement [`model::place::Source`], and the engine does the rest.

// Every public item is documented.
#![warn(missing_docs)]
// A library must not panic on bad input. Tests may.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod follow;
pub mod headers;
mod hub;
mod oci;
mod origin;
mod sending;
pub mod serve;
mod upload;

pub use hub::Snapshot;
pub use oci::Pulled;
pub use origin::{Options, Origin, client, client_with_redirects};
pub use sending::{Sender, Unsent};
pub use upload::Upload;

use model::location::Protocol;

/// The kinds of place this crate provides.
pub const PROTOCOLS: [Protocol; 4] = [
    Protocol {
        scheme: "http",
        reads: true,
        writes: true,
        about: "a file at a web address, sent in the clear",
    },
    Protocol {
        scheme: "https",
        reads: true,
        writes: true,
        about: "a file at a web address",
    },
    Protocol {
        scheme: "hf",
        reads: true,
        writes: false,
        about: "a model, dataset or Space on the Hugging Face Hub",
    },
    Protocol {
        scheme: "oci",
        reads: true,
        writes: false,
        about: "an image or an artifact in a container registry",
    },
];
