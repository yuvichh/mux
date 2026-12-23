use super::io;
use model::artifact::{Bitfield, Entry, EntryKind, Hash, PART_SUFFIX, Tree};
use model::assembly::Assembly;
use model::place::{
    Arrived, Begun, Capabilities, Description, Existing, Expected, Failure, Naming, Pending,
    Precision, Reader, Said, Sink, Source,
};
use model::search::{ChunkHints, Searched, Wanted};
use rayon::prelude::*;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// A tree's files in a local folder.
///
/// A file that is whole lives under its final name. A file that is still
/// being filled lives in a part file beside it, named with
/// [`PART_SUFFIX`]. It is renamed into place only once it is committed and
/// its bytes are on the disk to stay. So a file under a final name is
/// always complete, however the program stops and even if the power goes,
/// and a file that was already there is replaced in one step or left alone,
/// never changed in place.
///
/// Making bytes stay is what costs: a few milliseconds each time, whether
/// for one file or for a thousand. So a file that is committed waits under
/// its part name, and all that wait are made to stay together and then
/// named, when the folder is settled. What that takes on each system is
/// told where it is done, in `io.rs`.
///
/// Bytes can be read from either kind of file, so a node serves what it
/// holds while it is still downloading the rest.
///
/// The folder is a [`Source`] and a [`Sink`]. Reading through [`Source`]
/// runs on a thread that may block, and so needs a Tokio runtime.
#[derive(Debug, Clone)]
pub struct Folder(Arc<Inner>, Restore);

#[derive(Debug, Clone, Copy, Default)]
struct Restore {
    owner: bool,
    acls: bool,
}

#[derive(Debug)]
struct Inner {
    tree: Arc<Tree>,
    root: PathBuf,
    /// The directory itself, opened for whoever reads what is in it long
    /// after it was listed.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pinned: Option<Arc<File>>,
    /// A file is read only if it is still what was found when the folder
    /// was looked at.
    exact: bool,
    /// Stage even whole files when a sync needs to replace their metadata.
    replace: bool,
    /// Enforce independent groups even when the source has no aliases left.
    #[cfg(unix)]
    preserve_links: bool,
    /// Whether each entry has its final name. Set after the rename, so a
    /// reader that sees it finds the file there.
    in_place: Vec<AtomicBool>,
    /// The files that were found under their final names and are taken as
    /// they are, unread. See [`Sink::keep`].
    kept: Vec<AtomicBool>,
    /// The files that are committed and wait for their names.
    waiting: Mutex<Waiting>,
    /// Held while the files that wait are made to last and named, so that
    /// this is done by one thread at a time, and the tree is not finished
    /// in the middle of it.
    settling: Mutex<()>,
    /// Directories that have had a file renamed into them since they were
    /// last flushed. See [`Sink::finish`].
    unflushed: Mutex<BTreeSet<PathBuf>>,
    /// Links the tree holds that this system cannot create.
    skipped_links: AtomicUsize,
    /// Primary names and directories where the system refused ownership.
    skipped_owners: Mutex<BTreeSet<usize>>,
    skipped_acls: Mutex<BTreeSet<usize>>,
    /// The digest of a chunk of zeros, once somebody has asked for it.
    of_zeros: OnceLock<Hash>,
}

/// Files that are whole and are still under their part names.
#[derive(Debug, Default)]
struct Waiting {
    /// The entries, in the order they were committed.
    files: Vec<usize>,
    /// What a flush of them all is asked for through.
    handed_over: io::Together,
}

#[derive(Clone, Copy)]
enum Start {
    Whole,
    Resume,
    Preserve,
    Replace,
}

impl Folder {
    /// Files that are already whole, as after indexing them. Nothing is
    /// read: the caller vouches for the content.
    ///
    /// `root` is the file itself for a tree that is one file, or the
    /// directory that holds the tree.
    pub fn whole(tree: Arc<Tree>, root: PathBuf) -> Self {
        Self::over(tree, root, Start::Whole)
    }

    /// The tree inside `dir`, under its own name, to be filled in.
    /// Nothing is touched until [`Sink::begin`].
    pub fn inside(tree: Arc<Tree>, dir: &Path) -> Self {
        let root = dir.join(tree.name());
        Self::over(tree, root, Start::Resume)
    }

    /// As [`Self::inside`], also separating old hard links between files
    /// that have become independent at the source.
    pub fn preserving(tree: Arc<Tree>, dir: &Path) -> Self {
        let root = dir.join(tree.name());
        Self::over(tree, root, Start::Preserve)
    }

    /// The selected entries of a sync. Commit each selected file with the
    /// requested metadata, including one whose old bytes all verify. The old
    /// file may also have a hard link in the trash.
    pub fn replacing(tree: Arc<Tree>, dir: &Path) -> Self {
        let root = dir.join(tree.name());
        Self::over(tree, root, Start::Replace)
    }

    /// As [`Self::whole`], for files that are read long after they were
    /// found, for whoever asks. A file that has been changed since is not
    /// read, which is reported as [`Failure::Changed`]. Unless `follows`
    /// says that the tree was made by following links, no link is followed
    /// that has taken the place of a file or a folder.
    ///
    /// # Errors
    ///
    /// Returns an error if the scanned directory can no longer be opened.
    pub fn for_serving(tree: Arc<Tree>, root: PathBuf, follows: bool) -> Result<Self> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if !follows && !tree.is_file() {
            let pinned = Arc::new(pin(&root)?);
            return Ok(Self::pinned(tree, root, pinned));
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = follows;
        let mut inner = Self::inner(tree, root, Start::Whole);
        inner.exact = true;
        Ok(Self(Arc::new(inner), Restore::default()))
    }

