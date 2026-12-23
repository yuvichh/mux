use crate::native::{Item, Native};
use crate::reach;
use crate::walk::walk;
use bytes::Buf;
use futures_core::Stream;
use model::artifact::{Entry, EntryKind, EntryMetadata, FileDigest, Timestamp};
use model::filter::Selection;
use model::listing::{self, FILE_MODE, Listed};
use model::location::Cloud;
use model::object::{self, Told};
use model::place::{
    Arrived, Capabilities, Description, Failure, Foreknown, Pending, Reader, Source,
};
use opendal::{Buffer, EntryMode, ErrorKind, Metadata, Operator};
use std::collections::HashSet;
use std::fmt;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// An object in a store, or everything below a path in one.
///
/// What is there is looked at once, when it is found: the path is listed,
/// and no object is read. An object that is then found to be another
/// version when it is opened is reported as changed.
#[derive(Debug, Clone)]
pub struct Objects(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    store: Operator,
    native: Option<Arc<dyn Native>>,
    /// How the store is written, before a path in it: `s3://bucket`.
    before: String,
    described: Description,
    /// For each entry that is a file, where it is and what was recorded of
    /// it.
    found: Vec<Option<Found>>,
    left_out: usize,
    /// Whether the store sends an object only if it is still the version
    /// that is asked for. One that does not is asked what it holds before
    /// each read.
    conditional: bool,
    /// What to do when the store refuses access.
    refused: &'static str,
}

/// One object as it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    /// Its path from the root of the store.
    key: String,
    size: u64,
    /// What the store gives to tell this version from another, if it gives
    /// anything.
    etag: Option<String>,
    modified: Option<Timestamp>,
    /// What may be the digest of its bytes: see [`reach::hint`].
    hint: Option<FileDigest>,
    /// The same as the drive says it, if it is in one.
    item: Option<Item>,
}

impl Found {
    fn of(key: String, said: &Metadata, before: &str) -> Self {
        Self {
            key,
            size: said.content_length(),
            etag: said.etag().map(str::to_owned),
            modified: said.last_modified().map(time),
            hint: reach::hint(before, said),
            item: None,
        }
    }

    fn of_drive(path: String, item: Item, size: u64) -> Self {
        Self {
            key: path,
            size,
            etag: item.version.clone(),
            modified: item.modified,
            hint: None,
            item: Some(item),
        }
    }

    /// Whether what the store says of the object now is what it said when
    /// the object was found, as far as both say. A listing and a single
    /// answer do not always give the same things, or a time as finely, so
    /// only what both give is held against each other, and a time to the
    /// second. What that comes to is decided in [`object::still_is`].
    fn still_is(&self, now: &Metadata) -> bool {
        let told = |same: bool| if same { Told::Same } else { Told::Different };
        let tag = match (&self.etag, now.etag()) {
            (Some(then), Some(now)) => told(then == now),
            _ => Told::Unsaid,
        };
        let changed = match (self.modified, now.last_modified()) {
            (Some(then), Some(now)) => told(then.seconds == time(now).seconds),
            _ => Told::Unsaid,
        };
        let same_size = now.content_length() == self.size;
        object::still_is(now.is_file(), same_size, tag, changed)
    }

    /// What tells this version of the object from another: what the store
    /// gives for that, or else its size and the time it was last changed.
    /// Nothing, for an object the store gives neither of, and such a file
    /// is begun again if a copy of it is cut off.
    fn known(&self, digest: Option<FileDigest>) -> Foreknown {
        let validator = match (&self.etag, self.modified) {
            (Some(etag), _) => etag.clone().into_bytes(),
            (None, Some(modified)) => [
                &self.size.to_le_bytes()[..],
                &modified.seconds.to_le_bytes(),
                &modified.nanos.to_le_bytes(),
            ]
            .concat(),
            (None, None) => Vec::new(),
        };
        let digest = digest.or_else(|| self.item.as_ref()?.digest);
        Foreknown {
            validator,
            digest,
            hint: self.hint,
        }
    }
}

