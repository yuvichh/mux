//! Portable user attributes, sorted by entry and raw name. A missing table
//! leaves existing attributes alone; an empty table requests their removal.
use super::{Entry, EntryKind, HardLink, attr_limit};
use crate::error::{Error, Result};
use alloc::vec::Vec;
use serde::Serialize;

/// Maximum number of attributes in a single manifest.
pub const MAX_ATTRIBUTES: usize = 131_072;

/// An extended attribute belonging to one entry in a tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Attribute {
    /// Zero-based entry index.
    pub entry: u32,
    /// Raw name in the portable `user.` namespace.
    pub name: Vec<u8>,
    /// Opaque bytes, including zero bytes.
    pub value: Vec<u8>,
}

/// A sorted, sparse table of extended attributes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Attributes(Vec<Attribute>, #[serde(skip)] usize);

impl Attributes {
    /// Add one attribute in tree and then name order.
    ///
    /// # Errors
    ///
    /// Rejects invalid names, duplicates, oversized values or too many rows.
    pub fn push(&mut self, entry: u32, name: &[u8], value: &[u8]) -> Result<()> {
        let allowed = name.starts_with(b"user.") && !name.contains(&0);
        if !attr_limit::accepts(self.len(), MAX_ATTRIBUTES, allowed, name.len(), value.len())
            || self
                .1
                .saturating_add(name.len())
                .saturating_add(value.len())
                > super::MAX_MANIFEST_BYTES
            || self
                .0
                .last()
                .is_some_and(|prev| (prev.entry, prev.name.as_slice()) >= (entry, name))
        {
            return Err(Error::InvalidManifest(
                "invalid, unsorted or oversized user attribute".into(),
            ));
        }
        self.1 += name.len() + value.len();
        self.0.push(Attribute {
            entry,
            name: name.to_vec(),
            value: value.to_vec(),
        });
        Ok(())
    }

    /// Number of name/value pairs across the tree.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are no recorded attributes.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The attributes belonging to a single entry.
    pub fn at(&self, entry: usize) -> &[Attribute] {
        let start = self.0.partition_point(|a| (a.entry as usize) < entry);
        let end = self.0.partition_point(|a| a.entry as usize <= entry);
        &self.0[start..end]
    }

    /// Compare just the attribute names and values of two entries.
    pub fn matches(&self, file: usize, other: &Self, index: usize) -> bool {
        fn pairs(a: &Attribute) -> (&[u8], &[u8]) {
            (&a.name, &a.value)
        }
        self.at(file)
            .iter()
            .map(pairs)
            .eq(other.at(index).iter().map(pairs))
    }

    /// Renumber the attributes of a selected subset of entries in tree order.
    #[must_use]
    pub fn selected(&self, entries: &[usize]) -> Self {
        let rows: Vec<_> = self
            .0
            .iter()
            .filter_map(|attr| {
                let i = entries.binary_search(&(attr.entry as usize)).ok()?;
                Some(Attribute {
                    entry: u32::try_from(i).ok()?,
                    ..attr.clone()
                })
            })
            .collect();
        let bytes = rows.iter().map(|a| a.name.len() + a.value.len()).sum();
        Self(rows, bytes)
    }

    pub(super) fn check(&self, entries: &[Entry], links: &[HardLink]) -> Result<()> {
        for attr in &self.0 {
            let index = attr.entry as usize;
            let allowed = entries
                .get(index)
                .is_some_and(|e| !matches!(e.kind, EntryKind::Symlink { .. }));
            if !attr_limit::accepts(
                index,
                entries.len(),
                allowed,
                attr.name.len(),
                attr.value.len(),
            ) {
                return Err(Error::InvalidManifest(
                    "attribute must name a file or directory".into(),
                ));
            }
        }
        if links
            .iter()
            .any(|l| !self.matches(l.alias as usize, self, l.target as usize))
        {
            return Err(Error::InvalidManifest(
                "hard links have different attributes".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self> {
        let bad = |_| Error::InvalidManifest("invalid extended attribute table".into());
        let (count, mut rest) = postcard::take_from_bytes::<usize>(bytes).map_err(bad)?;
        if count > MAX_ATTRIBUTES {
            return Err(Error::InvalidManifest(
                "too many extended attributes".into(),
            ));
        }
        let mut table = Self::default();
        for _ in 0..count {
            // Borrow each name and value until their lengths are checked.
            let ((entry, name, value), tail) =
                postcard::take_from_bytes::<(u32, &[u8], &[u8])>(rest).map_err(bad)?;
            table.push(entry, name, value)?;
            rest = tail;
        }
        if !rest.is_empty() {
            return Err(Error::InvalidManifest(
                "bytes after extended attributes".into(),
            ));
        }
        Ok(table)
    }
}
