mod direct;
mod filling;
mod record;
mod room;

use crate::native::{Item, Native, split};
use crate::objects::{Body, failure};
use crate::reach::{self, Store};
use crate::upload::Upload;
use direct::Direct;
use fs::Folder;
use futures_util::StreamExt;
use model::artifact::{Bitfield, EntryKind, Hash, Timestamp, Tree};
use model::object::{self, Ask, Here, Known, Start};
use model::place::{
    Arrived, Begun, Capabilities, Description, Existing, Expected, Failure, Naming, Pending,
    Precision, Reader, Said, Sink, Source,
};
use opendal::ErrorKind;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use tokio::runtime::Handle;

/// How many bytes of a file are read from this machine and handed to the
/// store at a time, which is also the size of the parts a large object is
/// sent in. A store takes no part smaller than 5 MiB but the last.
pub(crate) const PART: usize = 8 * 1024 * 1024;

/// How many parts of one object are on their way at a time.
const PARTS_AT_ONCE: usize = 4;

/// How many folders of a drive are listed at a time.
const FOLDERS_AT_ONCE: usize = 8;

/// How many small files are on their way at a time.
const FILES_AT_ONCE: usize = 32;

/// How many objects are asked at a time what time they were sent with.
pub(crate) const ASKED_AT_ONCE: usize = 32;

/// What the time a file was last changed is kept under, with its object. A
/// store's own time is when the object was sent. This is where rclone keeps
/// it too, written the same way, so each finds what the other left.
pub(crate) const TIME: &str = "mtime";

/// A tree's files in a store of objects, as a place to write to.
///
/// A store takes an object whole and in order, and shows nothing of it
/// until all of it is there. The engine writes a file in any order, reads
/// back what it wrote, and keeps notes beside it to carry on by. So each
/// file is made whole in a folder of this machine first, and is sent when
/// the engine says it is whole. What is in the store is then always a whole
/// file that has been checked as far as the transfer checks.
///
/// A copy that nobody reads from while it goes on can do without that, and
/// have files sent to a bucket as they arrive: see [`Stored::directly`].
///
/// A drive keeps empty folders. Buckets infer folders from object names.
/// Both keep file modification times and leave out links and permissions.
///
/// It is made, and its calls are made, where a Tokio runtime with more than
/// one thread is running: a call waits here for what that runtime sends.
#[derive(Debug, Clone)]
pub struct Stored(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    store: Store,
    tree: Arc<Tree>,
    /// The key of the root of the tree: of the one object, if the tree is
    /// one file, and otherwise what comes before each path.
    root: String,
    /// The tree in a folder of this machine, where each file is made whole.
    made: Folder,
    /// The folder that one is in, which is removed when the tree is done.
    staging: PathBuf,
    /// The files that are not made whole there, if that is wanted.
    direct: Option<Direct>,
    /// Whether each file is in the store: sent there, or found there.
    there: Vec<AtomicBool>,
    /// Whether the store keeps what it is given to keep with an object.
    keeps_times: bool,
    /// For each entry, whether the store had it as the tree records it
    /// when it was looked at, which is done once.
    current: OnceLock<Vec<bool>>,
    /// Existing destination file metadata, populated on demand for explicit
    /// comparison modes (`--size-only`, `--update`, `--ignore-existing`, `--checksum`).
    existing: OnceLock<Vec<Option<Existing>>>,
    /// Provider validators (such as S3/GCS/Azure `ETags`) returned directly by
    /// completed uploads, keyed by entry path.
    written_validators: Mutex<HashMap<String, Vec<u8>>>,
    runtime: Handle,
    progress: Arc<Arrived>,
}

impl Stored {
    /// The tree inside the folder `dir` of `store`, under its own name, to
    /// be filled in. `dir` has no `/` at either end, and is empty for the
    /// top of the store. `staging` is a folder of this machine for the
    /// files that are on their way: the tree is made in it under its own
    /// name, and removed from it when it is done. A second run that is
    /// given the same one carries on with what the first left there.
    ///
    /// Nothing is touched until [`Sink::begin`].
    ///
    /// # Panics
    ///
    /// Panics if it is not called from within a Tokio runtime.
    pub fn inside(store: &Store, tree: Arc<Tree>, dir: &str, staging: &Path) -> Self {
        let root = crate::join(dir, tree.name());
        Self::at(store, tree, &root, staging)
    }