/// A time as a store gives it, as a manifest records one.
pub(crate) fn time(at: opendal::raw::Timestamp) -> Timestamp {
    let at = SystemTime::from(at);
    match at.duration_since(UNIX_EPOCH) {
        Ok(since) => Timestamp {
            seconds: i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
            nanos: since.subsec_nanos(),
        },
        // Before 1970: so long before, counted back from the next second.
        Err(before) => {
            let before = before.duration();
            let whole = i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
            match before.subsec_nanos() {
                0 => Timestamp {
                    seconds: -whole,
                    nanos: 0,
                },
                nanos => Timestamp {
                    seconds: -whole - 1,
                    nanos: 1_000_000_000 - nanos,
                },
            }
        }
    }
}

/// How a store is looked at.
#[derive(Debug, Clone, Copy, Default)]
pub struct Asked {
    /// The digest of the object, if the user gave one. It can be said of
    /// one object and not of a folder of them.
    pub digest: Option<FileDigest>,
    /// What to do when the store refuses access, to end what is said of it.
    pub refused: &'static str,
}

impl Objects {
    /// Looks at what `store` holds at the path of `place`: one object, or
    /// everything below the path. The root of `store` is the bucket of
    /// `place`, or what it has for one.
    ///
    /// The copy is called what the last part of the path is, and a whole
    /// bucket is called what the bucket is.
    ///
    /// # Errors
    ///
    /// Returns a failure if the store cannot be reached or refuses, if
    /// nothing is at the path, or if a digest is given of a folder.
    pub async fn over(store: Operator, place: &Cloud, asked: Asked) -> Result<Self, Failure> {
        let looked = Self::look(store, place, asked).await;
        looked.map_err(|stopped| stopped.why)
    }

    /// The same, saying apart a store that refused.
    pub(crate) async fn look(
        store: Operator,
        place: &Cloud,
        asked: Asked,
    ) -> Result<Self, Stopped> {
        Self::look_filtered(store, place, asked, &mut Selection::default()).await
    }

    pub(crate) async fn look_filtered(
        store: Operator,
        place: &Cloud,
        asked: Asked,
        selection: &mut Selection,
    ) -> Result<Self, Stopped> {
        let before = crate::reach::before(place);
        let written = place.to_string();
        let name = [place.path.rsplit('/').next(), Some(place.bucket.as_str())];
        let name = name.into_iter().flatten().find(|name| !name.is_empty());
        let name = name.unwrap_or(&place.scheme).to_owned();
        let capability = store.info().capability();
        let mut looked = Looked {
            inner: Inner {
                store,
                native: None,
                before,
                described: Description {
                    name,
                    entries: Vec::new(),
                    known: Vec::new(),
                },
                found: Vec::new(),
                left_out: 0,
                conditional: capability.read_with_if_match,
                refused: asked.refused,
            },
            written,
        };

        // An object of exactly this name is what is meant. Only if there is
        // none is the name a folder's, unless it is written as one.
        let object = if place.folder {
            None
        } else if place.scheme == "webdav" {
            Some(looked.at(place).await?).filter(Metadata::is_file)
        } else {
            match looked.inner.store.stat(&place.path).await {
                Ok(said) if said.is_file() => Some(said),
                Ok(_) => None,
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => return Err(looked.stopped(&e)),
            }
        };
        match object {
            Some(said) => looked.one(&place.path, &said, asked.digest),
            None if asked.digest.is_some() => {
                return Err(Stopped::by(Failure::Fatal(format!(
                    "{} is not one object, and a digest can be given of one object only",
                    looked.written
                ))));
            }
            None => looked.below(place, selection).await?,
        }
        Ok(Self(Arc::new(looked.inner)))
    }

