//! What a source holds, encrypted or decrypted.

use crate::blocks::{self, HEADER_LEN, Nonce};
use crate::keys::Keys;
use crate::names::Kind;
use crate::reading::{Reading, Way};
use model::artifact::{Entry, EntryKind, EntryMetadata};
use model::place::{
    Arrived, Capabilities, Description, Failure, Foreknown, Pending, Reader, Source,
};
use model::sealed::{self, HEADER, Range};
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::OnceCell;

/// The entries of a source under other names, in the order of those.
#[derive(Debug)]
struct Renamed {
    description: Description,
    /// For each entry, its place in the source it is from.
    places: Vec<usize>,
}

/// Gives each entry of `from` the path that `rename` makes of its name and
/// the size that `resize` makes of its size. What either has nothing for is
/// left out with everything in it, and told to `left_out`.
fn renamed(
    from: Description,
    name: String,
    rename: impl Fn(&str, Kind) -> Result<Option<String>, Failure>,
    resize: impl Fn(&Entry, u64) -> Result<Option<u64>, Failure>,
    mut left_out: impl FnMut(&Entry),
) -> Result<Renamed, Failure> {
    // The new path of every folder, for what is in it.
    let mut folders: HashMap<String, String> = HashMap::new();
    let mut entries = BTreeMap::new();
    for (place, ((entry, metadata), known)) in from.entries.into_iter().zip(from.known).enumerate()
    {
        let path = if entry.path.is_empty() {
            Some(String::new())
        } else {
            let (folder, last) = entry.path.rsplit_once('/').unwrap_or(("", &entry.path));
            let Some(folder) = folders.get(folder) else {
                // It is in something that was left out.
                continue;
            };
            let kind = match entry.kind {
                EntryKind::Directory => Kind::Folder,
                _ => Kind::File,
            };
            rename(last, kind)?.map(|last| {
                if folder.is_empty() {
                    last
                } else {
                    format!("{folder}/{last}")
                }
            })
        };
        let kind = match entry.kind {
            EntryKind::Directory => Some(EntryKind::Directory),
            EntryKind::File { size } => resize(&entry, size)?.map(|size| EntryKind::File { size }),
            EntryKind::Symlink { .. } => None,
        };
        // A path that is taken is the second of two names for one thing, as
        // in a store that tells large letters from small ones.
        let (Some(path), Some(kind)) = (path, kind) else {
            left_out(&entry);
            continue;
        };
        if entries.contains_key(&path) {
            left_out(&entry);
            continue;
        }
        if kind == EntryKind::Directory {
            folders.insert(entry.path, path.clone());
        }
        let renamed = Entry {
            path: path.clone(),
            kind,
        };
        entries.insert(path, (place, (renamed, metadata), known));
    }
    let mut description = Description {
        name,
        entries: Vec::with_capacity(entries.len()),
        known: Vec::with_capacity(entries.len()),
    };
    let mut places = Vec::with_capacity(entries.len());
    for (place, entry, known) in entries.into_values() {
        places.push(place);
        description.entries.push(entry);
        description.known.push(known);
    }
    Ok(Renamed {
        description,
        places,
    })
}

impl Renamed {
    /// The place of `file` in the source it is from, and its size here.
    fn file(&self, file: usize) -> Result<(usize, u64), Failure> {
        let place = self.places.get(file);
        let entry = self.description.entries.get(file);
        match (place, entry) {
            (Some(place), Some((entry, _))) if entry.is_file() => Ok((*place, entry.size())),
            _ => Err(Failure::Absent(format!("there is no file {file}"))),
        }
    }

    /// `file` as a message names it.
    fn named(&self, file: usize) -> Arc<str> {
        match self.description.entries.get(file) {
            Some((entry, _)) if !entry.path.is_empty() => entry.path.as_str().into(),
            _ => self.description.name.as_str().into(),
        }
    }
}

/// Refuses a range that is not in a file of `size` bytes.
fn in_file(offset: u64, len: u64, size: u64) -> Result<(), Failure> {
    match offset.checked_add(len) {
        Some(end) if end <= size => Ok(()),
        _ => Err(Failure::Fatal(format!(
            "{len} bytes from byte {offset} on are not in a file of {size}"
        ))),
    }
}