    /// A sync writes to the exact path, including the root of a store.
    pub fn at(store: &Store, tree: Arc<Tree>, root: &str, staging: &Path) -> Self {
        let root = root.to_owned();
        let capability = store.operator.info().capability();
        Self(Arc::new(Inner {
            store: store.clone(),
            made: Folder::inside(tree.clone(), staging),
            staging: staging.to_owned(),
            direct: None,
            there: (0..tree.entries().len())
                .map(|_| AtomicBool::new(false))
                .collect(),
            keeps_times: store.dav.is_none()
                && store.native.is_none()
                && capability.write_with_user_metadata,
            current: OnceLock::new(),
            existing: OnceLock::new(),
            written_validators: Mutex::default(),
            runtime: Handle::current(),
            progress: Arc::clone(&store.sent),
            root,
            tree,
        }))
    }

    /// How many links of the tree are left out, because a store has
    /// nothing to hold one as.
    pub fn left_out(&self) -> usize {
        let entries = self.0.tree.entries().iter();
        entries
            .filter(|entry| matches!(entry.kind, EntryKind::Symlink { .. }))
            .count()
    }

    /// Validators returned by the provider when uploading files in this run,
    /// keyed by relative entry path.
    pub fn validators(&self) -> HashMap<String, Vec<u8>> {
        self.0
            .written_validators
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The key of entry `file` in the store.
    fn key(&self, file: usize) -> String {
        let path = self.0.tree.entries().get(file).map(|entry| &entry.path);
        match path {
            Some(path) if !path.is_empty() => crate::join(&self.0.root, path),
            _ => self.0.root.clone(),
        }
    }

    /// How the object of entry `file` is written.
    fn named(&self, file: usize) -> String {
        self.0.store.named(&self.key(file))
    }

    fn size(&self, file: usize) -> u64 {
        let entry = self.0.tree.entries().get(file);
        entry.map_or(0, model::artifact::Entry::size)
    }

    fn is_there(&self, file: usize) -> bool {
        let there = self.0.there.get(file);
        there.is_some_and(|there| there.load(Ordering::Acquire))
    }

    fn set_there(&self, file: usize) {
        if let Some(there) = self.0.there.get(file) {
            there.store(true, Ordering::Release);
        }
    }

    /// Waits on this thread for `work`, which the runtime does.
    fn wait<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, Failure>> + Send + 'static,
    ) -> Result<T, Failure> {
        let (done, said) = std::sync::mpsc::sync_channel(1);
        self.0.runtime.spawn(async move {
            // Nobody waits any more if the call was given up.
            let _ = done.send(work.await);
        });
        said.recv().unwrap_or_else(|_| {
            Err(Failure::Fatal(
                "what was asked of the store was cut short".into(),
            ))
        })
    }

    /// What the time `at` is kept as with an object: seconds and the nine
    /// digits of what is left of one.
    fn time_kept(at: Timestamp) -> String {
        format!("{}.{:09}", at.seconds, at.nanos)
    }

