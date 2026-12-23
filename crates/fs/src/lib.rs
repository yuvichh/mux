//! Local storage: hashing files into artifacts, and reading and writing
//! their chunks on disk.

// Every public item is documented.
#![warn(missing_docs)]
// A library must not panic on bad input. Tests may.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod acl;
mod attrs;
mod disk;
mod error;
mod folder;
mod index;
mod io;
#[cfg(all(feature = "mount", any(target_os = "linux", target_os = "macos")))]
pub mod mount;
mod owner;
mod room;
mod trash;
#[cfg(feature = "watch")]
mod watch;
#[cfg(feature = "watch")]
pub use watch::watch;

pub use acl::native_acl;
pub use disk::{Disk, record};
pub use error::{Error, Result};
pub use folder::Folder;
pub use room::room;
/// Resolve a sender's account names to IDs on this machine for comparison.
///
/// # Errors
///
/// Fails if the account database cannot be queried or IDs are invalid.
pub fn local_owners(tree: model::artifact::Tree) -> Result<model::artifact::Tree> {
    let owners = tree.owners().cloned().map(owner::local).transpose()?;
    Ok(tree.with_owners(owners)?)
}
pub use index::{
    Indexed, Scanned, as_kept, as_kept_under, index, index_filtered, measure, measure_filtered,
    scan, scan_filtered,
};
pub use trash::{Trash, move_file, remove, touch};

use model::location::Protocol;
use std::path::{Path, PathBuf};

/// Resolve the existing part of a path before checking for overlapping trees.
///
/// # Errors
///
/// Returns an error if a parent cannot be inspected or a missing directory
/// would have to be traversed with `..`.
pub fn resolve_local(path: &Path) -> std::io::Result<PathBuf> {
    let abs = std::path::absolute(path)?;
    let mut ancestor = abs.clone();
    while !ancestor.try_exists()? && ancestor.pop() {}
    let tail = abs.strip_prefix(&ancestor).unwrap_or(Path::new(""));
    if tail
        .components()
        .any(|p| p == std::path::Component::ParentDir)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Give a path without '..' after a missing directory.",
        ));
    }
    Ok(ancestor.canonicalize()?.join(tail))
}

/// The kinds of place this crate provides.
pub const PROTOCOLS: [Protocol; 1] = [Protocol {
    scheme: "file",
    reads: true,
    writes: true,
    about: "a file or folder on this machine; a path with no scheme means the same",
}];
