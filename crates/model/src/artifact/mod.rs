//! The data model: content hashes, manifests and chunk layout.
//!
//! Nothing in this module touches the disk or the network.

mod account;
mod acl_limit;
mod acls;
mod attr_limit;
mod attrs;
mod bitfield;
mod digest;
mod hard_link;
mod hash;
mod layout;
mod manifest;
mod owners;
pub mod path;
mod wire;

pub use acls::{Acl, AclKind, Acls};
pub use attrs::{Attribute, Attributes, MAX_ATTRIBUTES};
pub use bitfield::Bitfield;
pub use digest::{DigestKind, FileDigest};
pub use hash::{Hash, InvalidHash};
pub use layout::{ChunkLocation, Layout};
pub use manifest::{
    Artifact, Content, DEFAULT_CHUNK_SIZE, Entry, EntryKind, EntryMetadata, FORMAT_VERSION,
    HARD_LINK_VERSION, HardLink, MAX_CHUNK_SIZE, MAX_MANIFEST_BYTES, MAX_NAME_BYTES,
    MAX_TARGET_BYTES, MIN_CHUNK_SIZE, Manifest, Metadata, PART_SUFFIX, PERMISSION_BITS, Timestamp,
    Tree, is_part_name, is_safe_component,
};
pub use owners::{Account, Owner, Owners};

/// Converts a chunk index or count into an in-memory index.
///
/// A value too large for this platform is clamped rather than truncated, so
/// that using it fails as out of range instead of wrapping round to some
/// other, valid index.
pub fn to_usize(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}
