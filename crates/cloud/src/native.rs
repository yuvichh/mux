//! What a drive with folders of its own does, whichever drive it is.
//!
//! Each drive is spoken to in one file, which says how these few things are
//! done there. What they are done for is the same for all, and is here:
//! what is replaced or removed is still what was seen, and a folder goes
//! only when nothing is in it.

use crate::objects::DriveBody;
use crate::reach::Said;
use crate::share::Shared;
use crate::upload::Upload;
use model::artifact::{FileDigest, Timestamp};
use model::place::{Arrived, Failure, Pending, Precision, Reader, Room};
use reqwest::{Response, StatusCode, header};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

/// One file or folder in a drive, as it was seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) folder: bool,
    /// None for a folder, and for a document that has no bytes to copy.
    pub(crate) size: Option<u64>,
    pub(crate) modified: Option<Timestamp>,
    /// What tells this version from another.
    pub(crate) version: Option<String>,
    /// The digest of its bytes, if the drive gives one.
    pub(crate) digest: Option<FileDigest>,
}

impl Item {
    /// The top of a drive, which has no name and nothing recorded of it.
    pub(crate) fn top(id: String) -> Self {
        Self {
            id,
            name: String::new(),
            folder: true,
            size: None,
            modified: None,
            version: None,
            digest: None,
        }
    }
}

/// A drive, by the paths of what is in it. A path has no `/` at either
/// end, and the empty one is the top of the drive.
pub(crate) trait Native: std::fmt::Debug + Send + Sync {
    /// What places in it are written with.
    fn scheme(&self) -> &'static str;

    /// How finely it keeps the time of a file.
    fn precision(&self) -> Precision;

    /// Something that is the same for one account and no other.
    fn account(&self) -> Pending<'_, String>;

    /// How much room the drive has for this account.
    fn room(&self) -> Pending<'_, Room>;

    /// What is at `key`, if anything is.
    fn stat<'a>(&'a self, key: &'a str) -> Pending<'a, Option<Item>>;

    /// What is in `folder`, which is at `key`.
    fn children<'a>(&'a self, folder: &'a Item, key: &'a str) -> Pending<'a, Vec<Item>>;

    /// Makes the folder `key` and those it is in. They may be there.
    fn mkdir<'a>(&'a self, key: &'a str) -> Pending<'a, ()>;

    /// Asks for some of the bytes of a file, and fails if it is no longer
    /// the version `item`. At least one byte is asked for.
    fn read<'a>(&'a self, item: &'a Item, range: Range<u64>) -> Pending<'a, Response>;

    /// Sends a file to a folder that is there: a new one, or a new version
    /// of `old` and of nothing else.
    fn put<'a>(&'a self, upload: Upload<'a>, old: Option<&'a Item>) -> Pending<'a, ()>;

    /// Gives a file another time, if the drive can.
    fn set_time<'a>(&'a self, item: &'a Item, at: Timestamp) -> Pending<'a, ()>;

    /// Copies a file to a path with nothing at it, in a folder that is
    /// there.
    fn copy<'a>(&'a self, item: &'a Item, from: &'a str, to: &'a str) -> Pending<'a, ()>;

    /// Moves what is at `from` to a path with nothing at it, in a folder
    /// that is there.
    fn rename<'a>(&'a self, item: &'a Item, from: &'a str, to: &'a str) -> Pending<'a, ()>;

    /// Makes an address at which anyone reads the item, or gives the one
    /// there is. It ends at `until`, if that is said and the drive can.
    fn share<'a>(
        &'a self,
        item: &'a Item,
        key: &'a str,
        until: Option<&'a str>,
    ) -> Pending<'a, Shared>;

    /// Takes back every such address of the item. False if there was none.
    fn unshare<'a>(&'a self, item: &'a Item, key: &'a str) -> Pending<'a, bool>;

    /// Removes a file that is still this version, or an empty folder. A
    /// drive that can remove for good does it if `keep` is not said.
    fn delete<'a>(&'a self, item: &'a Item, key: &'a str, keep: bool) -> Pending<'a, ()>;
}

