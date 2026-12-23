//! A destination listing with the identities needed to keep an old file
//! or remove an extra one. Never delete recursively by prefix.

use crate::native::{Item, Native};
use crate::objects::failure;
use crate::reach;
use crate::walk::walk;
use crate::{Store, join, prefix};
use futures_util::StreamExt;
use model::artifact::{
    DEFAULT_CHUNK_SIZE, Entry, EntryKind, EntryMetadata, FileDigest, Timestamp, Tree,
    is_safe_component,
};
use model::filter::Selection;
use model::listing::{self, Listed};
use model::mirror;
use model::place::{Failure, Precision, Said};
use opendal::{ErrorKind, Metadata};
use std::collections::{HashMap, HashSet};
use std::pin::pin;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Version {
    Bucket {
        tag: Option<String>,
        size: u64,
        time: Option<Timestamp>,
        hint: Option<FileDigest>,
    },
    Drive(Item),
}

impl Version {
    fn bucket(meta: &Metadata, store: &Store) -> Self {
        Self::Bucket {
            tag: meta.etag().map(str::to_owned),
            size: meta.content_length(),
            time: meta.last_modified().map(crate::objects::time),
            hint: reach::hint(&store.before, meta),
        }
    }

    /// What the store says of the bytes.
    fn said(&self) -> Said {
        match self {
            Self::Bucket { hint, .. } => hint.map(Said::Hint).unwrap_or_default(),
            Self::Drive(item) => item.digest.map(Said::Digest).unwrap_or_default(),
        }
    }

    /// Whether this is what was seen before. A drive may work out the
    /// digest of a file only after it has listed it, and then the file has
    /// not changed.
    fn is_still(&self, before: &Self) -> bool {
        if let (Self::Drive(now), Self::Drive(before)) = (self, before) {
            let digests = now.digest.zip(before.digest);
            let same_digest = digests.is_none_or(|(now, before)| now == before);
            let now = Item {
                digest: before.digest,
                ..now.clone()
            };
            return now == *before && same_digest;
        }
        self == before
    }
}

