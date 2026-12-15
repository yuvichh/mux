//! A destination listing with the identities needed to keep an old file
//! or remove an extra one. Never delete recursively by prefix.

use crate::objects::failure;
use crate::{Store, join, prefix};
use model::artifact::{
    DEFAULT_CHUNK_SIZE, Entry, EntryKind, EntryMetadata, FileDigest, Timestamp, Tree,
    is_safe_component,
};
use model::filter::Selection;
use model::listing::{self, Listed};
use model::mirror;
use model::place::Failure;
use opendal::{ErrorKind, Metadata};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Version {
    Bucket {
        tag: Option<String>,
        size: u64,
        time: Option<Timestamp>,
    },
    Drive {
        id: String,
        version: Option<String>,
        sha256: Option<FileDigest>,
    },
}

impl Version {
    fn bucket(meta: &Metadata) -> Self {
        Self::Bucket {
            tag: meta.etag().map(str::to_owned),
            size: meta.content_length(),
            time: meta.last_modified().map(crate::objects::time),
        }
    }
    fn drive(item: &crate::drive::Item) -> Self {
        Self::Drive {
            id: item.id.clone(),
            version: item.version.clone(),
            sha256: item.sha256(),
        }
    }
}

/// What a store held at the start of a sync. Paths are relative to the
/// requested destination, except when used in a request to the provider.
#[derive(Debug)]
pub struct Inventory {
    store: Store,
    root: String,
    versions: HashMap<String, Version>,
    tree: Option<Tree>,
}

fn unsafe_listing() -> Failure {
    Failure::Fatal("The destination has ambiguous or unsupported names. Rename the conflicting items before syncing.".into())
}

fn mtime(meta: &Metadata) -> Option<Timestamp> {
    let kept = meta.user_metadata()?;
    let (s, ns) = kept.get(crate::stored::TIME)?.split_once('.')?;
    if ns.len() != 9 {
        return None;
    }
    Some(Timestamp {
        seconds: s.parse().ok()?,
        nanos: ns.parse().ok()?,
    })
}

impl Store {
    async fn stat(&self, key: &str) -> Result<Option<Metadata>, Failure> {
        match self.operator.stat(key).await {
            Ok(meta) if meta.is_file() => Ok(Some(meta)),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(failure(&e, &self.named(key), "read", self.refused)),
        }
    }

    /// Looks up an exact destination, without creating it. A missing
    /// destination is distinct from an unreadable one.
    ///
    /// # Errors
    ///
    /// Refuses incomplete or ambiguous listings.
    pub async fn inventory(&self, root: &str, name: &str) -> Result<Inventory, Failure> {
        self.inventory_filtered(root, name, &mut Selection::default())
            .await
    }

    /// Inspect selected paths, without looking up excluded objects.
    ///
    /// # Errors
    ///
    /// As for [`Self::inventory`] on the selected paths.
    pub async fn inventory_filtered(
        &self,
        root: &str,
        name: &str,
        selection: &mut Selection,
    ) -> Result<Inventory, Failure> {
        let mut inventory = Inventory {
            store: self.clone(),
            root: root.to_owned(),
            versions: HashMap::new(),
            tree: None,
        };
        if self.dav.is_some() {
            inventory.list_dav(name, selection).await?;
            return Ok(inventory);
        }
        let mut listed = Vec::new();
        let mut exists = root.is_empty();
        if let Some(drive) = &self.drive {
            let id = if root.is_empty() {
                drive
                    .directory("", false)
                    .await?
                    .ok_or_else(unsafe_listing)?
            } else {
                let Some(item) = drive.find(root).await? else {
                    return Ok(inventory);
                };
                if !item.folder() {
                    inventory.single(name, item.size()?, item.modified(), Version::drive(&item))?;
                    return Ok(inventory);
                }
                item.id
            };
            exists = true;
            inventory
                .list_drive(drive, id, &mut listed, selection)
                .await?;
        } else {
            let one = if root.is_empty() {
                None
            } else {
                self.stat(root).await?
            };
            let below = prefix(root);
            let children = self
                .operator
                .list_with(&below)
                .recursive(true)
                .await
                .map_err(|e| failure(&e, &self.named(root), "listed", self.refused))?;
            if let Some(file) = one {
                if !children.is_empty() {
                    return Err(unsafe_listing());
                }
                inventory.single(
                    name,
                    file.content_length(),
                    mtime(&file),
                    Version::bucket(&file),
                )?;
                return Ok(inventory);
            }
            for entry in children {
                let path = entry
                    .path()
                    .strip_prefix(&below)
                    .ok_or_else(unsafe_listing)?;
                if path.is_empty() || mirror::in_trash(path) {
                    continue;
                }
                if selection.skip_key(path.trim_end_matches('/'), entry.metadata().is_dir()) {
                    exists = true;
                    continue;
                }
                if !entry.metadata().is_file() {
                    if entry.metadata().is_dir() {
                        continue;
                    }
                    return Err(unsafe_listing());
                }
                let meta = self.stat(entry.path()).await?.ok_or_else(unsafe_listing)?;
                let modified = mtime(&meta);
                let age_time = modified.or_else(|| meta.last_modified().map(crate::objects::time));
                if selection.skip_file(path, meta.content_length(), age_time) {
                    exists = true;
                    continue;
                }
                inventory
                    .versions
                    .insert(path.to_owned(), Version::bucket(&meta));
                listed.push(Listed {
                    path: path.to_owned(),
                    size: meta.content_length(),
                    modified,
                });
            }
        }
        if exists || !listed.is_empty() {
            inventory.folder(name, &listed)?;
        }
        Ok(inventory)
    }
}

