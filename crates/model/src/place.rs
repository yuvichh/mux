//! Places data is read from and written to.
//!
//! A backend is a thin adapter between one kind of place and these two
//! traits. It moves bytes. Deciding which bytes to move, checking them and
//! deciding when a file is whole are done once, by the engine, for every
//! place.
//!
//! Reading is asynchronous: bytes are fetched from many sources at once,
//! and a fetch that is no longer wanted is dropped. Writing is not: a write
//! that has begun is always finished, so it is a plain call.
//!
//! A place is opened for one tree: the entries of one artifact. A file is
//! named by its position among those entries.

use crate::artifact::{
    Bitfield, DigestKind, Entry, EntryMetadata, FileDigest, Hash, Timestamp, Tree,
};
use crate::room;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicUsize, Ordering};
use thiserror::Error;

/// How an operation on a place failed, by what can be done about it.
///
/// The text is for a person. The kind is for the engine, which is why a
/// backend sorts its own errors into these five and the engine never has to
/// know what a socket or a disk is.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Failure {
    /// The place could not be reached, or the connection broke. Trying
    /// again later may work.
    #[error("{0}")]
    Unreachable(String),

    /// The place does not hold what was asked for.
    #[error("{0}")]
    Absent(String),

    /// The place answered with something it must not. It is not used again.
    #[error("{0}")]
    Corrupt(String),

    /// What is being read is no longer what it was when the transfer
    /// began. No part of it can be trusted to go with the rest, so the
    /// transfer ends and what it has written so far is thrown away.
    #[error("{0}")]
    Changed(String),

    /// Trying again gains nothing: the disk is full, or access is refused.
    #[error("{0}")]
    Fatal(String),
}

/// A result that is still on its way. Reading returns one, so that many
/// reads can be waited for at once and any of them given up.
pub type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T, Failure>> + Send + 'a>>;

/// Gives the digest a chunk must have for a place to count it as held, or
/// `None` when no digest is known for that chunk, which is then not held.
pub type Expected<'a> = dyn Fn(u64) -> Option<Hash> + Sync + 'a;

/// What a place can do, so that the engine knows how it may be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// Any range of a file can be reached, in any order. Without this a
    /// file is one stream from its first byte to its last.
    pub random_access: bool,
    /// Every request travels on one connection, so one more request costs
    /// nothing but its bytes. The engine then keeps as many in flight as
    /// the route has room for ([`crate::pace`]), where otherwise it keeps
    /// to a set number. It means nothing without `random_access`.
    pub multiplexed: bool,
    /// The bytes are on this machine, and no connection carries them when
    /// they are read.
    pub near: bool,
}

/// What is known about a file before any of it has been read, when the
/// digests of its chunks are not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Foreknown {
    /// What the source gives to tell one version of the file from another:
    /// bytes that change when the file does. Empty if it gives nothing, and
    /// then a transfer that is interrupted starts the file again.
    pub validator: Vec<u8>,
    /// The digest of the whole file, if the source or the user gave one.
    /// The file is committed only if its bytes have it.
    pub digest: Option<FileDigest>,
    /// A digest the file may have: see [`Said::Hint`]. A copy is not
    /// checked against it.
    pub hint: Option<FileDigest>,
}

impl Foreknown {
    /// What the source says of the bytes.
    pub fn said(&self) -> Said {
        match (self.digest, self.hint) {
            (Some(digest), _) => Said::Digest(digest),
            (None, Some(hint)) => Said::Hint(hint),
            (None, None) => Said::Nothing,
        }
    }
}

/// What a place says of the bytes of a file without their being read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Said {
    /// Nothing.
    #[default]
    Nothing,
    /// The digest they have.
    Digest(FileDigest),
    /// A digest they may have. The place gives something that is the digest
    /// of the bytes of most files and something else for others, and does
    /// not say which. If other bytes have this digest, they are the same.
    /// If they do not, that says nothing.
    Hint(FileDigest),
}

/// What a source holds, as far as it can say without being read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    /// The name of the root.
    pub name: String,
    /// Every entry with what is recorded about it, in order, the root
    /// first.
    pub entries: Vec<(Entry, EntryMetadata)>,
    /// What is known beforehand of each entry.
    pub known: Vec<Foreknown>,
}