/// What another source holds, encrypted: the names, the sizes and the
/// bytes. Nothing is encrypted before it is read.
///
/// Every file has a nonce of its own, chosen at random when this is made.
/// So the same file is other bytes in another `Sealed`, and a copy that was
/// cut off half way through a file begins that file again.
#[derive(Debug)]
pub struct Sealed {
    source: Arc<dyn Source>,
    keys: Arc<Keys>,
    entries: Renamed,
    nonces: Vec<Nonce>,
}

impl Sealed {
    /// What `source` holds, encrypted with `keys`. Also gives the paths of
    /// the symbolic links, which have no encrypted form and are left out.
    ///
    /// # Errors
    ///
    /// Returns what kept the source from being described, and refuses a
    /// name that is too long to be encrypted.
    pub async fn new(
        source: Arc<dyn Source>,
        keys: Arc<Keys>,
    ) -> Result<(Self, Vec<String>), Failure> {
        let described = source.describe().await?;
        let rename = |name: &str, kind| {
            keys.seal_name(name, kind).map(Some).ok_or_else(|| {
                Failure::Fatal(format!(
                    "{name:?} is too long a name to be encrypted. There is room for 143 bytes, and it has {}. Give it a shorter name.",
                    name.len()
                ))
            })
        };
        let of_a_file = matches!(described.entries.first(), Some((root, _)) if root.is_file());
        let kind = if of_a_file { Kind::File } else { Kind::Folder };
        let name = rename(&described.name, kind)?.unwrap_or_default();
        let mut links = Vec::new();
        let mut entries = renamed(
            described,
            name,
            rename,
            |entry, size| {
                sealed::sealed_size(size).map(Some).ok_or_else(|| {
                    Failure::Fatal(format!("{:?} is too large to be encrypted", entry.path))
                })
            },
            |entry| links.push(entry.path.clone()),
        )?;
        let mut random = vec![0; entries.places.len() * size_of::<Nonce>()];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| Failure::Fatal("this system gives no random numbers".into()))?;
        let nonces = random.as_chunks().0.to_vec();
        for (known, nonce) in entries.description.known.iter_mut().zip(&nonces) {
            // What is known of the bytes is not true of them encrypted.
            *known = Foreknown {
                validator: nonce.to_vec(),
                ..Foreknown::default()
            };
        }
        let sealed = Self {
            source,
            keys,
            entries,
            nonces,
        };
        Ok((sealed, links))
    }
}

impl Source for Sealed {
    fn capabilities(&self) -> Capabilities {
        self.source.capabilities()
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(std::future::ready(Ok(self.entries.description.clone())))
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        Box::pin(async move {
            let (place, size) = self.entries.file(file)?;
            in_file(offset, len, size)?;
            let nonce = self
                .nonces
                .get(file)
                .copied()
                .ok_or_else(|| Failure::Absent(format!("there is no file {file}")))?;
            let mut reading = Reading {
                keys: self.keys.clone(),
                way: Way::Seal,
                nonce,
                named: self.entries.named(file),
                reader: None,
                next: 0,
                left: 0,
                ready: Vec::new(),
                skip: 0,
                owed: len,
            };
            // The header is not read from anywhere.
            let of_the_header = len.min(HEADER.saturating_sub(offset));
            if of_the_header > 0 {
                let header = blocks::header(nonce);
                let wanted = header.iter().skip(usize::try_from(offset).unwrap_or(0));
                reading.ready = wanted.copied().collect();
                let most = usize::try_from(of_the_header).unwrap_or(HEADER_LEN);
                reading.ready.truncate(most);
            }
            if len > of_the_header {
                let run = sealed::blocks_of_sealed(Range {
                    offset: offset + of_the_header - HEADER,
                    len: len - of_the_header,
                });
                let opened = sealed::opened_size(size).unwrap_or_default();
                let held = sealed::held_by(run, opened);
                reading.reader = Some(self.source.open(place, held.offset, held.len).await?);
                reading.next = run.first;
                reading.left = held.len;
                reading.skip = usize::try_from(run.skip).unwrap_or(usize::MAX);
            }
            Ok(Box::new(reading) as Box<dyn Reader>)
        })
    }
}

/// What an encrypted source holds, decrypted.
#[derive(Debug)]
pub struct Opened {
    source: Arc<dyn Source>,
    keys: Arc<Keys>,
    entries: Renamed,
    /// The nonce of each file, once it was read.
    nonces: Vec<OnceCell<Nonce>>,
}

