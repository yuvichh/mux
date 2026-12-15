//! Sparse access control lists. The absence of a row in a present table
//! means the entry has no extended ACL, unlike an unrequested table.
use super::{Entry, EntryKind, HardLink, acl_limit};
use crate::error::{Error, Result};
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// ACL dialect used by the sending filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AclKind {
    /// Linux POSIX access and default attributes.
    Posix,
    /// macOS ordered extended ACL entries.
    Darwin,
}

/// Access and default ACLs for one path. Empty bytes mean no ACL.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Acl {
    /// Access ACL in the table's native representation.
    pub access: Vec<u8>,
    /// Inheritance rules on a POSIX directory.
    pub defaults: Vec<u8>,
}

/// ACLs in tree order. Empty lists are represented by omitted rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Acls {
    kind: AclKind,
    rows: Vec<(u32, Acl)>,
    #[serde(skip)]
    bytes: usize,
}

fn invalid() -> Error {
    Error::InvalidManifest("invalid access control list table".into())
}

impl Acls {
    /// Begin a recorded, initially empty ACL table.
    pub fn new(kind: AclKind) -> Self {
        Self {
            kind,
            rows: Vec::new(),
            bytes: 0,
        }
    }

    /// Whether this receiver should restore these lists.
    pub fn applies(&self, requested: bool, local: Option<AclKind>) -> bool {
        acl_limit::apply(requested, Some(self.kind) == local)
    }

    /// Number of paths with explicit access or inheritance rules.
    pub fn count(&self) -> usize {
        self.rows.len()
    }

    /// ACL for one path, if it has one.
    pub fn at(&self, file: usize) -> Option<&Acl> {
        let i = self
            .rows
            .binary_search_by_key(&file, |r| r.0 as usize)
            .ok()?;
        Some(&self.rows[i].1)
    }

    /// Append a nonempty row in entry order.
    ///
    /// # Errors
    ///
    /// Refuses duplicate indices and oversized or malformed lists.
    pub fn push(&mut self, file: u32, acl: Acl) -> Result<()> {
        let n = acl.access.len();
        let d = acl.defaults.len();
        if !acl_limit::accepts(
            self.count(),
            131_072,
            true,
            self.kind == AclKind::Posix,
            n,
            d,
        ) || self.bytes + n + d > super::MAX_MANIFEST_BYTES
            || self.rows.last().is_some_and(|r| r.0 >= file)
        {
            return Err(invalid());
        }
        match self.kind {
            AclKind::Posix => {
                for bytes in [&acl.access, &acl.defaults] {
                    if !bytes.is_empty() && !valid_posix(bytes) {
                        return Err(invalid());
                    }
                }
            }
            AclKind::Darwin => {
                let text = core::str::from_utf8(&acl.access).map_err(|_| invalid())?;
                if !text.ends_with('\n')
                    || text.contains(['\0', '\r', '#'])
                    || text.lines().count() > 128
                    || text.lines().any(|line| !valid_mac_entry(line))
                {
                    return Err(invalid());
                }
            }
        }
        self.bytes += n + d;
        self.rows.push((file, acl));
        Ok(())
    }

    /// Keep the ACLs in a sorted subset of tree entries.
    #[must_use]
    pub fn selected(&self, entries: &[usize]) -> Self {
        let mut result = Self::new(self.kind);
        for (file, acl) in &self.rows {
            if let Ok(index) = entries.binary_search(&(*file as usize)) {
                result
                    .rows
                    .push((u32::try_from(index).unwrap_or(*file), acl.clone()));
                result.bytes += acl.access.len() + acl.defaults.len();
            }
        }
        result
    }

    pub(super) fn check(&self, entries: &[Entry], links: &[HardLink]) -> Result<()> {
        for (file, acl) in &self.rows {
            let i = *file as usize;
            let entry = entries.get(i).ok_or_else(invalid)?;
            if !acl_limit::accepts(
                i,
                entries.len(),
                !matches!(entry.kind, EntryKind::Symlink { .. }),
                self.kind == AclKind::Posix && entry.kind == EntryKind::Directory,
                acl.access.len(),
                acl.defaults.len(),
            ) {
                return Err(invalid());
            }
        }
        if links
            .iter()
            .any(|l| self.at(l.alias as usize) != self.at(l.target as usize))
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn decode(bytes: &[u8], entries: usize) -> Result<(Self, &[u8])> {
        let ((kind, count), mut rest) =
            postcard::take_from_bytes::<(AclKind, usize)>(bytes).map_err(|_| invalid())?;
        if count > entries || count > 131_072 {
            return Err(invalid());
        }
        let mut table = Self::new(kind);
        for _ in 0..count {
            let ((file, a, d), tail) =
                postcard::take_from_bytes::<(u32, &[u8], &[u8])>(rest).map_err(|_| invalid())?;
            if a.len() > 65536 || d.len() > 65536 {
                return Err(invalid());
            }
            table.push(
                file,
                Acl {
                    access: a.to_vec(),
                    defaults: d.to_vec(),
                },
            )?;
            rest = tail;
        }
        Ok((table, rest))
    }
}

fn valid_mac_entry(line: &str) -> bool {
    let mut fields = line.split(':');
    matches!(fields.next(), Some("allow" | "deny"))
        && fields.next().is_some()
        && matches!(fields.next(), Some("user" | "group"))
        && fields
            .next()
            .is_some_and(|s| !s.is_empty() && s.len() <= 255)
        && fields.next().is_some()
        && fields.next().is_none()
}

// Linux xattr v2: owner, named users, owning group, named groups, optional
// mask (required for named entries), other. IDs within a class increase.
fn valid_posix(bytes: &[u8]) -> bool {
    let Some(rest) = bytes.strip_prefix(&2u32.to_le_bytes()) else {
        return false;
    };
    let (rows, remaining) = rest.as_chunks::<8>();
    if !remaining.is_empty() {
        return false;
    }
    let mut prev = (0, 0);
    let mut tags = 0;
    for row in rows {
        let tag = u16::from_le_bytes([row[0], row[1]]);
        let id = u32::from_le_bytes([row[4], row[5], row[6], row[7]]);
        if !matches!(tag, 1 | 2 | 4 | 8 | 16 | 32)
            || row[2] > 7
            || row[3] != 0
            || matches!(tag, 2 | 8) == (id == u32::MAX)
            || (tag, id) <= prev
        {
            return false;
        }
        prev = (tag, id);
        tags |= tag;
    }
    tags & 0x25 == 0x25 && (tags & 0x0a == 0 || tags & 0x10 != 0)
}