impl Description {
    /// What a place that holds `tree` says of it, when it knows nothing
    /// beforehand about any file.
    pub fn of(tree: &Tree) -> Self {
        let entries = tree.entries().iter().enumerate();
        Self {
            name: tree.name().into(),
            entries: entries
                .filter_map(|(entry, described)| Some((described.clone(), tree.metadata(entry)?)))
                .collect(),
            known: tree
                .entries()
                .iter()
                .map(|_| Foreknown::default())
                .collect(),
        }
    }
}

/// A place data can be read from.
pub trait Source: fmt::Debug + Send + Sync {
    /// Native ACLs for the selected entries.
    fn acls(&self) -> Option<&crate::artifact::Acls> {
        None
    }

    /// Ownership of regular files and directories, if selected.
    fn owners(&self) -> Option<&crate::artifact::Owners> {
        None
    }

    /// The selected user attributes, when requested.
    fn attributes(&self) -> Option<&crate::artifact::Attributes> {
        None
    }

    /// Regular files that are additional names for earlier entries.
    fn hard_links(&self) -> &[crate::artifact::HardLink] {
        &[]
    }

    /// What reading from this place allows.
    fn capabilities(&self) -> Capabilities;

    /// Says what is here.
    fn describe(&self) -> Pending<'_, Description>;

    /// Has the place work out the digest of `file` where the file is. `None`
    /// from a place that cannot, or where reading the file takes no longer.
    /// Whoever wants it then reads the file.
    fn digest(&self, _file: usize, _kind: DigestKind) -> Pending<'_, Option<FileDigest>> {
        Box::pin(core::future::ready(Ok(None)))
    }

    /// Opens `file` to be read in order: the `len` bytes from `offset`,
    /// which lie within the file.
    ///
    /// This is how many chunks are fetched: one after another from one
    /// reader, which for a web server is one request and not one for each
    /// chunk. The request is for those bytes and no more, so that it ends
    /// by itself when they have been read. Nothing past them is read from
    /// the reader. A place without [`Capabilities::random_access`] may have
    /// to read and discard everything before `offset` to get there.
    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>>;

    /// Reads `len` bytes of `file`, starting at `offset`.
    ///
    /// The whole range is returned or the read fails: a place never
    /// answers with fewer bytes than were asked for.
    fn read(&self, file: usize, offset: u64, len: u32) -> Pending<'_, Vec<u8>> {
        Box::pin(async move {
            let arrived = Arrived::default();
            let reader = self.open(file, offset, u64::from(len)).await;
            reader?.read(len, &arrived).await
        })
    }
}

/// Bytes of one file, read in order from where it was opened to where it
/// was opened to.
pub trait Reader: fmt::Debug + Send {
    /// Reads the next `len` bytes: all of them, or the read fails. Bytes
    /// are added to `arrived` as they come.
    fn read<'a>(&'a mut self, len: u32, arrived: &'a Arrived) -> Pending<'a, Vec<u8>>;
}

/// Counts the bytes of one request as they arrive.
///
/// Whoever waits for the request reads the count, to tell an answer that
/// is slow from one that is not coming. A place that cannot say until the
/// whole answer is there adds nothing, and is then given only as long as
/// an answer with no sign of life is given.
#[derive(Debug, Default)]
pub struct Arrived(AtomicUsize);

impl Arrived {
    /// Counts `bytes` more.
    pub fn add(&self, bytes: usize) {
        self.0.fetch_add(bytes, Ordering::Relaxed);
    }

    /// How many bytes have arrived so far.
    pub fn so_far(&self) -> u64 {
        self.0.load(Ordering::Relaxed) as u64
    }
}

/// What a place found as it was made ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Begun {
    /// The chunks the place holds, and has checked.
    pub held: Bitfield,
    /// The files that were given their final names as the place was made
    /// ready, by their position among the entries of the tree: those that
    /// are whole with what it holds, and did not have their names yet. A
    /// file with no bytes is one, the first time. So is a file that an
    /// earlier transfer stopped just short of naming.
    pub named: Vec<usize>,
    /// Whether [`Sink::search`] could recover a missing chunk from an older file.
    pub older: bool,
}