/// What a store held at the start of a sync. Paths are relative to the
/// requested destination, except when used in a request to the provider.
#[derive(Debug)]
pub struct Inventory {
    store: Store,
    root: String,
    versions: HashMap<String, Version>,
    /// The folders of a bucket that were made there: each is an object of
    /// its own. The others are only part of the names of what is in them.
    made: HashSet<String>,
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
            made: HashSet::new(),
            tree: None,
        };
        if self.dav.is_some() {
            inventory.list_dav(name, selection).await?;
            return Ok(inventory);
        }
        let mut listed = Vec::new();
        let mut exists = root.is_empty();
        if let Some(native) = &self.native {
            let Some(top) = native.stat(root).await? else {
                return Ok(inventory);
            };
            if !top.folder {
                let size = top.size.ok_or_else(unsafe_listing)?;
                inventory.single(name, size, top.modified, Version::Drive(top))?;
                return Ok(inventory);
            }
            exists = true;
            inventory
                .list_drive(&**native, top, &mut listed, selection)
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
                    Version::bucket(&file, self),
                )?;
                return Ok(inventory);
            }
            exists |= inventory
                .list_bucket(children, &mut listed, selection)
                .await?;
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

    /// Lists what is in a folder of a bucket. Gives whether the folder is
    /// there even if nothing is `listed`.
    async fn list_bucket(
        &mut self,
        children: Vec<opendal::Entry>,
        listed: &mut Vec<Listed>,
        selection: &mut Selection,
    ) -> Result<bool, Failure> {
        let below = prefix(&self.root);
        let mut exists = false;
        let mut found = Vec::with_capacity(children.len());
        for entry in children {
            let path = entry
                .path()
                .strip_prefix(&below)
                .ok_or_else(unsafe_listing)?;
            if path.is_empty() {
                self.made.insert(String::new());
                exists = true;
                continue;
            }
            if mirror::in_trash(path) && selection.leftovers.is_none() {
                continue;
            }
            if selection.skip_key(path.trim_end_matches('/'), entry.metadata().is_dir()) {
                exists = true;
                continue;
            }
            if entry.metadata().is_dir() {
                self.made.insert(path.trim_end_matches('/').to_owned());
            } else if !entry.metadata().is_file() {
                return Err(unsafe_listing());
            }
            found.push(entry);
        }
        // A listing does not say what was sent with an object, so each is
        // asked for by itself, several at a time.
        let store = self.store.clone();
        let asked = found.into_iter().map(|entry| {
            let store = &store;
            async move {
                if entry.metadata().is_dir() {
                    return Ok((entry, None));
                }
                let meta = store.stat(entry.path()).await?;
                Ok::<_, Failure>((entry, Some(meta.ok_or_else(unsafe_listing)?)))
            }
        });
        let mut asked =
            pin!(futures_util::stream::iter(asked).buffered(crate::stored::ASKED_AT_ONCE));
        while let Some(said) = asked.next().await {
            let (entry, meta) = said?;
            let path = entry.path().strip_prefix(&below).unwrap_or_default();
            let Some(meta) = meta else {
                listed.push(Listed {
                    path: path.to_owned(),
                    size: 0,
                    modified: None,
                });
                continue;
            };
            let modified = mtime(&meta);
            let age_time = modified.or_else(|| meta.last_modified().map(crate::objects::time));
            if selection.skip_file(path, meta.content_length(), age_time) {
                exists = true;
                continue;
            }
            self.versions
                .insert(path.to_owned(), Version::bucket(&meta, &self.store));
            listed.push(Listed {
                path: path.to_owned(),
                size: meta.content_length(),
                modified,
            });
        }
        Ok(exists)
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
                Version::bucket(&meta, &self.store),
            );
        }
        let below = prefix(&self.root);
        let children =
            crate::webdav::below(&self.store.operator, &self.root, selection, true).await?;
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
            self.versions.insert(
                path.trim_end_matches('/').to_owned(),
                Version::bucket(meta, &self.store),
            );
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
            Version::Drive(_) => None,
        }
    }

    async fn list_drive(
        &mut self,
        native: &dyn Native,
        top: Item,
        listed: &mut Vec<Listed>,
        selection: &mut Selection,
    ) -> Result<(), Failure> {
        let mut visited = HashSet::from([top.id.clone()]);
        let (store, root, versions) = (&self.store, &self.root, &mut self.versions);
        let list = async |(dir, folder): (String, Item)| {
            let items = native.children(&folder, &join(root, &dir)).await?;
            Ok((dir, items))
        };
        let keep = |(dir, items): (String, Vec<Item>)| {
            let mut folders = Vec::new();
            for item in items {
                if !is_safe_component(&item.name) {
                    return Err(unsafe_listing());
                }
                let path = join(&dir, &item.name);
                if path.eq_ignore_ascii_case(mirror::TRASH) && selection.leftovers.is_none() {
                    if path == mirror::TRASH && item.folder {
                        continue;
                    }
                    return Err(unsafe_listing());
                }
                if selection.skip(&path, item.folder) {
                    continue;
                }
                if item.folder {
                    if !visited.insert(item.id.clone()) {
                        return Err(unsafe_listing());
                    }
                    listed.push(Listed {
                        path: prefix(&path),
                        size: 0,
                        modified: None,
                    });
                    folders.push((path.clone(), item.clone()));
                } else if item.size.is_none() && selection.leftovers.is_some() {
                    selection.leave_over(&path);
                } else {
                    let size = item.size.ok_or_else(|| {
                        Failure::Fatal(format!(
                            "{} is not a binary file. Choose a different name or move the item \
                             before syncing.",
                            store.named(&join(root, &path))
                        ))
                    })?;
                    if selection.skip_file(&path, size, item.modified) {
                        continue;
                    }
                    listed.push(Listed {
                        path: path.clone(),
                        size,
                        modified: item.modified,
                    });
                }
                if versions.insert(path, Version::Drive(item)).is_some() {
                    return Err(unsafe_listing());
                }
            }
            Ok(((), folders))
        };
        walk((String::new(), top), list, keep).await?;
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
        self.store.native.is_some() || self.store.dav.is_some()
    }

    /// How many files the store is asked to do something with at a time. A
    /// bucket takes many requests, and a drive soon has too many.
    pub fn at_once(&self) -> usize {
        if self.directories() {
            16
        } else {
            crate::stored::ASKED_AT_ONCE
        }
    }

    /// Whether something is at `path` that can be removed: not in a bucket,
    /// if it is a folder that nobody made there.
    pub fn holds(&self, path: &str) -> bool {
        self.directories() || self.made.contains(path) || self.versions.contains_key(path)
    }

    /// How finely the store keeps the time of a file.
    pub fn precision(&self) -> Precision {
        match &self.store.native {
            Some(native) => native.precision(),
            None if self.store.dav.is_some() => Precision::Seconds,
            None => Precision::Nanoseconds,
        }
    }

    /// The item listed at `path` in a drive.
    fn item(&self, path: &str) -> Result<&Item, Failure> {
        match self.versions.get(path) {
            Some(Version::Drive(item)) => Ok(item),
            _ => Err(unsafe_listing()),
        }
    }

    /// What the store says of the bytes at `path` without their being read,
    /// such as Google Drive's `sha256Checksum`.
    pub fn said(&self, path: &str) -> Said {
        let version = self.versions.get(path);
        version.map(Version::said).unwrap_or_default()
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
        if let Some(native) = &self.store.native {
            let place = self.store.named(&key);
            return native.read_at(self.item(path)?, offset, len, place).await;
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
        let current = if let Some(native) = &self.store.native {
            native.stat(&key).await?.map(Version::Drive)
        } else {
            let there = self.store.stat(&key).await?;
            there.map(|there| Version::bucket(&there, &self.store))
        };
        let before = self.versions.get(path);
        let same = current
            .zip(before)
            .is_some_and(|(now, before)| now.is_still(before));
        if !same {
            return Err(Failure::Changed(format!(
                "{} changed during sync. Inspect it and run again.",
                self.store.named(&key)
            )));
        }
        Ok(key)
    }

    /// Keeps an old file under a different key, in the same store. The folder it
    /// goes to is there.
    ///
    /// # Errors
    ///
    /// Stops on a changed file or a failed server-side copy.
    pub async fn backup(&self, path: &str, to: &str) -> Result<(), Failure> {
        let key = self.unchanged(path).await?;
        if let Some(dav) = &self.store.dav {
            return dav.transfer("COPY", &key, to, self.tag(path)).await;
        }
        if let Some(native) = &self.store.native {
            return native.copy(self.item(path)?, &key, to).await;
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

    /// Makes a folder that files are moved into. The one it lies in is there.
    /// Nothing is done in a bucket, where folders are only part of names.
    ///
    /// # Errors
    ///
    /// Fails if the store refuses, or a file has that name.
    pub async fn make_folder(&self, path: &str) -> Result<(), Failure> {
        self.make_folder_at(&join(&self.root, path)).await
    }

    /// As [`Self::make_folder`], of a key of the store, with the folders it lies
    /// in.
    ///
    /// # Errors
    ///
    /// Fails if the store refuses, or a file has that name.
    pub async fn make_folder_at(&self, key: &str) -> Result<(), Failure> {
        if !self.directories() {
            return Ok(());
        }
        self.store.mkdir(key).await
    }

    /// Moves a listed file to `to`, where nothing was listed. Gives what tells
    /// this version of the object from another, if the store says so.
    ///
    /// # Errors
    ///
    /// Fails if the file changed, if something is at `to` by now, or if the
    /// store refuses.
    pub async fn move_file(&self, path: &str, to: &str) -> Result<Option<Vec<u8>>, Failure> {
        let (key, to) = (self.unchanged(path).await?, join(&self.root, to));
        if let Some(dav) = &self.store.dav {
            dav.transfer("MOVE", &key, &to, self.tag(path)).await?;
            return Ok(None);
        }
        if let Some(native) = &self.store.native {
            let item = self.item(path)?;
            let there = native.stat(&to).await?;
            if there.is_some_and(|there| there.id != item.id) {
                return Err(self.taken(&to));
            }
            native.rename(item, &key, &to).await?;
            return Ok(None);
        }
        if self.store.stat(&to).await?.is_some() {
            return Err(self.taken(&to));
        }
        let (operator, refused) = (&self.store.operator, self.store.refused);
        let place = self.store.named(&key);
        let copied = operator.copy(&key, &to).await;
        let copied = copied.map_err(|e| failure(&e, &place, "moved", refused))?;
        let removed = operator.delete(&key).await;
        removed.map_err(|e| failure(&e, &place, "removed", refused))?;
        let mut tag = copied.etag().map(str::to_owned);
        if tag.is_none() {
            let now = self.store.stat(&to).await?;
            tag = now.and_then(|now| now.etag().map(str::to_owned));
        }
        Ok(tag.map(String::into_bytes))
    }

    fn taken(&self, key: &str) -> Failure {
        Failure::Changed(format!(
            "Something was put at {} during sync. Inspect it and run again.",
            self.store.named(key)
        ))
    }

    /// Removes just the listed object, or an empty folder. Nothing is done
    /// about a folder of a bucket that nobody made there.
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
        if directory && self.store.native.is_none() {
            return self.remove_made(path).await;
        }
        if let Some(native) = &self.store.native {
            let (item, key) = (self.item(path)?, join(&self.root, path));
            if directory {
                let now = native.stat(&key).await?.ok_or_else(unsafe_listing)?;
                if now.id != item.id
                    || !now.folder
                    || !native.children(&now, &key).await?.is_empty()
                {
                    return Err(unsafe_listing());
                }
            } else {
                self.unchanged(path).await?;
            }
            return native.delete(item, &key, trash).await;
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
        self.remove_made("").await
    }

    /// Removes a folder of a bucket, if it was made there.
    async fn remove_made(&self, path: &str) -> Result<(), Failure> {
        if !self.made.contains(path) {
            return Ok(());
        }
        let key = prefix(&join(&self.root, path));
        let removed = self.store.operator.delete(&key).await;
        removed.map_err(|e| failure(&e, &self.store.named(&key), "removed", self.store.refused))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drive that works out the digest of a file a moment after it took
    /// the file has not changed the file. One that gives another has.
    #[test]
    fn a_digest_that_is_said_later_is_no_change() {
        let item = |digest: Option<u8>, version: &str| {
            let mut item = Item::top("id".into());
            item.version = Some(version.into());
            item.digest = digest.map(|byte| FileDigest::QuickXor([byte; 20]));
            Version::Drive(item)
        };
        let before = item(None, "1");
        assert!(item(Some(1), "1").is_still(&before));
        assert!(before.is_still(&item(Some(1), "1")));
        assert!(item(Some(1), "1").is_still(&item(Some(1), "1")));
        assert!(!item(Some(2), "1").is_still(&item(Some(1), "1")));
        assert!(!item(Some(1), "2").is_still(&before));
    }
}