impl Inventory {
    fn folder(&mut self, name: &str, listed: &[Listed]) -> Result<(), Failure> {
        let made = listing::folder(listed);
        if made.left_out > 0 {
            return Err(unsafe_listing());
        }
        self.tree =
            Some(Tree::new(name, DEFAULT_CHUNK_SIZE, made.entries).map_err(|_| unsafe_listing())?);
        Ok(())
    }

    async fn list_dav(&mut self, name: &str, selection: &mut Selection) -> Result<(), Failure> {
        let Some(meta) = crate::webdav::stat(&self.store.operator, &self.root).await? else {
            return Ok(());
        };
        if meta.is_file() {
            return self.single(
                name,
                meta.content_length(),
                meta.last_modified().map(crate::objects::time),
                Version::bucket(&meta),
            );
        }
        let below = prefix(&self.root);
        let children =
            crate::webdav::walk(&self.store.operator, &self.root, selection, true).await?;
        let mut listed = Vec::with_capacity(children.len());
        for child in children {
            let path = child
                .path()
                .strip_prefix(&below)
                .ok_or_else(unsafe_listing)?;
            let meta = child.metadata();
            let modified = meta.last_modified().map(crate::objects::time);
            let size = meta.content_length();
            if meta.is_file() && selection.skip_file(path, size, modified) {
                continue;
            }
            self.versions
                .insert(path.trim_end_matches('/').to_owned(), Version::bucket(meta));
            listed.push(Listed {
                path: path.to_owned(),
                size,
                modified,
            });
        }
        self.folder(name, &listed)
    }

    fn tag(&self, path: &str) -> Option<&str> {
        match self.versions.get(path)? {
            Version::Bucket { tag, .. } => tag.as_deref(),
            Version::Drive { .. } => None,
        }
    }

    async fn list_drive(
        &mut self,
        drive: &crate::drive::Drive,
        id: String,
        listed: &mut Vec<Listed>,
        selection: &mut Selection,
    ) -> Result<(), Failure> {
        let mut todo = vec![(String::new(), id)];
        let mut visited = HashSet::new();
        while let Some((dir, id)) = todo.pop() {
            if !visited.insert(id.clone()) {
                return Err(unsafe_listing());
            }
            for item in drive.children(&id, None).await? {
                if !is_safe_component(&item.name) {
                    return Err(unsafe_listing());
                }
                let path = join(&dir, &item.name);
                if path.eq_ignore_ascii_case(mirror::TRASH) {
                    if path == mirror::TRASH && item.folder() {
                        continue;
                    }
                    return Err(unsafe_listing());
                }
                if selection.skip(&path, item.folder()) {
                    continue;
                }
                if item.folder() {
                    if self
                        .versions
                        .insert(path.clone(), Version::drive(&item))
                        .is_some()
                    {
                        return Err(unsafe_listing());
                    }
                    listed.push(Listed {
                        path: prefix(&path),
                        size: 0,
                        modified: None,
                    });
                    todo.push((path, item.id));
                } else {
                    let size = item.size()?;
                    let modified = item.modified();
                    if selection.skip_file(&path, size, modified) {
                        continue;
                    }
                    if self
                        .versions
                        .insert(path.clone(), Version::drive(&item))
                        .is_some()
                    {
                        return Err(unsafe_listing());
                    }
                    listed.push(Listed {
                        path,
                        size,
                        modified,
                    });
                }
            }
        }
        Ok(())
    }

    fn single(
        &mut self,
        name: &str,
        size: u64,
        modified: Option<Timestamp>,
        version: Version,
    ) -> Result<(), Failure> {
        let file = Entry {
            path: String::new(),
            kind: EntryKind::File { size },
        };
        let recorded = EntryMetadata {
            mode: listing::FILE_MODE,
            modified,
        };
        self.versions.insert(String::new(), version);
        self.tree = Some(
            Tree::new(name, DEFAULT_CHUNK_SIZE, vec![(file, recorded)])
                .map_err(|_| unsafe_listing())?,
        );
        Ok(())
    }

    /// A tree for the sync planner. Folders implied by object names are
    /// included. An absent path has no tree.
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    /// Whether the store has real directories.
    pub fn directories(&self) -> bool {
        self.store.drive.is_some() || self.store.dav.is_some()
    }