/// What a place did with a file that was committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Naming {
    /// The file has its final name.
    Named,
    /// The file is whole, and keeps the name it was written under until
    /// the place is settled.
    HeldBack,
}

/// Resolution at which a destination keeps modification times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    /// Whole seconds (local sync and SFTP).
    Seconds,
    /// Milliseconds (Google Drive).
    Milliseconds,
    /// Nanoseconds (object-store user metadata).
    Nanoseconds,
}

/// What already sits at a destination file path before a copy writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Existing {
    /// Byte length of the existing regular file.
    pub size: u64,
    /// When the existing file was last modified, if known.
    pub modified: Option<Timestamp>,
    /// What the destination says of its bytes without reading them.
    pub said: Said,
    /// Precision of modification times kept by this destination.
    pub precision: Precision,
}

/// A place data can be written to.
///
/// A file being written is kept apart from the file under its final name
/// until it is committed, so the final name never holds a file with holes.
///
/// These calls do their work before they return, and may wait on a disk or
/// a network to do it. The engine makes each one on a thread that is
/// allowed to wait, and never stops one halfway: a file it has counted as
/// whole is always committed.
pub trait Sink: fmt::Debug + Send + Sync {
    /// Paths whose access control lists could not be applied.
    fn skipped_acls(&self) -> usize {
        0
    }

    /// Entries whose requested ownership could not be restored.
    fn skipped_owners(&self) -> usize {
        0
    }

    /// Whether this destination can name the same file more than once.
    fn links_files(&self) -> bool {
        false
    }

    /// Give a completed file another name after all ordinary commits settle.
    ///
    /// # Errors
    ///
    /// Refuses unsupported links or an unsafe destination.
    fn link_file(&self, _alias: usize, _target: usize) -> Result<(), Failure> {
        Err(Failure::Fatal(
            "Choose a local folder to preserve hard links.".into(),
        ))
    }

    /// What writing to this place allows.
    fn capabilities(&self) -> Capabilities;

    /// Makes the place ready for the tree, and says which chunks it already
    /// holds. A chunk is reported only if the place has checked that its
    /// bytes have the digest `expected` gives for it, so whatever an earlier
    /// transfer left behind is kept if it is right and fetched again if it
    /// is not. `examined` is called with the size of each chunk looked at.
    ///
    /// # Errors
    ///
    /// Returns a failure if the place cannot be made ready.
    fn begin(
        &self,
        expected: &Expected<'_>,
        examined: &(dyn Fn(u64) + Sync),
    ) -> Result<Begun, Failure>;

    /// Reuses missing chunks found at other offsets in older files. Only
    /// bytes matching `expected` can be kept. Updates the verified chunks
    /// and newly committed files in `begun` before the transfer starts.
    ///
    /// # Errors
    ///
    /// Returns a failure if the place cannot read or store the bytes.
    fn search(
        &self,
        _begun: &mut Begun,
        _expected: &Expected<'_>,
        _hints: &crate::search::ChunkHints,
        _examined: &(dyn Fn(u64) + Sync),
    ) -> Result<(), Failure> {
        Ok(())
    }

    /// Says that [`Sink::read_back`] is going to be asked for every byte of
    /// `file` before it is committed. It is called before anything else is
    /// asked of the file. A place that does not hold on to what it was
    /// given then has to.
    fn will_read_back(&self, _file: usize) {}

    /// Writes `data` into `file` at `offset`. Nothing of it is visible
    /// under the file's final name until the file is committed.
    ///
    /// # Errors
    ///
    /// Returns a failure if the bytes cannot be written.
    fn write(&self, file: usize, offset: u64, data: &[u8]) -> Result<(), Failure>;

    /// Reads back `len` bytes that were written to `file` at `offset` and
    /// are not committed yet. The engine does this to check a whole file
    /// before it commits it.
    ///
    /// # Errors
    ///
    /// Returns a failure if the range was not written or cannot be read.
    fn read_back(&self, file: usize, offset: u64, len: u32) -> Result<Vec<u8>, Failure>;