    /// List and read a path in a drive that is spoken to itself, so that
    /// what it says of a file is known without downloading its bytes.
    pub(crate) async fn from_drive(
        store: Operator,
        native: Arc<dyn Native>,
        place: &Cloud,
        asked: Asked,
        selection: &mut Selection,
    ) -> Result<Self, Failure> {
        let before = crate::reach::before(place);
        let written = place.to_string();
        let name = place
            .path
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(&place.scheme)
            .to_owned();
        let mut inner = Inner {
            store,
            native: Some(native.clone()),
            before,
            described: Description {
                name,
                entries: Vec::new(),
                known: Vec::new(),
            },
            found: Vec::new(),
            left_out: 0,
            conditional: false,
            refused: asked.refused,
        };
        let found = native.stat(&place.path).await?;
        let top = found.ok_or_else(|| Failure::Absent(format!("nothing is at {written}")))?;
        if !top.folder {
            if place.folder {
                return Err(Failure::Fatal(format!(
                    "{written} is a file, not a folder. Remove the trailing `/`."
                )));
            }
            let size = top.size.ok_or_else(|| {
                Failure::Fatal(format!(
                    "{written} lives only in the drive, and has no bytes of its own to copy. \
                     Export it there as a file."
                ))
            })?;
            let found = Found::of_drive(place.path.clone(), top, size);
            let file = Entry {
                path: String::new(),
                kind: EntryKind::File { size },
            };
            let recorded = EntryMetadata {
                mode: FILE_MODE,
                modified: found.modified,
            };
            inner.described.entries.push((file, recorded));
            inner.described.known.push(found.known(asked.digest));
            inner.found.push(Some(found));
            return Ok(Self(Arc::new(inner)));
        }
        if asked.digest.is_some() {
            return Err(Failure::Fatal(format!(
                "{written} is not one object, and a digest can be given of one object only"
            )));
        }
        walk_drive_folder(&mut inner, &*native, &place.path, top, selection).await?;
        Ok(Self(Arc::new(inner)))
    }

    /// How many things were left out: objects whose names no folder on
    /// this machine could hold, a second object of one name, an object
    /// that is in the way of a folder, and what has no bytes of its own to
    /// copy, as a document that lives only in a drive.
    pub fn left_out(&self) -> usize {
        self.0.left_out
    }
}

async fn walk_drive_folder(
    inner: &mut Inner,
    native: &dyn Native,
    root: &str,
    top: Item,
    selection: &mut Selection,
) -> Result<(), Failure> {
    let mut visited = HashSet::from([top.id.clone()]);
    let list = async |(dir, folder): (String, Item)| {
        let listed = native.children(&folder, &crate::join(root, &dir)).await?;
        Ok((dir, listed))
    };
    let keep = |(dir, listed): (String, Vec<Item>)| {
        let (mut kept, mut folders) = (Vec::with_capacity(listed.len()), Vec::new());
        for item in listed {
            let rel = crate::join(&dir, &item.name);
            if selection.skip(&rel, item.folder) {
                continue;
            }
            let key = crate::join(root, &rel);
            if item.folder {
                if selection.looks_into(&rel) && visited.insert(item.id.clone()) {
                    folders.push((rel.clone(), item.clone()));
                }
                let object = Found::of_drive(key, item, 0);
                let folder = Listed {
                    path: crate::prefix(&rel),
                    size: 0,
                    modified: object.modified,
                };
                kept.push((folder, object));
                continue;
            }
            // A document that lives only in the drive.
            let Some(size) = item.size else {
                inner.left_out += 1;
                continue;
            };
            let object = Found::of_drive(key, item, size);
            if selection.skip_file(&rel, size, object.modified) {
                continue;
            }
            let file = Listed {
                path: rel,
                size,
                modified: object.modified,
            };
            kept.push((file, object));
        }
        Ok((kept, folders))
    };
    let kept = walk((String::new(), top), list, keep).await?;
    let (objects, found): (Vec<_>, Vec<_>) = kept.into_iter().flatten().unzip();
    let made = listing::folder(&objects);
    inner.left_out += made.left_out;
    for from in made.from {
        let object = from.and_then(|index| found.get(index)).cloned();
        let known = object.as_ref().map(|object| object.known(None));
        inner.described.known.push(known.unwrap_or_default());
        inner.found.push(object);
    }
    inner.described.entries = made.entries;
    Ok(())
}

