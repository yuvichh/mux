//! What is written down of a file that is sent in parts, so that a copy
//! that was cut off can carry on.
//!
//! The parts are in the store, which does not say what is in them. So what
//! was sent is noted on this machine, one line for each thing, and what the
//! engine notes of the digests with it. A line is only ever added. One that
//! was cut short is dropped, with all that follows it, when the lines are
//! read again.

use model::artifact::Hash;
use model::place::Failure;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// One thing that is written down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Line {
    /// The store was told of the file.
    Upload(Upload),
    /// A part is in the store under this tag, or is not any more.
    Part(u64, Option<String>),
    /// The engine noted these bytes at this place. They are written as hex.
    Note(u64, String),
}

/// What the store was told of the file, and what it calls the upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Upload {
    pub(super) id: String,
    /// How many chunks are in a part.
    pub(super) each: u64,
    /// What the object is to be kept with.
    pub(super) kept: Option<String>,
}

/// What an earlier run wrote down.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Earlier {
    pub(super) upload: Option<Upload>,
    /// The tag of each part that is in the store.
    pub(super) parts: BTreeMap<u64, String>,
    /// What the engine noted.
    pub(super) notes: Vec<u8>,
}

/// The most bytes of notes that are believed to be some. It is what those
/// of 10,000 parts of 5 GiB take in chunks of 1 MiB, and then some.
const MOST_NOTES: u64 = 4 << 30;

/// The lines, and the file they are in. No other mux adds to them while
/// this lasts.
#[derive(Debug)]
pub(super) struct Record {
    path: PathBuf,
    file: File,
}

impl Record {
    /// Where it is written down what became of the object `place` of the
    /// store at `address`. `staging` is the folder for what is on its way
    /// there.
    pub(super) fn path(staging: &Path, address: &str, place: &str) -> PathBuf {
        let id = Hash::of(format!("{address}\n{place}").as_bytes());
        staging.with_file_name(format!(".mux-parts-{id}"))
    }

    /// The lines at `path`, if there are any, and what they say.
    pub(super) fn open(path: &Path) -> Result<Option<(Self, Earlier)>, Failure> {
        let file = match Self::options().open(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            file => file.map_err(|e| unsaved(&e))?,
        };
        let mut record = Self::locked(path, file)?;
        let mut text = Vec::new();
        record
            .file
            .read_to_end(&mut text)
            .map_err(|e| unsaved(&e))?;
        let (earlier, good) = read(&text);
        record.cut(good)?;
        Ok(Some((record, earlier)))
    }

    /// Starts afresh at `path`.
    pub(super) fn create(path: &Path) -> Result<Self, Failure> {
        let made = path.parent().map_or(Ok(()), std::fs::create_dir_all);
        let file = made.and_then(|()| Self::options().create(true).open(path));
        let mut record = Self::locked(path, file.map_err(|e| unsaved(&e))?)?;
        record.cut(0)?;
        Ok(record)
    }

    /// How the file is opened. Not to append to it: Windows makes no file
    /// shorter that was opened so, and the lock keeps the others out.
    fn options() -> OpenOptions {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        options
    }

    fn locked(path: &Path, file: File) -> Result<Self, Failure> {
        if let Err(TryLockError::WouldBlock) = file.try_lock() {
            return Err(Failure::Fatal(
                "Another mux is sending this file to the same place. Wait for it to end, or \
                 stop it."
                    .into(),
            ));
        }
        // Where files cannot be locked, nothing is lost by going on.
        Ok(Self {
            path: path.to_owned(),
            file,
        })
    }

    /// Drops what comes after the first `good` bytes. The next line goes
    /// there.
    fn cut(&mut self, good: u64) -> Result<(), Failure> {
        let cut = self.file.set_len(good);
        cut.and_then(|()| self.file.seek(SeekFrom::Start(good)))
            .map(drop)
            .map_err(|e| unsaved(&e))
    }

    /// Writes a line more.
    pub(super) fn add(&mut self, line: &Line) -> Result<(), Failure> {
        let text = serde_json::to_string(line).map_err(|e| unsaved(&e.into()))?;
        let text = format!("{text}\n");
        self.file
            .write_all(text.as_bytes())
            .map_err(|e| unsaved(&e))
    }

    /// Removes the lines. What they say is of no use any more.
    pub(super) fn remove(self) -> Result<(), Failure> {
        let Self { path, file } = self;
        drop(file);
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(unsaved(&e)),
            _ => Ok(()),
        }
    }
}

