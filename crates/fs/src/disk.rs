//! A folder of this machine that is changed while it is shown.

use crate::{Folder, io as fs_io, scan};
use model::artifact::{DEFAULT_CHUNK_SIZE, EntryMetadata, PART_SUFFIX};
use model::keeper::{Keeper, Shown};
use model::place::{Failure, Foreknown, Pending};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// Changes a folder of this machine for whoever sees it over the web or as a
/// mount.
#[derive(Debug)]
pub struct Disk {
    root: PathBuf,
    next: AtomicU64,
}

impl Disk {
    /// Changes the folder at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            next: AtomicU64::new(0),
        }
    }

    /// Where `path` is on this machine. Whoever has put a link in the place
    /// of a folder since that was listed leads nobody out of the root.
    fn at(&self, path: &str) -> Result<PathBuf, Failure> {
        let mut here = self.root.clone();
        let mut names = path.split('/').filter(|name| !name.is_empty()).peekable();
        while let Some(name) = names.next() {
            here.push(name);
            let is_on_the_way = names.peek().is_some();
            if is_on_the_way
                && !std::fs::symlink_metadata(&here)
                    .map_err(|error| failure(&error, "find", &here))?
                    .is_dir()
            {
                return Err(Failure::Changed(format!("{} is no folder", here.display())));
            }
        }
        Ok(here)
    }

    /// Does something to what is at `path`, where it may wait for the disk.
    fn act<'a, T: Send + 'static>(
        &self,
        doing: &'static str,
        path: &str,
        act: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
    ) -> Pending<'a, T> {
        let at = self.at(path);
        Box::pin(async move {
            let at = at?;
            let done = tokio::task::spawn_blocking(move || {
                act(&at).map_err(|error| failure(&error, doing, &at))
            });
            done.await
                .map_err(|error| Failure::Fatal(format!("a change was cut short: {error}")))?
        })
    }
}

fn failure(error: &io::Error, doing: &str, at: &Path) -> Failure {
    let why = format!("Cannot {doing} {}: {error}", at.display());
    if error.kind() == ErrorKind::NotFound {
        Failure::Absent(why)
    } else {
        Failure::Fatal(why)
    }
}

/// Copies what is at `from` to `to`, with its times and permissions. Each
/// file is made whole in `room` before it has its name. What a copy to
/// another place would leave out is left out here too.
fn copy(from: &Path, to: &Path, room: &Path) -> io::Result<()> {
    let found = std::fs::symlink_metadata(from)?;
    if found.is_symlink() {
        // Few accounts of Windows may make a link, so a copy leaves them out.
        #[cfg(unix)]
        {
            let target = std::fs::read_link(from)?;
            let target = target.to_str().ok_or(ErrorKind::InvalidFilename)?;
            fs_io::symlink(target, to)?;
        }
        return Ok(());
    }
    if found.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let is_unfinished = entry.file_name().to_string_lossy().ends_with(PART_SUFFIX);
            if !is_unfinished && (kind.is_file() || kind.is_dir() || kind.is_symlink()) {
                copy(&entry.path(), &to.join(entry.file_name()), room)?;
            }
        }
    } else {
        std::fs::copy(from, room)?;
    }
    let made = if found.is_dir() { to } else { room };
    let recorded = EntryMetadata {
        mode: fs_io::mode_of(&found),
        modified: fs_io::modified_of(&found),
    };
    record(made, recorded)?;
    if found.is_dir() {
        return Ok(());
    }
    std::fs::rename(room, to).inspect_err(|_| {
        let _ = std::fs::remove_file(room);
    })
}

/// Gives what is at `path` the recorded time and permissions.
///
/// # Errors
///
/// Returns an error if nothing is there, or if it cannot be changed.
pub fn record(path: &Path, recorded: EntryMetadata) -> io::Result<()> {
    if let Some(time) = recorded.modified.and_then(fs_io::system_time) {
        set_modified(path, time)?;
    }
    fs_io::set_mode_at(path, recorded.mode)
}

#[cfg(unix)]
fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    std::fs::File::open(path)?.set_modified(time)
}

/// Windows changes the time only of what is opened to be written, and opens
/// no folder that way.
#[cfg(not(unix))]
fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    let file = std::fs::File::options().write(true).open(path)?;
    file.set_modified(time)
}

impl Keeper for Disk {
    /// A file that arrives beside where it goes is only given its name when
    /// it is whole.
    fn room(&self, path: &str) -> Result<String, Failure> {
        let next = self.next.fetch_add(1, Ordering::Relaxed);
        let mut room = self.at(path)?;
        room.set_file_name(format!(".mux-{}-{next}{PART_SUFFIX}", std::process::id()));
        let room = room.into_os_string().into_string();
        room.map_err(|room| {
            Failure::Fatal(format!(
                "{} is not written in UTF-8. Give the folder another name to change it.",
                Path::new(&room).display()
            ))
        })
    }

    /// It stays where it is: what cannot be given its name can hardly be
    /// moved elsewhere.
    fn put_aside(&self, room: &str, _: &str) -> String {
        room.to_owned()
    }

    fn fetch<'a>(&'a self, path: &'a str, room: &'a str) -> Pending<'a, ()> {
        let room = PathBuf::from(room);
        self.act("copy", path, move |from| {
            std::fs::copy(from, room).map(drop)
        })
    }

    fn save<'a>(&'a self, room: &'a str, path: &'a str) -> Pending<'a, ()> {
        let room = PathBuf::from(room);
        self.act("save", path, move |to| {
            // It stays what it was besides its content: a script that is
            // saved can still be run.
            if let Ok(old) = std::fs::symlink_metadata(to)
                && old.is_file()
            {
                std::fs::set_permissions(&room, old.permissions())?;
            }
            std::fs::rename(&room, to)
        })
    }

    fn make_folder<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        self.act("make", path, |path| std::fs::create_dir(path))
    }

    fn remove<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, ()> {
        self.act("remove", path, move |path| {
            if is_folder {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            }
        })
    }

    fn remove_empty<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        self.act("remove", path, |path| std::fs::remove_dir(path))
    }

    fn rename<'a>(&'a self, from: &'a str, to: &'a str, _: bool) -> Pending<'a, ()> {
        let to = self.at(to);
        Box::pin(async move {
            let to = to?;
            self.act("move", from, move |from| std::fs::rename(from, to))
                .await
        })
    }

    fn copy<'a>(&'a self, from: &'a str, to: &'a str, _: bool) -> Pending<'a, ()> {
        let places = self.at(to).and_then(|at| Ok((at, self.room(to)?)));
        Box::pin(async move {
            let (to, room) = places?;
            self.act("copy", from, move |from| copy(from, &to, Path::new(&room)))
                .await
        })
    }

    fn record<'a>(&'a self, path: &'a str, metadata: EntryMetadata) -> Pending<'a, ()> {
        self.act("change", path, move |path| record(path, metadata))
    }

    fn look<'a>(&'a self, path: &'a str, _: bool) -> Pending<'a, Shown> {
        self.act("look at", path, |path| {
            let found = scan(path, DEFAULT_CHUNK_SIZE).map_err(io::Error::other)?;
            let tree = Arc::new(found.tree);
            let source = Folder::for_serving(tree.clone(), found.root, false);
            Ok(Shown {
                known: vec![Foreknown::default(); tree.entries().len()],
                source: Arc::new(source.map_err(io::Error::other)?),
                tree,
            })
        })
    }
}