    fn upload_body(&self, file: usize, size: u64) -> reqwest::Body {
        let this = self.clone();
        reqwest::Body::wrap_stream(futures_util::stream::try_unfold(0, move |offset| {
            let this = this.clone();
            async move {
                if offset == size {
                    return Ok::<_, std::io::Error>(None);
                }
                let len = u32::try_from((size - offset).min(PART as u64)).unwrap_or(u32::MAX);
                let made = this.0.made.clone();
                let bytes = tokio::task::spawn_blocking(move || made.read_at(file, offset, len))
                    .await
                    .map_err(std::io::Error::other)?
                    .map_err(std::io::Error::other)?;
                if bytes.len() != len as usize {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                Ok(Some((bytes, offset + u64::from(len))))
            }
        }))
    }

    /// Sends the file `file`, which is whole on this machine, to the store.
    /// Nothing is seen of it there until all of it has arrived.
    async fn send(self, file: usize) -> Result<(), Failure> {
        if !self.is_staged(file) {
            return self.send_directly(file).await;
        }
        let (key, place, size) = (self.key(file), self.named(file), self.size(file));
        if let Some(dav) = &self.0.store.dav {
            let old = crate::webdav::stat(&self.0.store.operator, &key).await?;
            if old.as_ref().is_some_and(opendal::Metadata::is_dir) {
                return Err(Failure::Fatal(format!(
                    "{place} is a folder. Choose a file path."
                )));
            }
            let sent = Some(&self.0.progress);
            dav.put(&key, size, self.upload_body(file, size), old.as_ref(), sent)
                .await?;
            self.set_there(file);
            return Ok(());
        }
        let recorded = self.0.tree.metadata(file).and_then(|kept| kept.modified);
        if let Some(native) = &self.0.store.native {
            let old = native.file(&key).await?;
            let upload = Upload {
                key: &key,
                place: &place,
                folder: Some(&self.0.made),
                file,
                size,
                modified: recorded,
                staging: &self.0.staging,
                progress: &self.0.progress,
            };
            native.put(upload, old.as_ref()).await?;
            self.set_there(file);
            return Ok(());
        }
        let sent = match self.send_object(file, recorded).await {
            // The store knows nothing of an upload that is under way. It
            // may have finished it, and the answer that said so was lost.
            // What is there now may as well be what was there before.
            Err(Failure::Absent(_)) => self.send_object(file, recorded).await,
            sent => sent,
        };
        sent?;
        self.set_there(file);
        Ok(())
    }

    /// Sends the file `file` to a store of objects, with the time it was
    /// last changed.
    async fn send_object(&self, file: usize, recorded: Option<Timestamp>) -> Result<(), Failure> {
        let (key, place, size) = (self.key(file), self.named(file), self.size(file));
        let refused = self.0.store.refused;
        let wrong = move |e: opendal::Error| failure(&e, &place, "written", refused);

        let mut writing = self.0.store.operator.writer_with(&key);
        // One request for a small file, and parts for a large one.
        writing = writing.chunk(PART).concurrent(PARTS_AT_ONCE);
        if let Some(at) = recorded.filter(|_| self.0.keeps_times) {
            writing = writing.user_metadata([(TIME.to_owned(), Self::time_kept(at))]);
        }
        let mut writer = writing.await.map_err(&wrong)?;

        let mut sent = 0;
        while sent < size {
            let piece = u32::try_from((size - sent).min(PART as u64)).unwrap_or(u32::MAX);
            let (made, from) = (self.0.made.clone(), sent);
            // Read where a thread may wait on the disk.
            let read = tokio::task::spawn_blocking(move || made.read_at(file, from, piece));
            let bytes = match read.await {
                Ok(Ok(bytes)) if bytes.len() == piece as usize => bytes,
                Ok(read) => {
                    let _ = writer.abort().await;
                    let why = read.map_or_else(|e| e.to_string(), |_| "it is too short".into());
                    return Err(Failure::Fatal(format!(
                        "what was made ready for {} cannot be read back: {why}",
                        self.named(file)
                    )));
                }
                Err(stopped) => {
                    let _ = writer.abort().await;
                    return Err(Failure::Fatal(format!(
                        "reading for the store was cut short: {stopped}"
                    )));
                }
            };
            sent += bytes.len() as u64;
            let count = bytes.len();
            if let Err(e) = writer.write(bytes).await {
                // What the store was sent of it is thrown away there.
                let _ = writer.abort().await;
                return Err(wrong(e));
            }
            self.0.progress.add(count);
        }
        let meta = writer.close().await.map_err(&wrong)?;
        if let Some(etag) = meta.etag() {
            self.set_validator(file, etag);
        }
        Ok(())
    }

    /// Keeps the tag the store gave the object of `file`.
    fn set_validator(&self, file: usize, tag: &str) {
        if let Some(entry) = self.0.tree.entries().get(file) {
            self.0
                .written_validators
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(entry.path.clone(), tag.as_bytes().to_vec());
        }
    }

    /// What a drive has for each file of the tree. A folder that several of
    /// them go in is asked once for all that is in it.
    async fn in_the_drive(&self, native: &dyn Native) -> Result<Vec<Option<Item>>, Failure> {
        let entries = self.0.tree.entries();
        let mut found = vec![None; entries.len()];
        let mut folders: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new();
        for (file, _) in entries.iter().enumerate().filter(|(_, e)| e.is_file()) {
            let key = self.key(file);
            let (dir, name) = split(&key);
            let files = folders.entry(dir.to_owned()).or_default();
            files.push((name.to_owned(), file));
        }
        let asking = folders.into_iter().map(|(dir, files)| async move {
            let mut there: HashMap<String, Option<Item>> = HashMap::new();
            let items = if let [(name, _)] = &files[..] {
                Vec::from_iter(native.stat(&crate::join(&dir, name)).await?)
            } else {
                match native.stat(&dir).await? {
                    Some(folder) if folder.folder => native.children(&folder, &dir).await?,
                    _ => Vec::new(),
                }
            };
            for item in items.into_iter().filter(|item| item.size.is_some()) {
                // Two of one name are neither of them the one that is meant.
                let twice = there.contains_key(&item.name);
                there.insert(item.name.clone(), (!twice).then_some(item));
            }
            let mut take = |name| there.remove(name).flatten();
            let files = files.iter().map(|(name, file)| (*file, take(name)));
            Ok::<_, Failure>(files.collect::<Vec<_>>())
        });
        let mut asking = futures_util::stream::iter(asking).buffer_unordered(FOLDERS_AT_ONCE);
        while let Some(folder) = asking.next().await {
            for (file, item) in folder? {
                found[file] = item;
            }
        }
        Ok(found)
    }

    /// For each entry, whether the store has an object for it of the size
    /// the tree gives, sent with the time the tree records.
    ///
    /// A listing says how large each object is and not what was sent with
    /// it. So what is there is listed once, and only an object of the
    /// right size is asked for its time, several of them at once.
    async fn look(self) -> Result<Vec<bool>, Failure> {
        let tree = &self.0.tree;
        let mut current = vec![false; tree.entries().len()];
        if let Some(native) = &self.0.store.native {
            for (file, item) in self.in_the_drive(&**native).await?.into_iter().enumerate() {
                let recorded = tree.metadata(file).and_then(|kept| kept.modified);
                current[file] = item.is_some_and(|item| {
                    item.size == Some(self.size(file))
                        && model::mirror::same_time(recorded, item.modified, native.precision())
                });
            }
            return Ok(current);
        }
        if !self.0.keeps_times {
            return Ok(current);
        }
        let (store, refused) = (&self.0.store.operator, self.0.store.refused);
        let entries = tree.entries();
        let one_file = entries.first().is_some_and(model::artifact::Entry::is_file);
        // A tree that is one file is the object at the root itself: there
        // is nothing below it to list, and the one object is asked.
        let mut sizes: HashMap<String, u64> = HashMap::new();
        if one_file {
            sizes.insert(self.0.root.clone(), self.size(0));
        } else {
            let below = crate::prefix(&self.0.root);
            let listed = match store.list_with(&below).recursive(true).await {
                Ok(listed) => listed,
                Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(failure(&e, &self.named(0), "read", refused)),
            };
            let files = listed
                .into_iter()
                .filter(|entry| entry.metadata().is_file());
            sizes.extend(files.map(|entry| {
                let size = entry.metadata().content_length();
                (entry.into_parts().0, size)
            }));
        }

        let files = tree.entries().iter().enumerate();
        let mut candidates = files.filter_map(|(file, entry)| {
            let recorded = tree.metadata(file)?.modified?;
            let right_size = sizes.get(&self.key(file)) == Some(&entry.size());
            (entry.is_file() && right_size).then_some((file, recorded))
        });
        let mut asking = tokio::task::JoinSet::new();
        loop {
            while asking.len() < ASKED_AT_ONCE {
                let Some((file, recorded)) = candidates.next() else {
                    break;
                };
                let this = self.clone();
                asking.spawn(async move { (file, this.was_sent_at(file, recorded).await) });
            }
            match asking.join_next().await {
                None => return Ok(current),
                Some(Ok((file, Ok(same)))) => current[file] = same,
                Some(Ok((_, Err(wrong)))) => return Err(wrong),
                Some(Err(stopped)) => {
                    return Err(Failure::Fatal(format!(
                        "looking at what the store holds was cut short: {stopped}"
                    )));
                }
            }
        }
    }

    /// Inspect existing destination files (size, mtime, and the digest a drive has)
    /// once for explicit comparison modes.
    async fn look_existing(self) -> Result<Vec<Option<Existing>>, Failure> {
        let tree = &self.0.tree;
        let mut found = vec![None; tree.entries().len()];
        if self.0.store.dav.is_some() {
            let mut files: Vec<usize> = (0..tree.entries().len()).collect();
            files.retain(|&file| tree.entries()[file].is_file());
            let asked = files.into_iter().map(|file| {
                let this = self.clone();
                async move {
                    crate::webdav::check_path(&this.key(file))?;
                    Ok::<_, Failure>((file, this.inspect_existing(file).await?))
                }
            });
            let mut asked = pin!(futures_util::stream::iter(asked).buffered(ASKED_AT_ONCE));
            while let Some(said) = asked.next().await {
                let (file, existing) = said?;
                found[file] = existing;
            }
            return Ok(found);
        }
        if let Some(native) = &self.0.store.native {
            for (file, item) in self.in_the_drive(&**native).await?.into_iter().enumerate() {
                found[file] = item.and_then(|item| {
                    Some(Existing {
                        size: item.size?,
                        modified: item.modified,
                        said: item.digest.map(Said::Digest).unwrap_or_default(),
                        precision: native.precision(),
                    })
                });
            }
            return Ok(found);
        }
        let (store, refused) = (&self.0.store.operator, self.0.store.refused);
        let one_file = tree
            .entries()
            .first()
            .is_some_and(model::artifact::Entry::is_file);
        let mut sizes: HashMap<String, u64> = HashMap::new();
        if one_file {
            sizes.insert(self.0.root.clone(), self.size(0));
        } else {
            let below = crate::prefix(&self.0.root);
            let listed = match store.list_with(&below).recursive(true).await {
                Ok(listed) => listed,
                Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(failure(&e, &self.named(0), "read", refused)),
            };
            for entry in listed.into_iter().filter(|e| e.metadata().is_file()) {
                let size = entry.metadata().content_length();
                sizes.insert(entry.into_parts().0, size);
            }
        }
        let mut candidates = tree
            .entries()
            .iter()
            .enumerate()
            .filter(|(file, entry)| entry.is_file() && sizes.contains_key(&self.key(*file)))
            .map(|(file, _)| file);
        let mut asking = tokio::task::JoinSet::new();
        loop {
            while asking.len() < ASKED_AT_ONCE {
                let Some(file) = candidates.next() else {
                    break;
                };
                let this = self.clone();
                asking.spawn(async move { (file, this.inspect_existing(file).await) });
            }
            match asking.join_next().await {
                None => return Ok(found),
                Some(Ok((file, Ok(info)))) => found[file] = info,
                Some(Ok((_, Err(wrong)))) => return Err(wrong),
                Some(Err(stopped)) => {
                    return Err(Failure::Fatal(format!(
                        "looking at what the store holds was cut short: {stopped}"
                    )));
                }
            }
        }
    }

    async fn inspect_existing(self, file: usize) -> Result<Option<Existing>, Failure> {
        let (key, place) = (self.key(file), self.named(file));
        match self.0.store.operator.stat(&key).await {
            Ok(meta) if meta.is_file() => {
                let modified = meta
                    .user_metadata()
                    .and_then(|kept| kept.get(TIME))
                    .and_then(|val| {
                        let (s, ns) = val.split_once('.')?;
                        if ns.len() != 9 {
                            return None;
                        }
                        Some(Timestamp {
                            seconds: s.parse().ok()?,
                            nanos: ns.parse().ok()?,
                        })
                    })
                    .or_else(|| meta.last_modified().map(crate::objects::time));
                Ok(Some(Existing {
                    size: meta.content_length(),
                    modified,
                    said: reach::hint(&self.0.store.before, &meta)
                        .map(Said::Hint)
                        .unwrap_or_default(),
                    precision: if self.0.store.dav.is_some() {
                        Precision::Seconds
                    } else {
                        Precision::Nanoseconds
                    },
                }))
            }
            Ok(_) => Ok(None),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(failure(&e, &place, "read", self.0.store.refused)),
        }
    }

    /// Whether the object of `file` is there with the size the tree gives,
    /// and was sent with the time `recorded`.
    async fn was_sent_at(self, file: usize, recorded: Timestamp) -> Result<bool, Failure> {
        let (key, place) = (self.key(file), self.named(file));
        match self.0.store.operator.stat(&key).await {
            Ok(found) => {
                let kept = found.user_metadata();
                let kept = kept.as_ref().and_then(|kept| kept.get(TIME));
                let same_time = kept == Some(Self::time_kept(recorded).as_str());
                Ok(found.is_file() && found.content_length() == self.size(file) && same_time)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(failure(&e, &place, "read", self.0.store.refused)),
        }
    }

    /// Whether the store has an object for `file` of the size the tree
    /// gives.
    async fn has_an_object_of_the_size(self, file: usize) -> Result<bool, Failure> {
        let (key, place) = (self.key(file), self.named(file));
        if let Some(native) = &self.0.store.native {
            let found = native.file(&key).await?;
            return Ok(found.is_some_and(|found| found.size == Some(self.size(file))));
        }
        match self.0.store.operator.stat(&key).await {
            Ok(found) => Ok(found.is_file() && found.content_length() == self.size(file)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(failure(&e, &place, "read", self.0.store.refused)),
        }
    }

    /// Whether the object of `file` holds the chunks `expected` says it
    /// has to: every one of them. A file is in the store whole or not at
    /// all, so one chunk that is wrong, or that nothing vouches for, makes
    /// it not the file. `chunks` are the file's, in order.
    async fn holds(
        self,
        file: usize,
        chunks: Vec<(u32, Hash)>,
    ) -> Result<(bool, Vec<u64>), Failure> {
        if !self.clone().has_an_object_of_the_size(file).await? {
            return Ok((false, Vec::new()));
        }
        let mut body = self.reader(file, 0..self.size(file)).await?;
        let arrived = model::place::Arrived::default();
        let mut examined = Vec::with_capacity(chunks.len());
        for (len, expected) in chunks {
            let bytes = body.read(len, &arrived).await?;
            examined.push(u64::from(len));
            if Hash::of(&bytes) != expected {
                return Ok((false, examined));
            }
        }
        Ok((true, examined))
    }

    /// The bytes of `range` of the object of `file`, as they arrive.
    async fn reader(&self, file: usize, range: Range<u64>) -> Result<Box<dyn Reader>, Failure> {
        let (key, place) = (self.key(file), self.named(file));
        if let Some(native) = &self.0.store.native {
            let item = native.file(&key).await?;
            let item = item.ok_or_else(|| native.absent(&key))?;
            return Ok(Box::new(native.open(&item, range, place).await?));
        }
        let reader = self.0.store.operator.reader(&key).await;
        let body = Body::of(reader, range, place, self.0.store.refused).await?;
        Ok(Box::new(body))
    }

    /// The digest each chunk of `file` has to have, in order, with its
    /// length, if `expected` vouches for every one of them and the file has
    /// bytes.
    fn vouched_for(&self, file: usize, expected: &Expected<'_>) -> Option<Vec<(u32, Hash)>> {
        let tree = &self.0.tree;
        let chunks = tree.file_chunks(file);
        let vouched: Option<Vec<(u32, Hash)>> = chunks
            .map(|index| Some((tree.locate(index)?.len, expected(index)?)))
            .collect();
        vouched.filter(|chunks| !chunks.is_empty())
    }

    /// Makes the folder of this machine ready for the files that are made
    /// whole in it, if there are any.
    fn begin_here(
        &self,
        expected: &Expected<'_>,
        examined: &(dyn Fn(u64) + Sync),
    ) -> Result<Begun, Failure> {
        let files = self.0.tree.entries().iter().enumerate();
        let files = files.filter(|(_, entry)| entry.is_file());
        let (staged, others): (Vec<usize>, Vec<usize>) = files
            .map(|(file, _)| file)
            .partition(|&file| self.is_staged(file));
        if staged.is_empty() && self.0.direct.is_some() {
            return Ok(Begun {
                held: Bitfield::new(self.0.tree.chunk_count()),
                named: Vec::new(),
                older: false,
            });
        }
        for file in others {
            self.0.made.keep(file)?;
        }
        self.0.made.begin(expected, examined)
    }
}

impl Sink for Stored {
    fn capabilities(&self) -> Capabilities {
        Sink::capabilities(&self.0.made)
    }

    /// What an earlier run made ready on this machine and did not send is
    /// found there, checked, and carried on with. A file that is whole
    /// there is sent now, and so is one with no bytes that the store does
    /// not have. And a file that the store has already is held if every
    /// chunk of it is vouched for and is right, which is found by reading
    /// it.
    fn begin(
        &self,
        expected: &Expected<'_>,
        examined: &(dyn Fn(u64) + Sync),
    ) -> Result<Begun, Failure> {
        if self.0.store.native.is_some() || self.0.store.dav.is_some() {
            let this = self.clone();
            self.wait(async move {
                let store = &this.0.store;
                if store.dav.is_some() {
                    for (index, _) in this.0.tree.entries().iter().enumerate() {
                        crate::webdav::check_path(&this.key(index))?;
                    }
                    if this.0.tree.is_file() {
                        crate::webdav::parent(store, &this.0.root).await?;
                    }
                }
                if let Some(native) = store.native.as_ref().filter(|_| this.0.tree.is_file()) {
                    native.mkdir(split(&this.0.root).0).await?;
                }
                for (index, entry) in this.0.tree.entries().iter().enumerate() {
                    let key = this.key(index);
                    if entry.kind == EntryKind::Directory && !key.is_empty() {
                        store.mkdir(&key).await?;
                    }
                }
                Ok(())
            })?;
        }
        let mut begun = self.begin_here(expected, examined)?;
        let tree = &self.0.tree;
        let files = tree.entries().iter().enumerate();
        for (file, _) in files.filter(|(_, entry)| entry.is_file()) {
            if self.is_there(file) {
                continue;
            }
            let chunks = tree.file_chunks(file);
            let vouched = self.vouched_for(file, expected);
            let here = if !self.is_staged(file) {
                self.carry_on(file, expected, &mut begun.held)?
            } else if begun.named.contains(&file) {
                Here::Whole
            } else if chunks.clone().any(|index| begun.held.get(index)) {
                Here::Part
            } else {
                Here::Nothing
            };
            let known = Known {
                empty: self.size(file) == 0,
                here,
                vouched: vouched.is_some(),
            };
            // What the store is asked, and what is done on its answer, are
            // decided in `model::object`. Here the asking is done.
            let yes = match (object::ask(known), vouched) {
                (Ask::WhetherThere, _) => {
                    self.wait(self.clone().has_an_object_of_the_size(file))?
                }
                (Ask::WhetherRight, Some(vouched)) => {
                    let (right, looked_at) = self.wait(self.clone().holds(file, vouched))?;
                    looked_at.into_iter().for_each(examined);
                    right
                }
                (Ask::Nothing | Ask::WhetherRight, _) => false,
            };
            match object::start(known, yes) {
                Start::Send => {
                    self.wait(self.clone().send(file))?;
                    if !begun.named.contains(&file) {
                        begun.named.push(file);
                    }
                }
                Start::Found => {
                    begun.named.retain(|&named| named != file);
                    self.throw_away(file)?;
                    chunks.for_each(|index| begun.held.set(index));
                    self.set_there(file);
                }
                Start::CarryOn | Start::Fetch => {}
            }
        }
        Ok(begun)
    }

    fn will_read_back(&self, file: usize) {
        self.is_wanted_again(file);
    }

    fn write(&self, file: usize, offset: u64, data: &[u8]) -> Result<(), Failure> {
        if self.is_staged(file) {
            self.0.made.write(file, offset, data)
        } else {
            self.take(file, offset, data)
        }
    }

    fn read_back(&self, file: usize, offset: u64, len: u32) -> Result<Vec<u8>, Failure> {
        let data = if self.is_staged(file) {
            self.0.made.read_back(file, offset, len)?
        } else {
            self.read_here(file, offset, len)?
        };
        self.0.progress.add(data.len());
        Ok(data)
    }

    fn small_files_at_once(&self) -> usize {
        FILES_AT_ONCE
    }

    fn together(&self, file: usize) -> u64 {
        self.chunks_in_a_part(file)
    }

    fn commit_progress(&self) -> u64 {
        self.0.progress.so_far()
    }

    fn notes(&self, file: usize, limit: usize) -> Result<Vec<u8>, Failure> {
        if self.is_staged(file) {
            self.0.made.notes(file, limit)
        } else {
            self.noted(file, limit)
        }
    }

    fn note(&self, file: usize, offset: u64, data: &[u8]) -> Result<(), Failure> {
        if self.is_staged(file) {
            self.0.made.note(file, offset, data)
        } else {
            self.write_down(file, offset, data)
        }
    }

    /// The file is sent as it is committed, or what is left of it, and is
    /// in the store when this returns. What was made of it on this machine
    /// is then thrown away. If it cannot be sent it stays here whole, with
    /// its notes, and the next run finds it and sends it.
    fn commit(&self, file: usize) -> Result<Naming, Failure> {
        self.wait(self.clone().send(file))?;
        if self.is_staged(file) {
            self.0.made.abort(file)?;
        }
        Ok(Naming::Named)
    }

    fn settle(&self) -> Result<Vec<usize>, Failure> {
        Ok(Vec::new())
    }

    fn abort(&self, file: usize) -> Result<(), Failure> {
        if self.is_staged(file) {
            self.0.made.abort(file)
        } else {
            self.throw_away(file)
        }
    }

    /// Whether the store has an object for `file` of the size the tree
    /// gives, sent with the time the tree records. The store is looked at
    /// the first time this is asked, for every file together.
    fn is_current(&self, file: usize) -> Result<bool, Failure> {
        let current = if let Some(current) = self.0.current.get() {
            current
        } else {
            let looked = self.wait(self.clone().look())?;
            self.0.current.get_or_init(|| looked)
        };
        Ok(current.get(file).copied().unwrap_or(false))
    }

    fn existing(&self, file: usize) -> Result<Option<Existing>, Failure> {
        let existing = if let Some(existing) = self.0.existing.get() {
            existing
        } else {
            let looked = self.wait(self.clone().look_existing())?;
            self.0.existing.get_or_init(|| looked)
        };
        Ok(existing.get(file).copied().flatten())
    }

    fn read_existing(&self, file: usize, offset: u64, len: u32) -> Result<Vec<u8>, Failure> {
        let this = self.clone();
        self.wait(async move {
            let key = this.key(file);
            let end = offset.checked_add(u64::from(len)).ok_or_else(|| {
                Failure::Fatal("Byte range overflow while reading object.".into())
            })?;
            if let Some(native) = &this.0.store.native {
                let item = native.file(&key).await?;
                let item = item.ok_or_else(|| native.absent(&key))?;
                return native.read_at(&item, offset, len, this.named(file)).await;
            }
            let data = this
                .0
                .store
                .operator
                .read_with(&key)
                .range(offset..end)
                .await
                .map_err(|e| failure(&e, &this.named(file), "read", this.0.store.refused))?;
            Ok(data.to_vec())
        })
    }

    fn keep(&self, file: usize) -> Result<(), Failure> {
        if self.is_staged(file) {
            self.0.made.keep(file)?;
        } else {
            self.look_for_parts(file)?;
            self.throw_away(file)?;
        }
        self.set_there(file);
        Ok(())
    }

    /// Every file is in the store by now, and what was made of the tree on
    /// this machine on the way is removed: the tree, and the folder it was
    /// in if nothing else is in that.
    fn finish(&self) -> Result<(), Failure> {
        let made = self.0.made.root();
        let removed = match std::fs::symlink_metadata(made) {
            Ok(found) if found.is_dir() => std::fs::remove_dir_all(made),
            Ok(_) => std::fs::remove_file(made),
            Err(e) => Err(e),
        };
        match removed {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(Failure::Fatal(format!(
                    "{} cannot be removed, where files were made ready for the store: {e}",
                    made.display()
                )));
            }
        }
        // Only if it is empty: another copy may have its files there.
        let _ = std::fs::remove_dir(&self.0.staging);
        Ok(())
    }
}

impl Source for Stored {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: true,
            multiplexed: false,
            near: false,
        }
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(std::future::ready(Ok(Description::of(&self.0.tree))))
    }

    /// A file that is in the store is read from the store, and one that is
    /// still being made from this machine, if it is made there.
    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        if !self.is_there(file) {
            if self.is_staged(file) {
                return self.0.made.open(file, offset, len);
            }
            let absent = Failure::Absent(format!("{} is still on its way", self.named(file)));
            return Box::pin(std::future::ready(Err(absent)));
        }
        Box::pin(async move {
            let place = self.named(file);
            let Some(end) = offset
                .checked_add(len)
                .filter(|&end| end <= self.size(file))
            else {
                return Err(Failure::Absent(format!(
                    "{place} is an object of {} bytes",
                    self.size(file)
                )));
            };
            self.reader(file, offset..end).await
        })
    }
}
