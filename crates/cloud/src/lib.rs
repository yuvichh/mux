//! Object stores and cloud drives as places to read from.
//!
//! This crate knows how to reach a store and ask it what it holds. The
//! speaking to each store is Apache `OpenDAL`'s. It does no scheduling,
//! retrying or checking of its own: [`Objects`] is a
//! [`model::place::Source`], and the engine does the rest. How a flat list
//! of objects becomes a tree is decided in [`model::listing`].
//!
//! There is nothing to configure in a file. What a store needs to be told,
//! a key or a region, is read from the environment under the names the
//! store's own tools use, and [`Objects::find`] says which when one is
//! missing.

// Every public item is documented.
#![warn(missing_docs)]
// A library must not panic on bad input. Tests may.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod objects;
mod reach;
#[cfg(test)]
mod tests;

pub use objects::{Asked, Objects};
pub use opendal::Operator;

use model::artifact::FileDigest;
use model::location::{Cloud, Protocol};
use model::place::Failure;
use reach::Signing;

/// The kinds of place this crate provides.
pub const PROTOCOLS: [Protocol; 4] = [
    Protocol {
        scheme: "s3",
        reads: true,
        writes: false,
        about: "an object or a folder in Amazon S3, or in a store that speaks as it does",
    },
    Protocol {
        scheme: "gs",
        reads: true,
        writes: false,
        about: "an object or a folder in Google Cloud Storage",
    },
    Protocol {
        scheme: "az",
        reads: true,
        writes: false,
        about: "a blob or a folder in Azure Blob Storage",
    },
    Protocol {
        scheme: "gdrive",
        reads: true,
        writes: false,
        about: "a file or a folder in Google Drive",
    },
];

impl Objects {
    /// Reaches the store `place` is in, with what the environment says of
    /// it, and looks at what is at the path there. `digest` is the digest
    /// the object must have, if the user gave one.
    ///
    /// # Errors
    ///
    /// Returns a failure if the environment does not say what the store
    /// needs to be told, if the store cannot be reached or refuses, or if
    /// nothing is at the path.
    pub async fn find(place: &Cloud, digest: Option<FileDigest>) -> Result<Self, Failure> {
        let said = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let reached = reach::store(place, &said, Signing::IfAKeyIsSeen).await?;
        let asked = Asked {
            digest,
            refused: reached.refused,
        };
        let first = match Self::look(reached.store, place, asked).await {
            Ok(found) => return Ok(found),
            Err(stopped) if stopped.refused && reached.unsigned => stopped.why,
            Err(stopped) => return Err(stopped.why),
        };
        // No key was in sight and the store is not open to everyone. A
        // machine in the store's own cloud is given a key by that cloud,
        // which is found only by asking for one. Any other machine would
        // wait a long time for no answer, and is told at once.
        if !reach::is_in_a_cloud().await {
            return Err(first);
        }
        let signed = reach::store(place, &said, Signing::Always).await?;
        let again = Self::look(signed.store, place, asked).await;
        // If that finds no key either, the first refusal is what says
        // what to do.
        again.map_err(|_| first)
    }
}