/// What of an encrypted source was not decrypted.
#[derive(Debug, Default)]
pub struct LeftOut {
    /// Paths, as they are in the source, of what was not encrypted with
    /// these keys.
    pub strange: Vec<String>,
    /// Paths, decrypted, of files that are of a size no encrypted file has.
    /// The end of each was cut off.
    pub cut_off: Vec<String>,
}

impl Opened {
    /// What `source` holds, decrypted with `keys`. The root is called
    /// `name`, or what the source calls it. Also gives what could not be
    /// decrypted.
    ///
    /// # Errors
    ///
    /// Returns what kept the source from being described.
    pub async fn new(
        source: Arc<dyn Source>,
        keys: Arc<Keys>,
        name: Option<&str>,
    ) -> Result<(Self, LeftOut), Failure> {
        let described = source.describe().await?;
        let name = name.unwrap_or(&described.name).to_owned();
        let mut left_out = LeftOut::default();
        let mut entries = renamed(
            described,
            name.clone(),
            |name, kind| Ok(keys.open_name(name, kind)),
            |_, size| Ok(sealed::opened_size(size)),
            |entry| match keys.open_path(&entry.path, Kind::File) {
                Some(path) if entry.is_file() && sealed::opened_size(entry.size()).is_none() => {
                    left_out
                        .cut_off
                        .push(if path.is_empty() { name.clone() } else { path });
                }
                _ => left_out.strange.push(entry.path.clone()),
            },
        )?;
        for known in &mut entries.description.known {
            // What is known of the bytes is not true of them decrypted. A
            // file that did not change is still the same file.
            known.digest = None;
            known.hint = None;
        }
        let nonces = entries.places.iter().map(|_| OnceCell::new()).collect();
        let opened = Self {
            source,
            keys,
            entries,
            nonces,
        };
        Ok((opened, left_out))
    }

    /// What was decrypted, as [`Source::describe`] gives it. There is
    /// nothing at all if the source is one file and that was cut off.
    pub fn entries(&self) -> &[(Entry, EntryMetadata)] {
        &self.entries.description.entries
    }

    /// The nonce in `header`, with which `file` begins.
    fn nonce(&self, file: usize, header: &[u8]) -> Result<Nonce, Failure> {
        blocks::nonce_in(header).ok_or_else(|| {
            Failure::Corrupt(format!(
                "{} is not an encrypted file: it does not begin as one does. Copy it to the encrypted place again.",
                self.entries.named(file)
            ))
        })
    }
}

impl Source for Opened {
    fn capabilities(&self) -> Capabilities {
        self.source.capabilities()
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(std::future::ready(Ok(self.entries.description.clone())))
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        Box::pin(async move {
            let (place, size) = self.entries.file(file)?;
            in_file(offset, len, size)?;
            let cell = self
                .nonces
                .get(file)
                .ok_or_else(|| Failure::Absent(format!("there is no file {file}")))?;
            let mut reading = Reading {
                keys: self.keys.clone(),
                way: Way::Open,
                nonce: [0; 24],
                named: self.entries.named(file),
                reader: None,
                next: 0,
                left: 0,
                ready: Vec::new(),
                skip: 0,
                owed: len,
            };
            if len == 0 {
                return Ok(Box::new(reading) as Box<dyn Reader>);
            }
            let encrypted = sealed::sealed_size(size).unwrap_or_default();
            let run = sealed::blocks_of(Range { offset, len });
            let there = sealed::sealed_in(run, encrypted);
            let mut reader;
            if run.first == 0 && cell.get().is_none() {
                // The header is in front of what is wanted, so both are one
                // request.
                reader = self.source.open(place, 0, there.offset + there.len).await?;
                let header = u32::try_from(HEADER).unwrap_or(u32::MAX);
                let header = reader.read(header, &Arrived::default()).await?;
                reading.nonce = self.nonce(file, &header)?;
                // Another reader may have been quicker.
                let _ = cell.set(reading.nonce);
            } else {
                let read = || async {
                    let header = u32::try_from(HEADER).unwrap_or(u32::MAX);
                    self.nonce(file, &self.source.read(place, 0, header).await?)
                };
                reading.nonce = *cell.get_or_try_init(read).await?;
                reader = self.source.open(place, there.offset, there.len).await?;
            }
            reading.reader = Some(reader);
            reading.next = run.first;
            reading.left = there.len;
            reading.skip = usize::try_from(run.skip).unwrap_or(usize::MAX);
            Ok(Box::new(reading) as Box<dyn Reader>)
        })
    }
}