    /// Returns the notes kept beside what is being written to `file`: bytes
    /// that mean something only to the engine, which uses them to carry on
    /// with a transfer that was interrupted. Empty if there are none.
    ///
    /// No more than `limit` bytes are returned, from the start. Notes can
    /// be read before [`Sink::begin`]. They last until the file is
    /// committed or aborted.
    ///
    /// # Errors
    ///
    /// Returns a failure if there are notes and they cannot be read.
    fn notes(&self, file: usize, limit: usize) -> Result<Vec<u8>, Failure>;

    /// Writes `data` into the notes of `file` at `offset`. It is called
    /// after [`Sink::begin`].
    ///
    /// # Errors
    ///
    /// Returns a failure if the notes cannot be written.
    fn note(&self, file: usize, offset: u64, data: &[u8]) -> Result<(), Failure>;

    /// Says that every byte of `file` has been written, so that it can be
    /// given its final name. A file is named in one step, and only once
    /// its bytes will last through a power cut.
    ///
    /// A place may name the file here. Making bytes last is what costs,
    /// and many files can be made to last together for what one costs
    /// alone: a place where that is so holds the file back, under the name
    /// it was written under, until [`Sink::settle`]. It says which it did.
    ///
    /// # Errors
    ///
    /// Returns a failure if the file cannot be made ready or named.
    fn commit(&self, file: usize) -> Result<Naming, Failure>;

    /// How many small files it pays to write at one time. A place that is
    /// far away takes each with a request of its own, and it is by having
    /// many of them in the air together that a tree of them is quick.
    fn small_files_at_once(&self) -> usize {
        1
    }

    /// How many chunks of `file` that follow one another, counted from its
    /// first, are passed on together. A place that does so can pass them on
    /// sooner if they arrive in order.
    fn together(&self, _file: usize) -> u64 {
        1
    }

    /// Bytes processed while verifying or uploading a staged file. This
    /// counter lets the engine notice progress during a long commit. It
    /// must be readable without waiting for the commit to finish.
    fn commit_progress(&self) -> u64 {
        0
    }

    /// Makes every file that was committed and held back last, all of them
    /// together, and then gives each its final name. Returns the files it
    /// named, in the order they were committed. It can be called from
    /// several threads at once, and with nothing held back it does nothing.
    ///
    /// # Errors
    ///
    /// Returns a failure if the files cannot be made to last or be named.
    /// Those that were not named keep the names they were written under.
    fn settle(&self) -> Result<Vec<usize>, Failure>;

    /// Throws away what has been written to `file` and has not been given
    /// its final name. Whatever has its final name is left as it is.
    ///
    /// # Errors
    ///
    /// Returns a failure if something is there and cannot be removed.
    fn abort(&self, file: usize) -> Result<(), Failure>;

    /// Says whether what is committed for `file` can be taken for the file
    /// without reading it: it has the size the tree gives, and was last
    /// changed at the time the tree records. A place that cannot tell, or
    /// a tree that records no time, says no.
    ///
    /// This is how a transfer with no digests leaves alone a file that is
    /// already there: see [`Sink::keep`]. It is weaker than a digest, and
    /// is used only where there is none.
    ///
    /// # Errors
    ///
    /// Returns a failure if the place cannot be looked at.
    fn is_current(&self, file: usize) -> Result<bool, Failure>;

    /// Metadata of an existing regular file at `file`, if one is already
    /// committed there. Used for comparison modes such as `--size-only`,
    /// `--update`, `--ignore-existing` and `--checksum`.
    ///
    /// # Errors
    ///
    /// Returns a failure if the place cannot be inspected.
    fn existing(&self, file: usize) -> Result<Option<Existing>, Failure> {
        let _ = file;
        Ok(None)
    }

