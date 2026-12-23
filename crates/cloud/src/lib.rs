//! Object stores and cloud drives as places to read from and to write to.
//!
//! This crate knows how to reach a store, ask it what it holds, and send
//! it a file. Apache `OpenDAL` speaks to the buckets. The drives are spoken
//! to here, by one interface: their uploads carry on where they were cut
//! off, and are held against the digest the drive gives. [`Objects`] is a
//! [`model::place::Source`], [`Stored`] a [`model::place::Sink`], and the
//! engine does the rest. How a flat list of objects becomes a tree is
//! decided in [`model::listing`].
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

mod drive;
mod dropbox;
mod inventory;
mod login;
mod multipart;
mod native;
mod oauth;
mod objects;
mod onedrive;
mod patient;
mod reach;
mod sent;
mod share;
mod stored;
#[cfg(test)]
mod tests;
mod upload;
mod walk;
mod webdav;

pub use inventory::Inventory;
pub use login::{DRIVES, SignIn, SignedOut, logout};
pub use objects::{Asked, Objects};
pub use opendal::Operator;
pub use reach::Store;
pub use share::Shared;
pub use stored::Stored;

use model::artifact::FileDigest;
use model::filter::Selection;
use model::location::{Cloud, Protocol};
use model::place::Failure;
use reach::Signing;

/// The kinds of place this crate provides.
pub const PROTOCOLS: [Protocol; 7] = [
    Protocol {
        scheme: "s3",
        reads: true,
        writes: true,
        about: "an object or a folder in Amazon S3, or in a store that speaks as it does",
    },
    Protocol {
        scheme: "gs",
        reads: true,
        writes: true,
        about: "an object or a folder in Google Cloud Storage",
    },
    Protocol {
        scheme: "az",
        reads: true,
        writes: true,
        about: "a blob or a folder in Azure Blob Storage",
    },
    Protocol {
        scheme: "gdrive",
        reads: true,
        writes: true,
        about: "a file or a folder in Google Drive",
    },
    Protocol {
        scheme: "dropbox",
        reads: true,
        writes: true,
        about: "a file or a folder in Dropbox",
    },
    Protocol {
        scheme: "onedrive",
        reads: true,
        writes: true,
        about: "a file or a folder in OneDrive",
    },
    Protocol {
        scheme: "webdav",
        reads: true,
        writes: true,
        about: "a file or a collection on a WebDAV server",
    },
];

/// A store that is kept in the memory of this process and is gone with it:
/// for trying things out, and for measuring what a copy to a store costs
/// apart from the network. It is made into a store with [`Operator::new`].
pub fn memory() -> opendal::services::Memory {
    opendal::services::Memory::default()
}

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
        Self::find_filtered(place, digest, &mut Selection::default()).await
    }

    /// Read the selected entries of a cloud folder.
    ///
    /// # Errors
    ///
    /// As for [`Self::find`] on the selected paths.
    pub async fn find_filtered(
        place: &Cloud,
        digest: Option<FileDigest>,
        selection: &mut Selection,
    ) -> Result<Self, Failure> {
        let said = reach::from_the_environment;
        let reached = reach::store(place, &said, Signing::IfAKeyIsSeen).await?;
        let asked = Asked {
            digest,
            refused: reached.refused,
        };
        if let Some(native) = reached.native {
            return Self::from_drive(reached.operator, native, place, asked, selection).await;
        }
        let first = match Self::look_filtered(reached.operator, place, asked, selection).await {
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
        let again = Self::look_filtered(signed.operator, place, asked, selection).await;
        // If that finds no key either, the first refusal is what says
        // what to do.
        again.map_err(|_| first)
    }
}

impl Store {
    /// Looks at what is at `place`, which is in this store, to read it as
    /// [`Objects::find_filtered`] does. The store is not reached again.
    ///
    /// # Errors
    ///
    /// As for that.
    pub async fn find(&self, place: &Cloud, selection: &mut Selection) -> Result<Objects, Failure> {
        let asked = Asked {
            digest: None,
            refused: self.refused,
        };
        let operator = self.operator.clone();
        if let Some(native) = &self.native {
            return Objects::from_drive(operator, native.clone(), place, asked, selection).await;
        }
        let found = Objects::look_filtered(operator, place, asked, selection).await;
        found.map_err(|stopped| stopped.why)
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else if name.is_empty() {
        dir.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

fn prefix(path: &str) -> String {
    if path.is_empty() {
        String::new()
    } else {
        format!("{path}/")
    }
}