/// Why a store could not be looked at.
#[derive(Debug)]
pub(crate) struct Stopped {
    pub(crate) why: Failure,
    /// Whether it was the store refusing access.
    pub(crate) refused: bool,
}

impl Stopped {
    fn by(why: Failure) -> Self {
        Self {
            why,
            refused: false,
        }
    }
}

/// A store that is being looked at.
struct Looked {
    inner: Inner,
    /// How the place is written.
    written: String,
}

impl Looked {
    /// The place is the one object at `key`.
    fn one(&mut self, key: &str, said: &Metadata, digest: Option<FileDigest>) {
        let found = Found::of(key.to_owned(), said, &self.inner.before);
        let file = Entry {
            path: String::new(),
            kind: EntryKind::File { size: found.size },
        };
        let recorded = EntryMetadata {
            mode: FILE_MODE,
            modified: found.modified,
        };
        self.inner.described.entries.push((file, recorded));
        self.inner.described.known.push(found.known(digest));
        self.inner.found.push(Some(found));
    }

    /// What a WebDAV server says is at the place.
    async fn at(&self, place: &Cloud) -> Result<Metadata, Stopped> {
        let at = crate::webdav::stat(&self.inner.store, &place.path).await;
        let nothing =
            || Failure::Absent(format!("Nothing is at {}. Check the path.", self.written));
        at.and_then(|at| at.ok_or_else(nothing))
            .map_err(Stopped::by)
    }

    /// The place is everything below `path`.
    async fn below(&mut self, place: &Cloud, selection: &mut Selection) -> Result<(), Stopped> {
        let path = &place.path;
        let prefix = crate::prefix(path);
        let listed = if place.scheme == "webdav" {
            match crate::webdav::below(&self.inner.store, path, selection, false).await {
                Ok(listed) => listed,
                // A path that is written as a folder was not looked at before.
                // Perhaps there is none.
                Err(why) if place.folder => {
                    let is_file = self.at(place).await?.is_file();
                    let a_file = || {
                        let written = &self.written;
                        Failure::Fatal(format!("{written} is a file. Remove the trailing `/`."))
                    };
                    return Err(Stopped::by(if is_file { a_file() } else { why }));
                }
                Err(why) => return Err(Stopped::by(why)),
            }
        } else {
            self.list(place, selection).await?
        };
        self.describe(listed, &prefix, selection);
        Ok(())
    }

    /// Asks for everything below the path at once, or for one folder after
    /// another if not all of them are to be looked into.
    async fn list(
        &self,
        place: &Cloud,
        selection: &Selection,
    ) -> Result<Vec<opendal::Entry>, Stopped> {
        let path = &place.path;
        let prefix = crate::prefix(path);
        let whole = selection.depth.is_none();
        let list = async |folder: String| {
            let listed = self.inner.store.list_with(&folder).recursive(whole).await;
            match listed {
                Ok(listed) => Ok((folder, listed)),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok((folder, Vec::new())),
                Err(e) => Err(self.stopped(&e)),
            }
        };
        let keep = |(folder, mut listed): (String, Vec<opendal::Entry>)| {
            let mut folders = Vec::new();
            if !whole {
                // A folder that was made says so itself, and is listed in the
                // one it is in already.
                let is_in_it = |entry: &opendal::Entry| {
                    let below = entry.path().strip_prefix(&folder);
                    folder == prefix || below.is_some_and(|below| !below.is_empty())
                };
                listed.retain(is_in_it);
                let is_wanted = |entry: &&opendal::Entry| {
                    let below = entry.path().strip_prefix(&prefix).unwrap_or_default();
                    let below = below.trim_end_matches('/');
                    entry.metadata().is_dir()
                        && !below.is_empty()
                        && selection.looks_into(below)
                        && !selection.rules.excludes(below, true)
                };
                let wanted = listed.iter().filter(is_wanted);
                folders.extend(wanted.map(|entry| entry.path().to_owned()));
            }
            Ok((listed, folders))
        };
        let listed = walk(prefix.clone(), list, keep).await?.concat();
        // A bucket may be empty. A path in one is there only if something
        // is at it or below it.
        if listed.is_empty() && !path.is_empty() {
            let nothing = Failure::Absent(format!("nothing is at {}", self.written));
            return Err(Stopped::by(nothing));
        }

        Ok(listed)
    }