    /// As [`Self::for_serving`] where no link is followed, for a folder that
    /// is open already: each of many listings of it would open it once more
    /// otherwise, and a program may not have that many files open.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn pinned(tree: Arc<Tree>, root: PathBuf, pinned: Arc<File>) -> Self {
        let mut inner = Self::inner(tree, root, Start::Whole);
        inner.exact = true;
        inner.pinned = Some(pinned);
        Self(Arc::new(inner), Restore::default())
    }

    fn over(tree: Arc<Tree>, root: PathBuf, start: Start) -> Self {
        Self(Arc::new(Self::inner(tree, root, start)), Restore::default())
    }

    /// Opt in at the receiving end before applying any recorded owners.
    #[must_use]
    pub fn ownership(mut self, enabled: bool) -> Self {
        self.1.owner = enabled;
        self
    }

    /// Apply native ACLs only when the receiver requested them.
    #[must_use]
    pub fn access_lists(mut self, enabled: bool) -> Self {
        self.1.acls = enabled;
        self
    }

    fn native_lists(&self) -> Option<&model::artifact::Acls> {
        self.0
            .tree
            .acls()
            .filter(|table| table.applies(self.1.acls, crate::native_acl()))
    }

    fn acl_matches(&self, file: usize, path: &Path) -> Result<bool> {
        let Some(table) = self.native_lists() else {
            return Ok(true);
        };
        Ok(crate::acl::read(path, false)?
            == *table.at(file).unwrap_or(&model::artifact::Acl::default()))
    }

    fn restore_acl(&self, entry: usize, file: &File, path: &Path) -> Result<()> {
        if let Some(table) = self.native_lists() {
            let empty = model::artifact::Acl::default();
            if let Err(e) = crate::acl::restore(file, path, table.at(entry).unwrap_or(&empty)) {
                if e.kind() != ErrorKind::Unsupported {
                    return Err(Error::new(
                        e.kind(),
                        format!(
                            "Cannot restore ACL on {} ({e}). Check permissions and filesystem ACL support.",
                            path.display()
                        ),
                    ));
                }
                if table.at(entry).is_some() {
                    lock(&self.0.skipped_acls).insert(entry);
                }
            }
        }
        Ok(())
    }

    fn owner(&self, entry: usize) -> Option<&model::artifact::Owner> {
        if !self.1.owner {
            return None;
        }
        self.0.tree.owners()?.at(entry)
    }

    fn ownership_matches(&self, entry: usize, meta: &std::fs::Metadata) -> Result<bool> {
        self.owner(entry)
            .map_or(Ok(true), |wanted| crate::owner::matches(meta, wanted))
    }

    fn restore_owner(&self, entry: usize, file: &File) -> Result<()> {
        if let Some(owner) = self.owner(entry)
            && !crate::owner::restore(file, owner)?
        {
            lock(&self.0.skipped_owners).insert(entry);
        }
        Ok(())
    }

    fn skipped_paths(&self, skipped: &Mutex<BTreeSet<usize>>) -> usize {
        let skipped = lock(skipped);
        skipped.len()
            + self
                .0
                .tree
                .hard_links()
                .iter()
                .filter(|link| skipped.contains(&(link.target as usize)))
                .count()
    }

    fn inner(tree: Arc<Tree>, root: PathBuf, start: Start) -> Inner {
        Inner {
            in_place: (0..tree.entries().len())
                .map(|_| AtomicBool::new(matches!(start, Start::Whole)))
                .collect(),
            replace: matches!(start, Start::Replace),
            #[cfg(unix)]
            preserve_links: matches!(start, Start::Preserve) || !tree.hard_links().is_empty(),
            kept: (0..tree.entries().len())
                .map(|_| AtomicBool::new(false))
                .collect(),
            waiting: Mutex::default(),
            settling: Mutex::default(),
            unflushed: Mutex::default(),
            skipped_links: AtomicUsize::new(0),
            skipped_owners: Mutex::default(),
            skipped_acls: Mutex::default(),
            of_zeros: OnceLock::new(),
            tree,
            root,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            pinned: None,
            exact: false,
        }
    }

    /// The file itself, or the directory holding the tree.
    pub fn root(&self) -> &Path {
        &self.0.root
    }

    /// How many links of the tree were left out because this system
    /// cannot create them.
    pub fn skipped_links(&self) -> usize {
        self.0.skipped_links.load(Ordering::Relaxed)
    }

    /// Makes the folder ready to be filled in, and returns the chunks that
    /// are already there and right.
    ///
    /// Its directories are created, and so are its links, which are small
    /// enough to need no download. A directory must be a real directory: a
    /// link standing where one belongs is refused, so nothing is ever
    /// written through a link to somewhere else.
    ///
    /// Whatever is already there is hashed, and a chunk is right if it has
    /// the digest `expected` gives for it. A file under its final name
    /// stays as it is if every chunk of it is right. If not, it is left
    /// untouched until its replacement is whole, and the chunks of it that
    /// are right are copied into the part file instead of being fetched. A
    /// part file keeps each chunk that is right, so an interrupted download
    /// carries on from where it stopped.
    ///
    /// `examined` is called from worker threads with the size of each chunk
    /// examined.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be read or created, if something of
    /// another kind is in the way, or if this file system treats two of the
    /// tree's names as one.
    fn prepare(&self, expected: &Expected<'_>, examined: &(dyn Fn(u64) + Sync)) -> Result<Begun> {
        let tree = &self.0.tree;
        let entries = tree.entries().len();

        // Directories first. Paths are in order, so each comes after the
        // directory that holds it.
        if let Some(dir) = self.0.root.parent() {
            std::fs::create_dir_all(dir)?;
        }
        for (entry, described) in tree.entries().iter().enumerate() {
            if described.kind == EntryKind::Directory {
                ensure_directory(&self.final_path(entry))?;
            }
        }

        let found: Vec<Found> = (0..entries)
            .into_par_iter()
            .map(|entry| self.survey(entry, expected, examined))
            .collect::<Result<_>>()?;

        let mut held = Bitfield::new(tree.chunk_count());
        for (entry, file) in found.iter().enumerate() {
            for &index in &file.valid {
                held.set(index);
            }
            self.0.in_place[entry].store(file.in_place, Ordering::Release);
        }
        self.check_distinct()?;
        #[cfg(unix)]
        if self.0.preserve_links {
            self.separate_primaries()?;
        }

        // A part file with every chunk right is a download that stopped just
        // before its rename. A file with no chunks has nothing to wait for.
        let assembly = Assembly::new(tree.layout().clone(), held.clone());
        for entry in 0..entries {
            if !self.is_in_place(entry) && assembly.is_whole(entry) {
                self.hold_back(entry)?;
            }
        }
        let named = self.name_what_waits()?;
        let mut skipped = 0;
        for (entry, described) in tree.entries().iter().enumerate() {
            if let EntryKind::Symlink { target } = &described.kind {
                skipped += usize::from(!self.place_link(entry, target)?);
            }
        }
        self.0.skipped_links.store(skipped, Ordering::Relaxed);
        let older = found.iter().any(|file| file.older);
        Ok(Begun { held, named, older })
    }

    // A previous copy may have linked two now-independent names. Both can
    // pass the size/time or digest check. Detach the second without ever
    // changing bytes through a name shared with another file or backup.
    #[cfg(unix)]
    fn separate_primaries(&self) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let tree = &self.0.tree;
        let mut seen = BTreeSet::new();
        for (file, entry) in tree.entries().iter().enumerate() {
            if !entry.is_file() || !self.is_in_place(file) || tree.primary(file) != file {
                continue;
            }
            let path = self.final_path(file);
            let meta = path.symlink_metadata()?;
            if !meta.is_file() {
                return Err(Error::other(format!(
                    "{} is not a regular file. Move it aside and retry.",
                    path.display()
                )));
            }
            if meta.nlink() > 1 && !seen.insert((meta.dev(), meta.ino())) {
                let parent = path.parent().ok_or_else(out_of_range)?;
                io::copy_independent(&path, &path)?;
                lock(&self.0.unflushed).insert(parent.to_owned());
            }
        }
        Ok(())
    }

    /// The chunks of one file that its older version turned out to hold
    /// somewhere, now copied to their places in the file being written.
    fn look_through_one(
        &self,
        file: usize,
        held: &Bitfield,
        expected: &Expected<'_>,
        hints: &ChunkHints,
        examined: &(dyn Fn(u64) + Sync),
    ) -> Result<Vec<u64>> {
        let tree = &self.0.tree;
        if !tree.entries()[file].is_file() || self.is_in_place(file) {
            return Ok(Vec::new());
        }
        // A short last chunk can still be kept at its original offset.
        let size = tree.chunk_size();
        let Some(old) = open_regular(&self.final_path(file))? else {
            return Ok(Vec::new());
        };
        let old_len = old.metadata()?.len();
        if old_len < u64::from(size) {
            return Ok(Vec::new());
        }
        let misses = (old_len / u64::from(size) + 1).min(FALSE_FINDS);
        let mut wanted = Wanted::new(size, misses);
        for index in tree.file_chunks(file).filter(|&index| !held.get(index)) {
            let whole = tree.locate(index).is_some_and(|at| at.len == size);
            if let (true, Some(hint), Some(digest)) = (whole, hints.get(index), expected(index)) {
                wanted.add(index, hint, digest);
            }
        }
        if wanted.left() == 0 {
            return Ok(Vec::new());
        }
        let mut old = old.take(old_len);
        let target = writable_part(&self.part_path(file), false)?;

        let mut found = Vec::new();
        // Keep the unsearched suffix between reads for matches that
        // straddle two buffers.
        let mut block = vec![0; 2 * size as usize];
        let mut filled = 0;
        loop {
            let read = match old.read(&mut block[filled..]) {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                other => other?,
            };
            if read == 0 {
                return Ok(found);
            }
            filled += read;
            examined(read as u64);
            let mut written = Ok(());
            let ended = wanted.search(&block[..filled], &mut |index, from| {
                let bytes = &block[from..from + size as usize];
                let put = tree
                    .locate(index)
                    .ok_or_else(out_of_range)
                    .and_then(|place| io::write_leaving_holes(&target, bytes, place.offset));
                match put {
                    Ok(()) => found.push(index),
                    Err(failed) => written = Err(failed),
                }
            });
            written?;
            match ended {
                Searched::On(kept) => {
                    block.copy_within(kept..filled, 0);
                    filled -= kept;
                }
                Searched::Done | Searched::GaveUp => return Ok(found),
            }
        }
    }

    /// Reads `len` bytes of `file` at `offset`, from its part file or from
    /// the file under its final name, whichever holds it now.
    ///
    /// # Errors
    ///
    /// Returns an error if the file is not there or is too short.
    pub fn read_at(&self, file: usize, offset: u64, len: u32) -> Result<Vec<u8>> {
        let opened = self.open_to_read(file)?;
        let mut buf = vec![0; len as usize];
        io::read_exact_at(&opened, &mut buf, offset)?;
        Ok(buf)
    }

    /// Writes `data` into the part file of `file` at `offset`.
    ///
    /// # Errors
    ///
    /// Returns an error if the part file is not there or cannot be written.
    fn write_at(&self, file: usize, offset: u64, data: &[u8]) -> Result<()> {
        let part = writable_part(&self.part_path(file), false)?;
        io::write_leaving_holes(&part, data, offset)
    }

    /// Makes a file that has every byte ready for its final name: sets its
    /// time and permissions, hands its bytes to the disk, and puts it among
    /// the files that wait. It keeps its part name until
    /// [`Folder::name_what_waits`].
    ///
    /// # Errors
    ///
    /// Returns an error if the part file cannot be changed or handed over.
    fn hold_back(&self, file: usize) -> Result<()> {
        let part = self.part_path(file);
        let written = writable_part(&part, false)?;
        // Whatever was noted beside the file is not part of it.
        written.set_len(self.size_of(file)?)?;
        if let Some(attrs) = self.0.tree.attributes() {
            crate::attrs::restore(&written, attrs.at(file))?;
        }
        if let Some(metadata) = self.0.tree.metadata(file) {
            io::restore_metadata(&written, metadata)?;
        }
        self.restore_acl(file, &written, &part)?;
        self.restore_owner(file, &written)?;
        io::hand_over(&written)?;
        let device = io::device_of(&written)?;
        let mut waiting = lock(&self.0.waiting);
        waiting.files.push(file);
        waiting.handed_over.add(device, written);
        Ok(())
    }

    /// Makes every file that waits last, all those on one file system
    /// together, and then gives each its final name, over whatever is
    /// there. Returns them in the order they were committed.
    ///
    /// No file is named before the flush that covers it has returned: that
    /// is what keeps a file with holes from ever having a final name, and
    /// it is the order of the lines below.
    ///
    /// # Errors
    ///
    /// Returns an error if the files cannot be flushed or renamed. Those
    /// not named stay whole under their part names, and are found and named
    /// the next time the folder is made ready.
    fn name_what_waits(&self) -> Result<Vec<usize>> {
        let _one_at_a_time = lock(&self.0.settling);
        let Waiting { files, handed_over } = std::mem::take(&mut *lock(&self.0.waiting));
        // A file that was thrown away since is flushed with the rest, which
        // costs nothing. The files are closed before any is renamed:
        // Windows may refuse to rename a file that is open.
        handed_over.make_last()?;
        for &file in &files {
            self.rename_into_place(file, &self.part_path(file))?;
        }
        Ok(files)
    }

    /// The notes kept after the bytes of the part file of `file`, up to
    /// `limit` bytes of them. Empty if there is no part file or it has
    /// none.
    fn notes_of(&self, file: usize, limit: usize) -> Result<Vec<u8>> {
        let size = self.size_of(file)?;
        let Some(part) = open_regular(&self.part_path(file))? else {
            return Ok(Vec::new());
        };
        let after = part.metadata()?.len().saturating_sub(size);
        let mut notes = vec![0; usize::try_from(after).unwrap_or(usize::MAX).min(limit)];
        io::read_exact_at(&part, &mut notes, size)?;
        Ok(notes)
    }

    /// Writes `data` into the notes of `file` at `offset`: after the bytes
    /// of its part file, where they are cut off when it is put in place.
    fn note_at(&self, file: usize, offset: u64, data: &[u8]) -> Result<()> {
        let part = writable_part(&self.part_path(file), false)?;
        let start = self.size_of(file)?.checked_add(offset);
        io::write_all_at(&part, data, start.ok_or_else(out_of_range)?)
    }

    fn size_of(&self, file: usize) -> Result<u64> {
        let entry = self.0.tree.entries().get(file).ok_or_else(out_of_range)?;
        Ok(entry.size())
    }

    /// Whether the file under the final name of `file` has the size and the
    /// time of last change that the tree records.
    fn looks_current(&self, file: usize) -> Result<bool> {
        let recorded = self
            .0
            .tree
            .metadata(file)
            .and_then(|recorded| recorded.modified);
        let (Some(recorded), Some(found)) = (recorded, open_regular(&self.final_path(file))?)
        else {
            return Ok(false);
        };
        if let Some(attrs) = self.0.tree.attributes()
            && !crate::attrs::matches(&found, attrs.at(file))?
        {
            return Ok(false);
        }
        let found = found.metadata()?;
        Ok(found.len() == self.size_of(file)?
            && io::modified_of(&found) == Some(recorded)
            && self.ownership_matches(file, &found)?
            && self.acl_matches(file, &self.final_path(file))?)
    }

    /// Removes the part file of `file`. Whatever has the final name stays.
    ///
    /// # Errors
    ///
    /// Returns an error if the part file is there and cannot be removed.
    fn discard(&self, file: usize) -> Result<()> {
        lock(&self.0.waiting).files.retain(|&waits| waits != file);
        remove_if_present(&self.part_path(file))
    }

    /// Finishes the tree: names whatever still waits, gives each directory
    /// its recorded time and permissions, then flushes every directory that
    /// has had a file renamed into it, so that the renames survive a power
    /// cut.
    ///
    /// A file's bytes are flushed before it is renamed, so a power cut never
    /// leaves a file with holes under a final name. What it can do, until
    /// this is called, is undo a rename: the file is then found whole under
    /// its part name the next time the folder is made ready, which renames it
    /// again. Flushing a directory is slow, which is why it is done once
    /// here and not once for each file, and for all the directories
    /// together.
    ///
    /// While a file is still without its final name, only the flush is done.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be named, or a directory cannot be
    /// changed or flushed.
    fn seal(&self) -> Result<()> {
        self.name_what_waits()?;
        #[cfg(unix)]
        let entries = self.0.tree.entries();
        #[cfg(unix)]
        if (0..entries.len()).all(|entry| self.is_in_place(entry)) {
            // Children before parents: filling a directory changes its
            // time, and one that may not be written cannot be filled.
            for (entry, described) in entries.iter().enumerate().rev() {
                if described.kind == EntryKind::Directory
                    && let Some(metadata) = self.0.tree.metadata(entry)
                {
                    let path = self.final_path(entry);
                    let dir = crate::owner::directory(&path)?;
                    if let Some(attrs) = self.0.tree.attributes() {
                        crate::attrs::restore(&dir, attrs.at(entry))?;
                    }
                    io::restore_metadata(&dir, metadata)?;
                    self.restore_acl(entry, &dir, &path)?;
                    self.restore_owner(entry, &dir)?;
                }
            }
        }
        let renamed_into = std::mem::take(&mut *lock(&self.0.unflushed));
        io::sync_dirs(renamed_into.iter().map(PathBuf::as_path))
    }

    /// Creates the link `entry` if this system can, replacing whatever has
    /// its name in one step. Returns `false` if this system cannot.
    #[cfg(unix)]
    fn place_link(&self, entry: usize, target: &str) -> Result<bool> {
        let path = self.final_path(entry);
        if std::fs::read_link(&path).is_ok_and(|existing| existing == Path::new(target)) {
            return Ok(true);
        }
        let part = self.part_path(entry);
        remove_if_present(&part)?;
        io::symlink(target, &part)?;
        self.rename_into_place(entry, &part)?;
        Ok(true)
    }

    /// Creating a link on Windows needs a privilege most accounts lack.
    #[cfg(not(unix))]
    fn place_link(&self, _entry: usize, _target: &str) -> Result<bool> {
        Ok(false)
    }

    fn rename_into_place(&self, entry: usize, part: &Path) -> Result<()> {
        let path = self.final_path(entry);
        std::fs::rename(part, &path)?;
        if let Some(parent) = path.parent() {
            lock(&self.0.unflushed).insert(parent.to_owned());
        }
        self.0.in_place[entry].store(true, Ordering::Release);
        Ok(())
    }

    /// Refuses a destination where two of the tree's names are one file
    /// or one directory. That happens on a file system that ignores letter
    /// case or the form of accented letters, and two downloads writing into
    /// one file would both be wrong.
    fn check_distinct(&self) -> Result<()> {
        let mut seen = std::collections::HashMap::new();
        // A deferred alias has no part file. Reserve its part name while
        // checking for collisions using the destination's own name rules.
        let mut reserved = Vec::new();
        if self.links_files() {
            for link in self.0.tree.hard_links() {
                let alias = link.alias as usize;
                let path = self.part_path(alias);
                if path
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == ErrorKind::NotFound)
                {
                    File::create_new(&path)?;
                }
                reserved.push(path);
            }
        }
        for entry in 0..self.0.tree.entries().len() {
            if let Some(identity) = self.identity(entry)?
                && let Some(other) = seen.insert(identity, entry)
            {
                return Err(self.clash(other, entry));
            }
        }
        for path in reserved {
            remove_if_present(&path)?;
        }
        Ok(())
    }

    /// What the file system itself tells one file or directory from another
    /// by: the device and the number it has there. `None` for an entry that
    /// needs no check.
    #[cfg(unix)]
    fn identity(&self, entry: usize) -> Result<Option<(u64, u64)>> {
        use std::os::unix::fs::MetadataExt;
        let on_disk = match self.0.tree.entries()[entry].kind {
            EntryKind::Directory => self.final_path(entry),
            // A part file is always this folder's own. A whole file that
            // was already there may be a hard link, which is harmless.
            EntryKind::File { .. }
                if !self.is_in_place(entry) || self.0.tree.primary(entry) != entry =>
            {
                self.part_path(entry)
            }
            EntryKind::File { .. } | EntryKind::Symlink { .. } => return Ok(None),
        };
        let found = std::fs::symlink_metadata(&on_disk)?;
        Ok(Some((found.dev(), found.ino())))
    }

    /// Windows ignores letter case, so there a path in small letters stands
    /// for every way of writing it.
    #[cfg(not(unix))]
    fn identity(&self, entry: usize) -> Result<Option<String>> {
        Ok(Some(self.0.tree.entries()[entry].path.to_lowercase()))
    }

    fn clash(&self, one: usize, other: usize) -> Error {
        let entries = self.0.tree.entries();
        Error::new(
            ErrorKind::AlreadyExists,
            format!(
                "{:?} and {:?} are the same name on this file system, which cannot hold both",
                entries[one].path, entries[other].path
            ),
        )
    }

    /// Finds out what is already on disk for one file, and makes sure there
    /// is a file to write the rest into.
    fn survey(
        &self,
        file: usize,
        expected: &Expected<'_>,
        examined: &(dyn Fn(u64) + Sync),
    ) -> Result<Found> {
        let tree = &self.0.tree;
        let EntryKind::File { size } = tree.entries()[file].kind else {
            // A directory is already there, and a link is made afterwards.
            return Ok(Found {
                valid: Vec::new(),
                in_place: true,
                older: false,
            });
        };
        // A file that is taken as it is, is not looked at: it is there,
        // and none of its chunks is vouched for.
        if self.0.kept[file].load(Ordering::Acquire) {
            return Ok(Found {
                valid: Vec::new(),
                in_place: true,
                older: false,
            });
        }
        let chunks = tree.file_chunks(file);
        let path = self.final_path(file);
        let part = self.part_path(file);

        // Whatever has the final name is only ever read.
        let existing = open_regular(&path)?;
        let (reusable, old_size) = match &existing {
            Some(old) => (
                self.verify(file, old, expected, examined)?,
                old.metadata()?.len(),
            ),
            None => (Vec::new(), 0),
        };
        if !self.0.replace
            && reusable.len() as u64 == chunks.end - chunks.start
            && old_size == size
            && let Some(old) = &existing
            && self.acl_matches(file, &path)?
            && (self.owner(file).is_none() || self.ownership_matches(file, &old.metadata()?)?)
            && match tree.attributes() {
                Some(attrs) => crate::attrs::matches(old, attrs.at(file))?,
                None => true,
            }
        {
            // A part file beside a whole file is left over from a download
            // of something else.
            remove_if_present(&part)?;
            return Ok(Found {
                valid: reusable,
                in_place: true,
                older: false,
            });
        }

        if let Some(parent) = part.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let started = match part.symlink_metadata() {
            Ok(meta) if meta.is_file() => true,
            Ok(_) => return Err(invalid_part(&part)),
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        let target = writable_part(&part, true)?;
        // A longer file has notes after its bytes, which are kept.
        if target.metadata()?.len() < size {
            target.set_len(size)?;
        }
        // Nothing has been written to a new part file, so all there is in it
        // is zeros.
        let mut valid = if started {
            self.verify(file, &target, expected, examined)?
        } else {
            self.of_zeros(file, expected)
        };
        // A chunk that is right in the old file is copied across, so that
        // only what is wrong or missing has to be fetched.
        if let Some(old) = &existing {
            let copied = reusable
                .into_par_iter()
                .filter(|index| valid.binary_search(index).is_err())
                .map(|index| Ok(self.copy(index, expected, old, &target)?.then_some(index)))
                .collect::<Result<Vec<Option<u64>>>>()?;
            valid.extend(copied.into_iter().flatten());
        }
        let chunk_size = u64::from(tree.chunk_size());
        let whole_chunks = size / chunk_size;
        let older = old_size >= chunk_size && whole_chunks > 0 && {
            let end = chunks.start + whole_chunks;
            let held = valid.iter().filter(|&&index| index < end).count() as u64;
            held < whole_chunks
        };
        Ok(Found {
            valid,
            in_place: false,
            older,
        })
    }

    /// The chunks of one file that are to have nothing but zeros in them, as
    /// far as they have the length that most chunks have.
    fn of_zeros(&self, file: usize, expected: &Expected<'_>) -> Vec<u64> {
        let tree = &self.0.tree;
        let size = tree.chunk_size();
        let is_long = |index: &u64| tree.locate(*index).is_some_and(|place| place.len == size);
        let digest = || Hash::of_zeros(size);
        let mut found: Vec<u64> = tree.file_chunks(file).collect();
        found.retain(|index| {
            is_long(index)
                && expected(*index).is_some_and(|it| it == *self.0.of_zeros.get_or_init(digest))
        });
        found
    }

    /// The chunks of one file that are right in `on_disk`. A chunk that
    /// reaches past the end of `on_disk` is not.
    fn verify(
        &self,
        file: usize,
        on_disk: &File,
        expected: &Expected<'_>,
        examined: &(dyn Fn(u64) + Sync),
    ) -> Result<Vec<u64>> {
        let tree = &self.0.tree;
        let len = on_disk.metadata()?.len();
        let valid = tree
            .file_chunks(file)
            .into_par_iter()
            .map_init(Vec::new, |buf: &mut Vec<u8>, index| {
                let location = tree.locate(index).ok_or_else(out_of_range)?;
                examined(u64::from(location.len));
                if location.offset + u64::from(location.len) > len {
                    return Ok(None);
                }
                buf.resize(location.len as usize, 0);
                io::read_exact_at(on_disk, buf, location.offset)?;
                let matches = expected(index) == Some(Hash::of(buf));
                Ok(matches.then_some(index))
            })
            .collect::<Result<Vec<Option<u64>>>>()?;
        Ok(valid.into_iter().flatten().collect())
    }

    /// Copies chunk `index` from one file to the same place in another, if
    /// it is still right when read. Returns whether it was copied.
    fn copy(&self, index: u64, expected: &Expected<'_>, from: &File, to: &File) -> Result<bool> {
        let tree = &self.0.tree;
        let location = tree.locate(index).ok_or_else(out_of_range)?;
        let mut buf = vec![0; location.len as usize];
        io::read_exact_at(from, &mut buf, location.offset)?;
        if expected(index) != Some(Hash::of(&buf)) {
            return Ok(false);
        }
        io::write_leaving_holes(to, &buf, location.offset)?;
        Ok(true)
    }

    /// Opens `file` to read it, once it has been held against what was found.
    fn open_to_read(&self, file: usize) -> Result<File> {
        let opened = self.open_file(file)?;
        if self.0.exact {
            let now = opened.metadata()?;
            let size = self.0.tree.entries().get(file).map(Entry::size);
            let found = self.0.tree.metadata(file).and_then(|found| found.modified);
            if !now.is_file() || Some(now.len()) != size || io::modified_of(&now) != found {
                return Err(changed());
            }
        }
        Ok(opened)
    }

    /// Opens whichever file holds `file`'s bytes at the moment.
    fn open_file(&self, file: usize) -> Result<File> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(dir) = &self.0.pinned {
            let entry = self
                .0
                .tree
                .entries()
                .get(file)
                .filter(|e| e.is_file())
                .ok_or_else(|| Error::other("Select a regular file in the mounted folder."))?;
            return open_below(dir, entry);
        }
        if self.is_in_place(file) {
            return File::open(self.final_path(file));
        }
        match File::open(self.part_path(file)) {
            // It was renamed into place between the check and the open.
            Err(e) if e.kind() == ErrorKind::NotFound && self.is_in_place(file) => {
                File::open(self.final_path(file))
            }
            opened => opened,
        }
    }

    fn is_in_place(&self, file: usize) -> bool {
        self.0.in_place[file].load(Ordering::Acquire)
    }

    fn final_path(&self, entry: usize) -> PathBuf {
        let mut path = self.0.root.clone();
        // Paths were validated with the manifest: every name is a plain
        // name, so the result stays inside `root`. The root's own path is
        // empty.
        let relative = &self.0.tree.entries()[entry].path;
        if !relative.is_empty() {
            path.extend(relative.split('/'));
        }
        path
    }

    /// Where `file` is written until it is whole: beside its final place, so
    /// that the rename never crosses a file system. No name in a manifest
    /// ends with the suffix, so this is never another file's final place.
    fn part_path(&self, file: usize) -> PathBuf {
        let mut name = self.final_path(file).into_os_string();
        name.push(PART_SUFFIX);
        PathBuf::from(name)
    }
}