impl Line {
    pub(super) fn note(at: u64, bytes: &[u8]) -> Self {
        Self::Note(at, model::hex::encode(bytes))
    }
}

/// What the lines in `text` say, and how many of its bytes are lines that
/// can be read.
fn read(text: &[u8]) -> (Earlier, u64) {
    let (mut earlier, mut good) = (Earlier::default(), 0);
    for line in text.split_inclusive(|&byte| byte == b'\n') {
        let whole = line.ends_with(b"\n");
        let Some(said) = serde_json::from_slice(line).ok().filter(|_| whole) else {
            break;
        };
        match said {
            Line::Upload(upload) => earlier.upload = Some(upload),
            Line::Part(number, Some(tag)) => {
                earlier.parts.insert(number, tag);
            }
            Line::Part(number, None) => {
                earlier.parts.remove(&number);
            }
            Line::Note(at, bytes) => {
                let Some(bytes) = model::hex::decode(&bytes) else {
                    break;
                };
                let end = at.saturating_add(bytes.len() as u64);
                let (Ok(from), Ok(to)) = (usize::try_from(at), usize::try_from(end)) else {
                    break;
                };
                if end > MOST_NOTES {
                    break;
                }
                if earlier.notes.len() < to {
                    earlier.notes.resize(to, 0);
                }
                earlier.notes[from..to].copy_from_slice(&bytes);
            }
        }
        good += line.len() as u64;
    }
    (earlier, good)
}

fn unsaved(error: &std::io::Error) -> Failure {
    Failure::Fatal(format!(
        "Cannot save upload progress. Check MUX_STAGING and free space: {error}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload() -> Upload {
        Upload {
            id: "an id".into(),
            each: 8,
            kept: Some("12.5".into()),
        }
    }

    #[test]
    fn what_is_written_down_is_read_again() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Record::path(&tmp.path().join("in/staging"), "http://a", "s3://a/b");
        assert!(Record::open(&path).unwrap().is_none());
        let mut record = Record::create(&path).unwrap();
        for line in [
            Line::note(2, b"cd"),
            Line::Upload(upload()),
            Line::Part(1, Some("one".into())),
            Line::Part(0, Some("zero".into())),
            Line::note(0, b"ab"),
            Line::Part(1, None),
        ] {
            record.add(&line).unwrap();
        }
        // Nobody else gets at it meanwhile.
        assert!(matches!(Record::open(&path), Err(Failure::Fatal(_))));
        drop(record);

        let (mut record, earlier) = Record::open(&path).unwrap().unwrap();
        let expected = Earlier {
            upload: Some(upload()),
            parts: BTreeMap::from([(0, "zero".into())]),
            notes: b"abcd".to_vec(),
        };
        assert_eq!(earlier, expected);
        // What is written from now on follows what was there.
        record.add(&Line::Part(0, None)).unwrap();
        drop(record);
        let (record, earlier) = Record::open(&path).unwrap().unwrap();
        assert_eq!((earlier.parts.len(), earlier.notes.len()), (0, 4));
        record.remove().unwrap();
        assert!(!path.exists());
    }

    /// A line that was cut short, and one that is no line, end what is
    /// believed, and the next line goes where they were.
    #[test]
    fn a_damaged_line_ends_what_is_believed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("lines");
        let part = |tag: &str| Line::Part(0, Some(tag.into()));
        for damage in [
            "{\"part\":[0,\"tw",
            "{\"part\":[0,\"two\"]}",
            "nonsense\n{\"part\":[0,\"two\"]}\n",
            "{\"note\":[0,\"0\"]}\n",
            "{\"note\":[18446744073709551615,\"00\"]}\n",
        ] {
            let mut record = Record::create(&path).unwrap();
            record.add(&part("one")).unwrap();
            drop(record);
            let mut text = std::fs::read_to_string(&path).unwrap();
            text.push_str(damage);
            std::fs::write(&path, text).unwrap();

            let (mut record, earlier) = Record::open(&path).unwrap().unwrap();
            assert_eq!(earlier.parts[&0], "one", "{damage}");
            record.add(&part("three")).unwrap();
            drop(record);
            let (_, earlier) = Record::open(&path).unwrap().unwrap();
            assert_eq!(earlier.parts[&0], "three", "{damage}");
        }
    }
}