    fn describe(&mut self, listed: Vec<opendal::Entry>, prefix: &str, selection: &mut Selection) {
        let mut objects = Vec::with_capacity(listed.len());
        let mut found = Vec::with_capacity(listed.len());
        for entry in listed {
            let (key, said) = entry.into_parts();
            let Some(below) = key.strip_prefix(prefix) else {
                continue;
            };
            if selection.skip_key(below.trim_end_matches('/'), said.is_dir()) {
                continue;
            }
            let below = match said.mode() {
                EntryMode::FILE => below.to_owned(),
                EntryMode::DIR => format!("{}/", below.trim_end_matches('/')),
                // Something with no bytes of its own to copy.
                EntryMode::Unknown => {
                    self.inner.left_out += 1;
                    continue;
                }
            };
            let object = Found::of(key, &said, &self.inner.before);
            if said.is_file() && selection.skip_file(&below, object.size, object.modified) {
                continue;
            }
            objects.push(Listed {
                path: below,
                size: object.size,
                modified: object.modified,
            });
            found.push(object);
        }

        let made = listing::folder(&objects);
        self.inner.left_out += made.left_out;
        for from in made.from {
            let object = from.and_then(|index| found.get(index)).cloned();
            let known = object.as_ref().map(|object| object.known(None));
            self.inner.described.known.push(known.unwrap_or_default());
            self.inner.found.push(object);
        }
        self.inner.described.entries = made.entries;
    }

    fn stopped(&self, error: &opendal::Error) -> Stopped {
        Stopped {
            why: self.inner.failure(error, &self.written),
            refused: error.kind() == ErrorKind::PermissionDenied,
        }
    }
}

impl Inner {
    /// What an error of the store means for the transfer. `place` is what
    /// was being asked for.
    fn failure(&self, error: &opendal::Error, place: &str) -> Failure {
        failure(error, place, "read", self.refused)
    }

    /// How the object at `key` is written.
    fn named(&self, key: &str) -> String {
        if self.before.ends_with('/') {
            format!("{}{key}", self.before)
        } else {
            crate::join(&self.before, key)
        }
    }
}

/// What an error of a store means for the transfer. `place` is what was
/// being asked for, `done` what was being done to it, and `refused` what to
/// do when the store refuses access.
pub(crate) fn failure(error: &opendal::Error, place: &str, done: &str, refused: &str) -> Failure {
    let said = format!("{place} cannot be {done}: {}", said(error));
    match error.kind() {
        ErrorKind::NotFound => Failure::Absent(format!("nothing is at {place}")),
        ErrorKind::ConditionNotMatch => changed(place),
        ErrorKind::RateLimited => Failure::Unreachable(said),
        ErrorKind::PermissionDenied => Failure::Fatal(format!(
            "{place} cannot be {done}: the store refuses access. {refused}"
        )),
        _ if error.is_temporary() => Failure::Unreachable(said),
        _ => Failure::Fatal(said),
    }
}