/// Opens the folder that is served or mounted, to reach what is in it from
/// there, whatever becomes of its path.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn pin(root: &Path) -> Result<File> {
    use nix::fcntl::OFlag;
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .read(true)
        .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW).bits())
        .open(root)
}

/// Each lookup is relative to an already open directory. A path changed
/// into a link after the listing must not redirect a mounted read.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_below(root: &File, entry: &Entry) -> Result<File> {
    use nix::errno::Errno;
    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::Mode;
    let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;
    // Something else has the name now: a link, or a file for a folder.
    let look = |parent: &File, name: &str, flags: OFlag| -> Result<File> {
        match openat(parent, name, flags, Mode::empty()) {
            Ok(opened) => Ok(opened.into()),
            Err(Errno::ELOOP | Errno::ENOTDIR) => Err(changed()),
            Err(error) => Err(error.into()),
        }
    };
    let mut path = entry.path.rsplitn(2, '/');
    let name = path.next().unwrap_or_default();
    let mut parent = root.try_clone()?;
    if let Some(dir) = path.next() {
        for component in dir.split('/') {
            parent = look(&parent, component, flags | OFlag::O_DIRECTORY)?;
        }
    }
    let file = look(&parent, name, flags)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != entry.size() {
        return Err(changed());
    }
    Ok(file)
}