/// The drive that places written `scheme` are in, if they are in one, with
/// what `said` says of it. Nothing is asked of it yet.
pub(crate) fn reach(scheme: &str, said: &Said<'_>) -> Result<Option<Arc<dyn Native>>, Failure> {
    Ok(Some(match scheme {
        "gdrive" => Arc::new(crate::drive::Drive::new(said)?),
        "dropbox" => Arc::new(crate::dropbox::Dropbox::new(said)?),
        "onedrive" => Arc::new(crate::onedrive::OneDrive::new(said)?),
        _ => return Ok(None),
    }))
}

/// The folder a path is in, and its name there.
pub(crate) fn split(key: &str) -> (&str, &str) {
    key.rsplit_once('/').unwrap_or(("", key))
}

impl dyn Native {
    pub(crate) fn named(&self, key: &str) -> String {
        format!("{}://{key}", self.scheme())
    }

    pub(crate) fn absent(&self, key: &str) -> Failure {
        Failure::Absent(format!("Nothing is at {}.", self.named(key)))
    }

    /// The file at `key`, or nothing. Anything else there is a failure.
    pub(crate) async fn file(&self, key: &str) -> Result<Option<Item>, Failure> {
        let Some(item) = self.stat(key).await? else {
            return Ok(None);
        };
        same_name(self.scheme(), key, &item)?;
        if item.size.is_none() {
            return Err(Failure::Fatal(format!(
                "{} is a folder, or a document that is not a binary file. Choose another path.",
                self.named(key)
            )));
        }
        Ok(Some(item))
    }

    pub(crate) async fn rmdir(&self, key: &str) -> Result<(), Failure> {
        let item = self.stat(key).await?.ok_or_else(|| self.absent(key))?;
        if !item.folder {
            return Err(Failure::Fatal(format!(
                "{} is not a folder. Use `mux rm` to remove a file.",
                self.named(key)
            )));
        }
        if !self.children(&item, key).await?.is_empty() {
            return Err(Failure::Fatal(format!(
                "{} is not empty. Use `mux rm -r` to remove a folder and its contents.",
                self.named(key)
            )));
        }
        // What lay in it may be in the bin, and goes when the folder does.
        self.delete(&item, key, true).await
    }

    /// Gives the file at `key` the time `at`. Makes an empty one if none is
    /// there.
    pub(crate) async fn touch(&self, key: &str, at: Timestamp) -> Result<(), Failure> {
        if let Some(item) = self.file(key).await? {
            return self.set_time(&item, at).await;
        }
        self.mkdir(split(key).0).await?;
        let empty = Upload {
            key,
            place: &self.named(key),
            folder: None,
            file: 0,
            size: 0,
            modified: Some(at),
            staging: Path::new(""),
            progress: &Arc::default(),
        };
        self.put(empty, None).await
    }

    /// Moves what is at `from` to `to`, in the place of a file that is
    /// there. With `dry_run`, only finds out whether that can be done.
    pub(crate) async fn move_to(&self, from: &str, to: &str, dry_run: bool) -> Result<(), Failure> {
        let item = self.stat(from).await?.ok_or_else(|| self.absent(from))?;
        if item.folder && model::mirror::overlap(from, to) {
            return Err(Failure::Fatal(format!(
                "Cannot move {} into itself.",
                self.named(from)
            )));
        }
        // The same thing under other letters is only renamed.
        let there = self.stat(to).await?.filter(|there| there.id != item.id);
        if let Some(there) = &there {
            same_name(self.scheme(), to, there)?;
            if there.folder || item.folder {
                return Err(Failure::Fatal(format!(
                    "{} already exists and cannot be replaced by a folder move.",
                    self.named(to)
                )));
            }
        }
        if dry_run {
            return Ok(());
        }
        self.mkdir(split(to).0).await?;
        if let Some(there) = there {
            self.delete(&there, to, true).await?;
        }
        self.rename(&item, from, to).await
    }

