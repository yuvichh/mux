//! Where a sync puts what it takes away from a folder.
//!
//! Nothing a sync removes or replaces is gone at once. It is moved into a
//! folder inside the destination, one folder for each sync, under the path
//! it had. A person who synced from the wrong source finds their files
//! there.

use model::artifact::{EntryMetadata, Timestamp};
use model::mirror::TRASH;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use crate::{folder::ensure_directory, io as fs_io};

/// The trash of one sync into one folder.
#[derive(Debug, Clone)]
pub struct Trash {
    /// The folder that is being synced into.
    root: PathBuf,
    /// Where this sync's trash goes: a folder of its own inside the trash,
    /// or a user-supplied backup directory.
    at: PathBuf,
    /// Optional suffix appended to backed-up file names (e.g. `.bak`).
    suffix: String,
}

impl Trash {
    /// The trash of a sync into the folder `root`, which began at `began`.
    /// Nothing is made until something is put in it.
    pub fn new(root: &Path, began: Timestamp) -> Self {
        Self::with_suffix(root, began, "")
    }

    /// As [`Self::new`], appending `suffix` to each backed-up file name.
    pub fn with_suffix(root: &Path, began: Timestamp, suffix: &str) -> Self {
        let at = root
            .join(TRASH)
            .join(format!("{}.{:09}", began.seconds, began.nanos));
        Self {
            root: root.to_owned(),
            at,
            suffix: suffix.to_owned(),
        }
    }

    /// A custom backup directory outside the synced folder, with an optional
    /// filename `suffix`.
    pub fn at_dir(root: &Path, backup_dir: &Path, suffix: &str) -> Self {
        Self {
            root: root.to_owned(),
            at: backup_dir.to_owned(),
            suffix: suffix.to_owned(),
        }
    }

    /// The folder this sync's trash goes to.
    pub fn folder(&self) -> &Path {
        &self.at
    }

    fn paths(&self, relative: &str) -> io::Result<(PathBuf, PathBuf)> {
        if !model::artifact::is_safe_component(&format!("file{}", self.suffix)) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "Use a filename suffix without separators.",
            ));
        }
        let to = below(&self.at, relative)?;
        Ok((below(&self.root, relative)?, to))
    }

    // A previous backup can itself contain links. Check every parent
    // below the backup root before writing anything through that name.
    fn prepare(&self, relative: &str) -> io::Result<()> {
        if let Some(parent) = self.at.parent() {
            std::fs::create_dir_all(parent)?;
        }
        ensure_directory(&self.at)?;
        ensure_parents(&self.at, relative)
    }

    fn with_file_suffix(&self, path: PathBuf) -> PathBuf {
        if self.suffix.is_empty() {
            return path;
        }
        let mut os = path.into_os_string();
        os.push(&self.suffix);
        PathBuf::from(os)
    }

    /// Moves what is at `relative`, a path of the tree with `/` between its
    /// parts, into the trash. A folder goes with everything in it. If
    /// nothing is there, nothing is done: it went with a folder above it.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be moved.
    pub fn take(&self, relative: &str) -> io::Result<()> {
        let (from, to) = self.paths(relative)?;
        if from
            .symlink_metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
        {
            return Ok(());
        }
        self.prepare(relative)?;
        self.move_entry(&from, to)
    }

    fn move_entry(&self, from: &Path, to: PathBuf) -> io::Result<()> {
        let meta = from.symlink_metadata()?;
        if meta.is_dir() {
            if self.suffix.is_empty() && !to.try_exists()? {
                match std::fs::rename(from, &to) {
                    Err(e) if e.kind() == ErrorKind::CrossesDevices => {}
                    result => return result,
                }
            }
            ensure_directory(&to)?;
            for entry in std::fs::read_dir(from)? {
                let entry = entry?;
                self.move_entry(&entry.path(), to.join(entry.file_name()))?;
            }
            return std::fs::remove_dir(from);
        }
        let to = self.with_file_suffix(to);
        match std::fs::rename(from, &to) {
            Err(e) if e.kind() == ErrorKind::CrossesDevices && meta.is_file() => {
                fs_io::copy_independent(from, &to)?;
                std::fs::remove_file(from)
            }
            #[cfg(unix)]
            Err(e) if e.kind() == ErrorKind::CrossesDevices && meta.is_symlink() => {
                std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
                std::fs::remove_file(from)
            }
            result => result,
        }
    }

    /// Gives the file at `relative` a second name in the trash, and leaves
    /// it where it is. When something is renamed over it, the file is
    /// still in the trash, and at no moment was its name without a file.
    ///
    /// Where the file system has no second names, the file is copied.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can be neither linked nor copied.
    pub fn keep(&self, relative: &str) -> io::Result<()> {
        let (from, to) = self.paths(relative)?;
        self.prepare(relative)?;
        let to = self.with_file_suffix(to);
        if std::fs::hard_link(&from, &to).is_ok() {
            return Ok(());
        }
        fs_io::copy_independent(&from, &to)
    }
}