/// What is there is not what was found when the folder was looked at.
fn changed() -> Error {
    Error::new(
        ErrorKind::StaleNetworkFileHandle,
        "the file has changed since the folder was listed",
    )
}

/// The result of an operation on a place.
type Placed<T> = std::result::Result<T, Failure>;

/// Locks, whether or not a thread panicked while it held the lock: what is
/// kept under each of these is right at every step.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file that cannot be read because it is not there is absent, and one
/// that is not what was found has changed. Anything else that goes wrong on
/// a local disk is not cured by trying again.
fn unread(error: &Error) -> Failure {
    match error.kind() {
        ErrorKind::NotFound | ErrorKind::UnexpectedEof => Failure::Absent(error.to_string()),
        ErrorKind::StaleNetworkFileHandle => Failure::Changed(error.to_string()),
        _ => Failure::Fatal(error.to_string()),
    }
}

/// Nothing that goes wrong writing to a local disk is cured by trying
/// again.
fn placed<T>(done: Result<T>) -> Placed<T> {
    done.map_err(|error| Failure::Fatal(error.to_string()))
}

impl Source for Folder {
    fn acls(&self) -> Option<&model::artifact::Acls> {
        self.0.tree.acls()
    }

    fn owners(&self) -> Option<&model::artifact::Owners> {
        self.0.tree.owners()
    }