/// What a store's error says, and what lies behind it, without the
/// request it was the answer to.
fn said(error: &opendal::Error) -> String {
    let mut said = error.message().to_owned();
    if said.is_empty() {
        said = error.kind().to_string();
    }
    let mut behind = std::error::Error::source(error);
    while let Some(deeper) = behind {
        said.push_str(": ");
        said.push_str(&deeper.to_string());
        behind = deeper.source();
    }
    said
}

fn changed(place: &str) -> Failure {
    Failure::Changed(format!("{place} has changed since the copy began"))
}

impl Source for Objects {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: true,
            // Each read is a request of its own to the store.
            multiplexed: false,
            near: false,
        }
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(std::future::ready(Ok(self.0.described.clone())))
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        Box::pin(async move {
            let inner = &self.0;
            let Some(found) = inner.found.get(file).and_then(Option::as_ref) else {
                return Err(Failure::Absent(format!(
                    "entry {file} of {} is not a file",
                    inner.before
                )));
            };
            let place = inner.named(&found.key);
            let Some(end) = offset.checked_add(len).filter(|&end| end <= found.size) else {
                return Err(Failure::Absent(format!(
                    "{place} is an object of {} bytes",
                    found.size
                )));
            };
            if let (Some(native), Some(item)) = (&inner.native, &found.item) {
                let body = native.open(item, offset..end, place).await?;
                let body: Box<dyn Reader> = Box::new(body);
                return Ok(body);
            }
            // The object that is read is the one that was found, or the
            // bytes of two versions would be put together.
            let mut asking = inner.store.reader_with(&found.key);
            match &found.etag {
                Some(etag) if inner.conditional && !etag.starts_with("W/") => {
                    asking = asking.if_match(etag);
                }
                _ => {
                    let now = inner.store.stat(&found.key).await;
                    let now = now.map_err(|e| match e.kind() {
                        ErrorKind::NotFound => changed(&place),
                        _ => inner.failure(&e, &place),
                    })?;
                    if !found.still_is(&now) {
                        return Err(changed(&place));
                    }
                }
            }
            let reader = asking.await;
            let body = Body::of(reader, offset..end, place, inner.refused).await?;
            let body: Box<dyn Reader> = Box::new(body);
            Ok(body)
        })
    }
}

/// Bytes of one file in a drive, read in order as its answer brings them.
pub(crate) struct DriveBody {
    /// None if nothing was asked for.
    response: Option<reqwest::Response>,
    here: bytes::Bytes,
    place: String,
    left: u64,
}

impl DriveBody {
    pub(crate) fn of(response: Option<reqwest::Response>, place: String, left: u64) -> Self {
        Self {
            response,
            here: bytes::Bytes::new(),
            place,
            left,
        }
    }
}

impl fmt::Debug for DriveBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DriveBody")
            .field("place", &self.place)
            .field("left", &self.left)
            .finish_non_exhaustive()
    }
}

trait ChunkStream {
    type Chunk: Buf;
    fn next_chunk(&mut self) -> Pending<'_, Option<Self::Chunk>>;
}

async fn read_buffered<S: ChunkStream>(
    stream: &mut S,
    here: &mut S::Chunk,
    left: &mut u64,
    place: &str,
    len: u32,
    arrived: &Arrived,
) -> Result<Vec<u8>, Failure> {
    if u64::from(len) > *left {
        return Err(Failure::Fatal(format!(
            "{place} was opened for fewer bytes than are read from it"
        )));
    }
    let len = len as usize;
    let mut read = Vec::with_capacity(len);
    while read.len() < len {
        if !here.has_remaining() {
            match stream.next_chunk().await? {
                Some(more) => *here = more,
                None => {
                    return Err(Failure::Unreachable(format!(
                        "the answer for {place} ended before the bytes that were asked for"
                    )));
                }
            }
            continue;
        }
        let piece = here.chunk();
        let taken = piece.len().min(len - read.len());
        read.extend_from_slice(&piece[..taken]);
        here.advance(taken);
        arrived.add(taken);
    }
    *left -= len as u64;
    Ok(read)
}