    /// The bytes of `range` of a file, which is written as `place`, as they
    /// arrive.
    pub(crate) async fn open(
        &self,
        item: &Item,
        range: Range<u64>,
        place: String,
    ) -> Result<DriveBody, Failure> {
        let len = range.end - range.start;
        let answer = if len == 0 {
            None
        } else {
            Some(self.read(item, range).await?)
        };
        Ok(DriveBody::of(answer, place, len))
    }

    pub(crate) async fn read_at(
        &self,
        item: &Item,
        offset: u64,
        len: u32,
        place: String,
    ) -> Result<Vec<u8>, Failure> {
        let end = offset
            .checked_add(u64::from(len))
            .ok_or_else(|| Failure::Fatal("Byte range overflow while reading a file.".into()))?;
        let mut body = self.open(item, offset..end, place).await?;
        body.read(len, &Arrived::default()).await
    }
}

/// Whether what a drive found for `key` has that name. Some take `A` and
/// `a` for one name, and a folder of this machine may hold both: the second
/// would then replace the first.
pub(crate) fn same_name(scheme: &str, key: &str, found: &Item) -> Result<(), Failure> {
    let asked = split(key).1;
    if found.name != asked && found.name.to_lowercase() == asked.to_lowercase() {
        return Err(Failure::Fatal(format!(
            "{scheme}://{key} is there as {:?}, and this drive takes both for one name. Write it \
             as it is there, or choose another name.",
            found.name
        )));
    }
    Ok(())
}

/// Whether a folder has to be made at `key`, where `there` was found.
pub(crate) fn needs_folder(scheme: &str, key: &str, there: Option<&Item>) -> Result<bool, Failure> {
    let Some(there) = there else {
        return Ok(true);
    };
    same_name(scheme, key, there)?;
    if there.folder {
        return Ok(false);
    }
    Err(no_folder(scheme, key))
}

pub(crate) fn no_folder(scheme: &str, key: &str) -> Failure {
    Failure::Fatal(format!(
        "{scheme}://{key} must be a folder, and a file is there or above it. Choose another path."
    ))
}

/// The header that asks for the bytes of `range`, which is not empty.
pub(crate) fn range_header(range: &Range<u64>) -> String {
    format!("bytes={}-{}", range.start, range.end.saturating_sub(1))
}

/// Holds an answer with some bytes of a file of `size` to those that were
/// asked for.
pub(crate) fn part_of(
    answer: Response,
    size: u64,
    range: &Range<u64>,
    name: &str,
) -> Result<Response, Failure> {
    let said = answer.headers().get(header::CONTENT_RANGE);
    let said = said.and_then(|value| value.to_str().ok());
    let right = said == Some(&format!("bytes {}-{}/{size}", range.start, range.end - 1));
    if match answer.status() {
        StatusCode::PARTIAL_CONTENT => right,
        status => status == StatusCode::OK && *range == (0..size),
    } {
        return Ok(answer);
    }
    Err(Failure::Corrupt(format!(
        "{name} sent another part of the file than was asked for."
    )))
}

/// A time as these services read one, to the second.
pub(crate) fn written_time(at: Timestamp) -> Option<String> {
    let at = opendal::raw::Timestamp::new(at.seconds, 0).ok()?;
    Some(at.to_string())
}

/// What a status that is not a success means. `why` is what to do when
/// access is refused.
pub(crate) fn refused(status: StatusCode, place: &str, name: &str, why: &str) -> Failure {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Failure::Fatal(format!(
            "{name} refused access to {place} ({status}). {why}"
        )),
        s if s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS => Failure::Unreachable(
            format!("{name} answered {status} for {place}. Run the command again to carry on."),
        ),
        _ => Failure::Fatal(format!(
            "{name} answered {status} for {place}. Check the path and the space that is left."
        )),
    }
}