    fn attributes(&self) -> Option<&model::artifact::Attributes> {
        self.0.tree.attributes()
    }

    fn hard_links(&self) -> &[model::artifact::HardLink] {
        self.0.tree.hard_links()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: true,
            multiplexed: false,
            near: true,
        }
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(std::future::ready(Ok(Description::of(&self.0.tree))))
    }

    /// A local file is read as far as it is asked for, whatever it was
    /// opened for.
    fn open(&self, file: usize, offset: u64, _len: u64) -> Pending<'_, Box<dyn Reader>> {
        let folder = self.clone();
        Box::pin(async move {
            let file = waiting(move || folder.open_to_read(file)).await?;
            let reader: Box<dyn Reader> = Box::new(FileReader {
                file: Arc::new(file),
                offset,
            });
            Ok(reader)
        })
    }

    /// One step where opening and then reading would be two.
    fn read(&self, file: usize, offset: u64, len: u32) -> Pending<'_, Vec<u8>> {
        let folder = self.clone();
        Box::pin(waiting(move || folder.read_at(file, offset, len)))
    }
}

/// A local file that is read in order.
#[derive(Debug)]
struct FileReader {
    file: Arc<File>,
    offset: u64,
}

impl Reader for FileReader {
    fn read<'a>(&'a mut self, len: u32, arrived: &'a Arrived) -> Pending<'a, Vec<u8>> {
        let (file, offset) = (self.file.clone(), self.offset);
        Box::pin(async move {
            let data = waiting(move || {
                let mut buf = vec![0; len as usize];
                io::read_exact_at(&file, &mut buf, offset)?;
                Ok(buf)
            })
            .await?;
            self.offset += u64::from(len);
            arrived.add(data.len());
            Ok(data)
        })
    }
}

