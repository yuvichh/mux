//! Ownership metadata is indexed like entry metadata, with no owner for a
//! symbolic link. Names are optional because not every ID has a local name.
use super::{Entry, EntryKind, HardLink, account};
use crate::error::{Error, Result};
use alloc::{string::String, vec::Vec};
use serde::{Deserialize, Serialize};

/// A user or group as known to the sender.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// Numeric fallback when the name is absent or unknown.
    pub id: u32,
    /// Name in the sender's account database, when available.
    pub name: Option<String>,
}

impl Account {
    fn valid(&self) -> bool {
        let clean = self
            .name
            .as_ref()
            .is_none_or(|s| !s.is_empty() && !s.contains(['\0', ':', '/', '\n', '\r']));
        account::valid(self.id, self.name.as_ref().map_or(0, String::len), clean)
    }

    /// Pick the ID to use given the result of looking up this name locally.
    pub fn resolve(&self, local: Option<u32>) -> u32 {
        account::resolve(self.id, local)
    }
}

/// The user and group that own a regular file or directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    /// File owner.
    pub user: Account,
    /// Owning group.
    pub group: Account,
}

/// One ownership record per entry, except for symlinks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Owners(pub Vec<Option<Owner>>);

impl Owners {
    /// Number of entries for which an owner was recorded.
    pub fn count(&self) -> usize {
        self.0.iter().flatten().count()
    }

    /// Ownership of the given entry.
    pub fn at(&self, entry: usize) -> Option<&Owner> {
        self.0.get(entry)?.as_ref()
    }

    /// Keep just the selected entries, in the new tree's order.
    #[must_use]
    pub fn selected(&self, entries: &[usize]) -> Self {
        Self(entries.iter().map(|&i| self.at(i).cloned()).collect())
    }

    pub(super) fn check(&self, entries: &[Entry], links: &[HardLink]) -> Result<()> {
        if self.0.len() != entries.len()
            || self
                .0
                .iter()
                .zip(entries)
                .any(|(row, entry)| match (&entry.kind, row) {
                    (EntryKind::Symlink { .. }, None) => false,
                    (EntryKind::Symlink { .. }, Some(_)) | (_, None) => true,
                    (_, Some(owner)) => !owner.user.valid() || !owner.group.valid(),
                })
            || links
                .iter()
                .any(|link| self.at(link.alias as usize) != self.at(link.target as usize))
        {
            return Err(Error::InvalidManifest(
                "invalid or inconsistent ownership records".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn decode(bytes: &[u8], entries: usize) -> Result<(Self, &[u8])> {
        let bad = |_| Error::InvalidManifest("invalid ownership table".into());
        let (count, mut tail) = postcard::take_from_bytes::<usize>(bytes).map_err(bad)?;
        if count != entries || count > tail.len() {
            return Err(Error::InvalidManifest("wrong ownership count".into()));
        }
        let mut rows = Vec::new();
        for _ in 0..count {
            let (row, rest) = postcard::take_from_bytes::<Option<Owner>>(tail).map_err(bad)?;
            rows.push(row);
            tail = rest;
        }
        Ok((Self(rows), tail))
    }
}