    /// Has the place work out the digest of a file that is already committed
    /// at `file`, as [`Source::digest`] does. `None` if it is to be read.
    fn digest_existing(&self, _file: usize, _kind: DigestKind) -> Pending<'_, Option<FileDigest>> {
        Box::pin(core::future::ready(Ok(None)))
    }

    /// Read `len` bytes starting at `offset` from an already-committed file at
    /// `file` (as reported by [`Sink::existing`]). Used by the engine when
    /// comparing by checksum so backends never implement hashing of their own.
    ///
    /// # Errors
    ///
    /// Returns a failure if the existing file cannot be read.
    fn read_existing(&self, file: usize, offset: u64, len: u32) -> Result<Vec<u8>, Failure> {
        let _ = (file, offset, len);
        Err(Failure::Fatal(
            "this destination cannot be read back for --checksum".into(),
        ))
    }

    /// Takes what is committed for `file` as the file, as it is and without
    /// reading it. It is asked only of a file that [`Sink::is_current`] has
    /// said yes to, in a transfer with no digests, and before
    /// [`Sink::begin`]. Whatever an earlier try at the file left beside it
    /// is thrown away, and `begin` finds nothing of the file to look at.
    ///
    /// The chunks of such a file are not among those `begin` reports: those
    /// are the ones the place has checked. They count as held on the
    /// strength of this call, which is the engine's to make.
    ///
    /// # Errors
    ///
    /// Returns a failure if what was left beside the file cannot be
    /// thrown away.
    fn keep(&self, file: usize) -> Result<(), Failure>;

    /// Finishes the tree once every file is committed, and makes the names
    /// that were given last through a power cut. A file that is still held
    /// back is settled first.
    ///
    /// # Errors
    ///
    /// Returns a failure if the tree cannot be finished.
    fn finish(&self) -> Result<(), Failure>;
}

/// Tells one supplier from another within a transfer: a node id for a
/// machine, a digest of its address for a web server.
pub type SupplierId = [u8; 32];

/// Something that can supply the chunks of one artifact: another machine, a
/// web server, a folder.
///
/// The engine decides which chunk to ask each supplier for, checks what
/// comes back, and stops using a supplier that sends anything wrong. A
/// supplier fetches bytes and nothing more.
pub trait Supplier: fmt::Debug + Send + Sync {
    /// What tells this supplier from every other.
    fn id(&self) -> SupplierId;

    /// Reaches the supplier. Nothing is asked of it before this, and
    /// dropping what is returned lets go of it.
    fn open(&self) -> Pending<'_, Arc<dyn Supply>>;
}

/// A supplier that has been reached.
pub trait Supply: fmt::Debug + Send + Sync {
    /// Says which chunks the supplier holds now and which other suppliers
    /// it knows of. It is asked again from time to time, because a supplier
    /// that is itself still fetching gains chunks.
    fn status(&self) -> Pending<'_, Status>;

    /// Fetches chunk `index`. The failure is [`Failure::Absent`] if the
    /// supplier turns out not to hold it. Bytes are added to `arrived` as
    /// they come.
    ///
    /// `following` is how many of the chunks after it the asker means to
    /// ask for next, in order. A supplier that answers a run of chunks from
    /// one request, as a web server does, asks for this chunk and those
    /// and no more, so that the answer ends where the reading does.
    fn chunk<'a>(
        &'a self,
        index: u64,
        following: u64,
        arrived: &'a Arrived,
    ) -> Pending<'a, Vec<u8>>;

    /// Says that chunk `index` will not be asked for by whoever fetched the
    /// chunk before it, though it said it would. A supplier that kept a
    /// request open to read on from closes it now: left open, it would go
    /// on being sent what nobody reads.
    fn leave(&self, index: u64);

    /// What fetching from this supplier allows. One without
    /// [`Capabilities::random_access`] is asked for one chunk at a time,
    /// from the first that is missing onwards.
    fn capabilities(&self) -> Capabilities;
}

/// What a supplier says about itself.
#[derive(Debug)]
pub struct Status {
    /// The chunks it holds.
    pub held: Bitfield,
    /// Other suppliers of the same artifact that it knows of.
    pub others: Vec<Arc<dyn Supplier>>,
}