/// Reads on a thread that may wait on the disk.
async fn waiting<T: Send + 'static>(
    read: impl FnOnce() -> Result<T> + Send + 'static,
) -> Placed<T> {
    match tokio::task::spawn_blocking(read).await {
        Ok(read) => read.map_err(|error| unread(&error)),
        Err(stopped) => Err(Failure::Fatal(format!(
            "reading a local file was cut short: {stopped}"
        ))),
    }
}

impl Sink for Folder {
    fn skipped_acls(&self) -> usize {
        self.0
            .tree
            .acls()
            .filter(|table| !table.applies(self.1.acls, crate::native_acl()))
            .map_or_else(
                || self.skipped_paths(&self.0.skipped_acls),
                model::artifact::Acls::count,
            )
    }

    fn skipped_owners(&self) -> usize {
        let Some(owners) = self.0.tree.owners() else {
            return 0;
        };
        if !self.1.owner {
            return owners.count();
        }
        self.skipped_paths(&self.0.skipped_owners)
    }

    fn links_files(&self) -> bool {
        cfg!(unix)
    }

    fn link_file(&self, alias: usize, target: usize) -> Placed<()> {
        let tree = &self.0.tree;
        if alias >= tree.entries().len()
            || alias == target
            || tree.primary(alias) != target
            || !self.is_in_place(target)
        {
            return Err(Failure::Fatal(
                "Missing hard-link target. Retry the transfer.".into(),
            ));
        }
        let from = self.final_path(target);
        let to = self.final_path(alias);
        let meta = placed(from.symlink_metadata())?;
        if !meta.is_file() || meta.len() != tree.entries()[target].size() {
            return Err(Failure::Changed(format!(
                "{} changed before linking. Retry the copy.",
                from.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if to
                .symlink_metadata()
                .is_ok_and(|other| (meta.dev(), meta.ino()) == (other.dev(), other.ino()))
            {
                return Ok(());
            }
        }
        // A link under a part-file name could be written through after a
        // crash. Use a private sibling directory for the atomic rename.
        let parent = to
            .parent()
            .ok_or_else(|| Failure::Fatal("Missing link parent.".into()))?;
        let temp = placed(tempfile::tempdir_in(parent))?;
        let link = temp.path().join("link");
        std::fs::hard_link(&from, &link).map_err(|e| {
            Failure::Fatal(format!(
                "Cannot link {} to {} ({e}). Choose a single filesystem supporting hard links.",
                to.display(),
                from.display()
            ))
        })?;
        placed(self.rename_into_place(alias, &link))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: true,
            multiplexed: false,
            near: true,
        }
    }

    fn begin(&self, expected: &Expected<'_>, examined: &(dyn Fn(u64) + Sync)) -> Placed<Begun> {
        placed(self.prepare(expected, examined))
    }

    fn search(
        &self,
        begun: &mut Begun,
        expected: &Expected<'_>,
        hints: &ChunkHints,
        examined: &(dyn Fn(u64) + Sync),
    ) -> Placed<()> {
        let tree = &self.0.tree;
        let found = (0..tree.entries().len())
            .into_par_iter()
            .map(|file| self.look_through_one(file, &begun.held, expected, hints, examined))
            .collect::<Result<Vec<_>>>();
        let mut assembly = Assembly::new(tree.layout().clone(), begun.held.clone());
        for index in placed(found)?.into_iter().flatten() {
            begun.held.set(index);
            if let Some(file) = assembly.add(index) {
                placed(self.hold_back(file))?;
            }
        }
        begun.named.extend(placed(self.name_what_waits())?);
        Ok(())
    }

    fn write(&self, file: usize, offset: u64, data: &[u8]) -> Placed<()> {
        placed(self.write_at(file, offset, data))
    }

    fn read_back(&self, file: usize, offset: u64, len: u32) -> Placed<Vec<u8>> {
        placed(self.read_at(file, offset, len))
    }

    fn notes(&self, file: usize, limit: usize) -> Placed<Vec<u8>> {
        placed(self.notes_of(file, limit))
    }

    fn note(&self, file: usize, offset: u64, data: &[u8]) -> Placed<()> {
        placed(self.note_at(file, offset, data))
    }

    fn commit(&self, file: usize) -> Placed<Naming> {
        placed(self.hold_back(file))?;
        Ok(Naming::HeldBack)
    }

    fn settle(&self) -> Placed<Vec<usize>> {
        placed(self.name_what_waits())
    }

    fn abort(&self, file: usize) -> Placed<()> {
        placed(self.discard(file))
    }

    fn is_current(&self, file: usize) -> Placed<bool> {
        placed(self.looks_current(file))
    }

    fn existing(&self, file: usize) -> Placed<Option<Existing>> {
        let path = self.final_path(file);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Failure::Fatal(e.to_string())),
        };
        if !meta.is_file()
            || !placed(self.ownership_matches(file, &meta))?
            || !placed(self.acl_matches(file, &path))?
        {
            return Ok(None);
        }
        // Equal digests cannot make up for different requested attributes.
        if let Some(attrs) = self.0.tree.attributes()
            && !placed(crate::attrs::matches(
                &placed(File::open(&path))?,
                attrs.at(file),
            ))?
        {
            return Ok(None);
        }
        Ok(Some(Existing {
            size: meta.len(),
            modified: io::modified_of(&meta),
            said: Said::default(),
            precision: Precision::Seconds,
        }))
    }