    /// Provider-supplied digest for `path`, if known without downloading bytes
    /// (for example Google Drive's `sha256Checksum`).
    pub fn digest(&self, path: &str) -> Option<FileDigest> {
        match self.versions.get(path)? {
            Version::Drive { sha256, .. } => *sha256,
            Version::Bucket { .. } => None,
        }
    }

    /// Read a byte range from a listed object for checksum verification.
    ///
    /// # Errors
    ///
    /// Returns a failure if the object cannot be read or changed since listing.
    pub async fn read(&self, path: &str, offset: u64, len: u32) -> Result<Vec<u8>, Failure> {
        let key = join(&self.root, path);
        let end = offset
            .checked_add(u64::from(len))
            .ok_or_else(|| Failure::Fatal("Byte range overflow while reading object.".into()))?;
        if let Some(drive) = &self.store.drive {
            let Some(Version::Drive { id, .. }) = self.versions.get(path) else {
                return Err(unsafe_listing());
            };
            return drive.read_range(id, offset, len).await;
        }
        let mut read = self.store.operator.read_with(&key).range(offset..end);
        if self.store.dav.is_some()
            && let Some(tag) = self.tag(path).filter(|tag| !tag.starts_with("W/"))
        {
            read = read.if_match(tag);
        }
        let data = read
            .await
            .map_err(|e| failure(&e, &self.store.named(&key), "read", self.store.refused))?;
        Ok(data.to_vec())
    }

    /// Checks the item against the listing before a destructive operation.
    async fn unchanged(&self, path: &str) -> Result<String, Failure> {
        let key = join(&self.root, path);
        let current = if let Some(drive) = &self.store.drive {
            drive.find(&key).await?.as_ref().map(Version::drive)
        } else {
            self.store.stat(&key).await?.as_ref().map(Version::bucket)
        };
        if current.is_none() || current.as_ref() != self.versions.get(path) {
            return Err(Failure::Changed(format!(
                "{} changed during sync. Inspect it and run again.",
                self.store.named(&key)
            )));
        }
        Ok(key)
    }

    /// Keeps an old file under a different key, in the same store.
    ///
    /// # Errors
    ///
    /// Stops on a changed file or a failed server-side copy.
    pub async fn backup(&self, path: &str, to: &str) -> Result<(), Failure> {
        let key = self.unchanged(path).await?;
        if let Some(dav) = &self.store.dav {
            return dav
                .transfer(&self.store, "COPY", &key, to, self.tag(path))
                .await;
        }
        if let Some(drive) = &self.store.drive {
            let Some(Version::Drive { id, .. }) = self.versions.get(path) else {
                return Err(unsafe_listing());
            };
            return drive.backup(id, to).await;
        }
        self.store.operator.copy(&key, to).await.map_err(|e| {
            failure(
                &e,
                &self.store.named(&key),
                "saved in trash",
                self.store.refused,
            )
        })?;
        Ok(())
    }

    /// Removes just the listed object, or an empty Drive directory.
    ///
    /// # Errors
    ///
    /// Fails if the file changed or a directory has acquired a child.
    pub async fn remove(&self, path: &str, directory: bool, trash: bool) -> Result<(), Failure> {
        if let Some(dav) = &self.store.dav {
            if directory {
                if !self.versions.contains_key(path) {
                    return Err(unsafe_listing());
                }
                return self.store.rmdir(&join(&self.root, path)).await;
            }
            return dav
                .delete(&self.unchanged(path).await?, self.tag(path))
                .await;
        }
        if directory && self.store.drive.is_none() {
            return Ok(());
        }
        if let Some(drive) = &self.store.drive {
            let Some(Version::Drive { id, .. }) = self.versions.get(path) else {
                return Err(unsafe_listing());
            };
            if directory {
                let item = drive
                    .find(&join(&self.root, path))
                    .await?
                    .ok_or_else(unsafe_listing)?;
                if item.id != *id || !item.folder() || !drive.children(id, None).await?.is_empty() {
                    return Err(unsafe_listing());
                }
            } else {
                self.unchanged(path).await?;
            }
            return drive.remove(id, trash).await;
        }
        let key = self.unchanged(path).await?;
        self.store
            .operator
            .delete(&key)
            .await
            .map_err(|e| failure(&e, &self.store.named(&key), "removed", self.store.refused))
    }

    /// Remove the listed root itself (a single object or a now-empty root folder).
    ///
    /// # Errors
    ///
    /// Fails if the root file changed or the folder still contains entries.
    pub async fn remove_root(&self, trash: bool) -> Result<(), Failure> {
        let Some(tree) = self.tree.as_ref() else {
            return Ok(());
        };
        if tree.is_file() {
            return self.remove("", false, trash).await;
        }
        if self.root.is_empty() {
            return Ok(());
        }
        if self.directories() {
            return self.store.rmdir(&self.root).await;
        }
        let marker = prefix(&self.root);
        let _ = self.store.operator.delete(&marker).await;
        Ok(())
    }
}