struct DriveChunks<'a> {
    response: Option<&'a mut reqwest::Response>,
    place: &'a str,
}

impl ChunkStream for DriveChunks<'_> {
    type Chunk = bytes::Bytes;
    fn next_chunk(&mut self) -> Pending<'_, Option<Self::Chunk>> {
        Box::pin(async move {
            let Some(response) = self.response.as_deref_mut() else {
                return Ok(None);
            };
            response.chunk().await.map_err(|e| {
                Failure::Unreachable(format!(
                    "{} could not be read: {}",
                    self.place,
                    e.without_url()
                ))
            })
        })
    }
}

impl Reader for DriveBody {
    fn read<'a>(&'a mut self, len: u32, arrived: &'a Arrived) -> Pending<'a, Vec<u8>> {
        Box::pin(async move {
            let mut chunks = DriveChunks {
                response: self.response.as_mut(),
                place: &self.place,
            };
            read_buffered(
                &mut chunks,
                &mut self.here,
                &mut self.left,
                &self.place,
                len,
                arrived,
            )
            .await
        })
    }
}

/// The bytes of one object from where it was opened to where it was opened
/// to, read in order as they arrive.
pub(crate) struct Body {
    stream: Pin<Box<dyn Stream<Item = opendal::Result<Buffer>> + Send>>,
    /// What has arrived and not been handed over yet.
    here: Buffer,
    place: String,
    /// How many bytes are left of what it was opened for.
    left: u64,
    /// What to do when the store refuses access.
    refused: &'static str,
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Body")
            .field("place", &self.place)
            .field("left", &self.left)
            .finish_non_exhaustive()
    }
}

struct ObjectChunks<'a> {
    stream: &'a mut Pin<Box<dyn Stream<Item = opendal::Result<Buffer>> + Send>>,
    place: &'a str,
    refused: &'static str,
}

impl ChunkStream for ObjectChunks<'_> {
    type Chunk = Buffer;
    fn next_chunk(&mut self) -> Pending<'_, Option<Self::Chunk>> {
        Box::pin(async move {
            match poll_fn(|cx| self.stream.as_mut().poll_next(cx)).await {
                Some(Ok(more)) => Ok(Some(more)),
                Some(Err(e)) => Err(lost(&e, self.place, self.refused)),
                None => Ok(None),
            }
        })
    }
}

impl Reader for Body {
    fn read<'a>(&'a mut self, len: u32, arrived: &'a Arrived) -> Pending<'a, Vec<u8>> {
        Box::pin(async move {
            let mut chunks = ObjectChunks {
                stream: &mut self.stream,
                place: &self.place,
                refused: self.refused,
            };
            read_buffered(
                &mut chunks,
                &mut self.here,
                &mut self.left,
                &self.place,
                len,
                arrived,
            )
            .await
        })
    }
}

impl Body {
    /// The bytes of `range` of the object `reader` reads, which is written
    /// as `place`: those that are wanted and no more, as one answer.
    pub(crate) async fn of(
        reader: opendal::Result<opendal::Reader>,
        range: std::ops::Range<u64>,
        place: String,
        refused: &'static str,
    ) -> Result<Self, Failure> {
        let left = range.end - range.start;
        let stream = match reader {
            Ok(reader) => reader.into_stream(range).await,
            Err(e) => Err(e),
        };
        match stream {
            Ok(stream) => Ok(Self {
                stream: Box::pin(stream),
                here: Buffer::new(),
                place,
                left,
                refused,
            }),
            Err(e) => Err(lost(&e, &place, refused)),
        }
    }
}

/// What it means that an object which was found cannot be read.
fn lost(error: &opendal::Error, place: &str, refused: &str) -> Failure {
    match error.kind() {
        // The object was there when it was found.
        ErrorKind::NotFound | ErrorKind::RangeNotSatisfied => changed(place),
        _ => failure(error, place, "read", refused),
    }
}