    fn read_existing(&self, file: usize, offset: u64, len: u32) -> Placed<Vec<u8>> {
        let path = self.final_path(file);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(Failure::Absent(format!("nothing is at {}", path.display())));
            }
            Err(e) => return Err(Failure::Fatal(e.to_string())),
        };
        if !meta.is_file() {
            return Err(Failure::Absent(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        let found = placed(File::open(&path))?;
        let mut buf = vec![0; len as usize];
        placed(io::read_exact_at(&found, &mut buf, offset))?;
        Ok(buf)
    }

    fn keep(&self, file: usize) -> Placed<()> {
        // What an earlier try left beside it is of no use any more.
        if self.0.tree.primary(file) == file {
            placed(self.discard(file))?;
        }
        if let Some(kept) = self.0.kept.get(file) {
            kept.store(true, Ordering::Release);
            self.0.in_place[file].store(true, Ordering::Release);
        }
        Ok(())
    }

    fn finish(&self) -> Placed<()> {
        placed(self.seal())
    }
}

/// What was found on disk for one file.
struct Found {
    /// The chunks that are right, in whichever file was looked at.
    valid: Vec<u64>,
    /// Whether that was the file under its final name.
    in_place: bool,
    /// An older regular file could supply at least one missing full chunk.
    older: bool,
}

/// Makes sure `path` is a directory, creating it if nothing is there. A link
/// to a directory does not count: what is written under it would land
/// somewhere else.
pub(crate) fn ensure_directory(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => Ok(()),
        Ok(_) => Err(Error::new(
            ErrorKind::AlreadyExists,
            format!("{} exists and is not a directory", path.display()),
        )),
        Err(e) if e.kind() == ErrorKind::NotFound => std::fs::create_dir(path),
        Err(e) => Err(e),
    }
}

/// How many places in an older version may have the rolling hash of a
/// wanted chunk and not its bytes before a search of it gives up. Far more
/// than chance gives a file of any size: it is a file made to do this that
/// is stopped.
const FALSE_FINDS: u64 = 4096;

fn invalid_part(path: &Path) -> Error {
    Error::new(
        ErrorKind::AlreadyExists,
        format!(
            "{} must be a private regular file. Move it aside and retry.",
            path.display()
        ),
    )
}

// Open without truncation. Check the descriptor, not just the name, before
// writing any data or setting metadata on a resumed file.
fn writable_part(path: &Path, create: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid_part(path));
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return Err(invalid_part(path));
    }
    Ok(file)
}

/// Opens `path` for reading, or returns `None` if nothing is there.
fn open_regular(path: &Path) -> Result<Option<File>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if file.metadata()?.is_file() {
        Ok(Some(file))
    } else {
        Err(Error::new(
            ErrorKind::AlreadyExists,
            format!("{} exists and is not a regular file", path.display()),
        ))
    }
}

fn remove_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn out_of_range() -> Error {
    Error::new(ErrorKind::InvalidInput, "index out of range")
}