/// Something that happened in a transfer. The engine reports each one as it
/// happens, to whoever wants to show or record it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// What there is to copy is known: the sources have said what they
    /// hold.
    Planned {
        /// The bytes of every file.
        bytes: u64,
        /// The number of files.
        files: u64,
    },
    /// Bytes that were already at the destination have been looked at, to
    /// find out which of them can be kept.
    Examined {
        /// How many.
        bytes: u64,
    },
    /// What was already at the destination has been looked through, and
    /// this much of it is kept: it will not be fetched.
    Kept {
        /// How many bytes.
        bytes: u64,
    },
    /// A supplier was reached and is in use.
    Opened {
        /// The supplier.
        supplier: SupplierId,
    },
    /// A supplier is no longer in use.
    Closed {
        /// The supplier.
        supplier: SupplierId,
    },
    /// A chunk arrived, was checked and is stored.
    Stored {
        /// Where it came from.
        supplier: SupplierId,
        /// Its size.
        bytes: u64,
    },
    /// A file is whole and has its final name.
    Committed {
        /// Its position among the entries of the tree.
        file: usize,
    },
}

/// Called with each event of a transfer.
pub type Observer = Arc<dyn Fn(Event) + Send + Sync>;

/// How far the bytes of a finished transfer were checked. A transfer is
/// never reported as more than was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verification {
    /// The digest of every chunk was known before the transfer began, and
    /// every chunk was compared with it before it was kept.
    Verified,
    /// No digest was known. The size and the server's validator stayed the
    /// same throughout, and the digest was computed and reported.
    Consistent,
}
/// How much room a place has, in bytes. `None` is what it does not say, or
/// has no limit for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Room {
    /// How much there is, used or not.
    pub total: Option<u64>,
    /// How much is used.
    pub used: Option<u64>,
    /// How much more may be written.
    pub free: Option<u64>,
}

impl Room {
    /// What a file system says that has `all` blocks of `size` bytes, of
    /// which `left` are not used and this user may use `ours`. A number that
    /// is too large is not said.
    pub fn of_blocks(size: u64, all: u64, left: u64, ours: u64) -> Self {
        Self {
            total: room::times(all, size),
            used: if left > all {
                None
            } else {
                room::times(all - left, size)
            },
            free: room::times(ours, size),
        }
    }

    /// The same, with the one number that is missing if there is only one.
    #[must_use]
    pub fn complete(self) -> Self {
        Self {
            total: match self.total {
                Some(total) => Some(total),
                None => room::sum(self.used, self.free),
            },
            used: match self.used {
                Some(used) => Some(used),
                None => room::rest(self.total, self.free),
            },
            free: match self.free {
                Some(free) => Some(free),
                None => room::rest(self.total, self.used),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(total: Option<u64>, used: Option<u64>, free: Option<u64>) -> Room {
        Room { total, used, free }
    }

    #[test]
    fn blocks_are_counted_in_bytes() {
        // Some of what is left is kept for the system.
        let said = Room::of_blocks(4096, 100, 40, 30);
        assert_eq!(said, room(Some(409_600), Some(245_760), Some(122_880)));
        // As a folder that is made up on the way says it.
        assert_eq!(Room::of_blocks(0, 0, 0, 0), room(Some(0), Some(0), Some(0)));
        let too_many = Room::of_blocks(4096, u64::MAX, u64::MAX - 1, 0);
        assert_eq!(too_many, room(None, Some(4096), Some(0)));
        assert_eq!(Room::of_blocks(1, 1, 2, 2).used, None);
    }

    #[test]
    fn the_third_number_is_worked_out_from_two() {
        let whole = room(Some(10), Some(7), Some(3));
        assert_eq!(room(None, Some(7), Some(3)).complete(), whole);
        assert_eq!(room(Some(10), None, Some(3)).complete(), whole);
        assert_eq!(room(Some(10), Some(7), None).complete(), whole);
        // What is said stays, though some may be kept for the system.
        let less = room(Some(10), Some(7), Some(1));
        assert_eq!(less.complete(), less);
        let over = room(Some(10), Some(12), None).complete();
        assert_eq!(over.free, Some(0));
        // One number says nothing of the others, and some are too large.
        for alone in [
            room(None, Some(7), None),
            room(Some(7), None, None),
            Room::default(),
            room(None, Some(u64::MAX), Some(1)),
        ] {
            assert_eq!(alone.complete(), alone);
        }
    }
}