/// Where `relative` is, a path below `root` with `/` between its parts.
fn below(root: &Path, relative: &str) -> io::Result<PathBuf> {
    let mut path = root.to_owned();
    for part in relative.split('/') {
        if !model::artifact::is_safe_component(part) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "Give a relative path without `.` or `..`.",
            ));
        }
        path.push(part);
    }
    Ok(path)
}

/// Makes sure that everything between `root` and what is at `relative` is a
/// directory.
fn ensure_parents(root: &Path, relative: &str) -> io::Result<()> {
    let mut dir = root.to_owned();
    if let Some((parents, _)) = relative.rsplit_once('/') {
        for part in parents.split('/') {
            dir.push(part);
            ensure_directory(&dir)?;
        }
    }
    Ok(())
}

/// Moves the file at `from` to `to`, where nothing is, and gives it the
/// permissions `mode`. Both are paths below `root`, with `/` between their
/// parts. The folders that `to` needs are made.
///
/// # Errors
///
/// Returns an error if the file is not the one that was found, which had
/// `size` bytes and was `modified` then, if something is at `to`, or if the
/// file cannot be moved.
pub fn move_file(
    root: &Path,
    [from, to]: [&str; 2],
    (size, modified): (u64, Option<Timestamp>),
    mode: u16,
) -> io::Result<()> {
    let (old, new) = (below(root, from)?, below(root, to)?);
    let there = old.symlink_metadata()?;
    if !there.is_file() || there.len() != size || fs_io::modified_of(&there) != modified {
        return Err(io::Error::other(
            "it changed during the sync. Check it and run the sync again",
        ));
    }
    // Where `a` and `A` are one name, the file is there under both.
    if new.symlink_metadata().is_ok() && from.to_lowercase() != to.to_lowercase() {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            format!("something was put at {} during the sync", new.display()),
        ));
    }
    ensure_parents(root, to)?;
    std::fs::rename(&old, &new)?;
    fs_io::set_mode_at(&new, mode)
}

/// Takes away what is at `path` for good: a file, a link, or a folder with
/// everything in it. For a sync that was told to keep no trash.
///
/// # Errors
///
/// Returns an error if it cannot be removed. Nothing being there is not
/// one.
pub fn remove(path: &Path) -> io::Result<()> {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
    match removed {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Gives the file at `path` the permissions recorded for it. Its time is
/// left: a file with another time is replaced, not touched.
///
/// # Errors
///
/// Returns an error if nothing is there, if what is there is not a
/// regular file, or if it cannot be changed. A link is not followed: what
/// it points at may lie outside the folder.
pub fn touch(path: &Path, recorded: EntryMetadata) -> io::Result<()> {
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            format!("{} is not a regular file", path.display()),
        ));
    }
    fs_io::set_mode_at(path, recorded.mode)
}
