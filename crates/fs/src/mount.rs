//! A place as a file system of this machine. A folder is looked into when
//! somebody wants to see what lies in it, and bytes are read on demand.
//! Nothing can be changed through it, unless it is given a [`Keeper`] that
//! does it.
//!
//! What is there and what is done to it is in `files`, and how that is found
//! out in `looks`. Here the requests of the system are read, and answered.

mod ahead;
mod files;
mod looks;

use files::{Done, Facts, Files, Kind};
use fuser::{
    AccessFlags, BsdFileFlags, Config, Errno, FileAttr, FileHandle, FileType, Filesystem,
    FopenFlags, Generation, INodeNo, LockOwner, MountOption, OpenAccMode, OpenFlags, Owner,
    RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry,
    ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow, WriteFlags,
};
use model::draft::Moment;
use model::keeper::{Keeper, Looker, Shown};
use model::listing::nested::Nested;
use model::place::Room;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fmt, io};
use tokio::runtime::Handle;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Notify, RwLock};

const TTL: Duration = Duration::from_secs(1);

/// How long what is left to do when a mount ends may take before that is
/// said.
const PATIENCE: Duration = Duration::from_secs(1);

/// How much room there is said to be in a place that takes files and does not
/// say how much: a pebibyte.
const ROOM: u64 = 1 << 50;

/// How large a block is, of which the system is told how many there are.
const BLOCK: u32 = 4096;

/// Whether a file is open to be written to. Whoever only reads it does not
/// say that it is whole when they close it.
const READS: FileHandle = FileHandle(0);
const WRITES: FileHandle = FileHandle(1);

struct View {
    files: Arc<Files>,
    runtime: Handle,
    /// Held by whatever is still being done.
    doing: Arc<RwLock<()>>,
    done: Arc<Notify>,
}

/// Whose files they are said to be: of whoever asks.
#[derive(Clone, Copy)]
struct Asker {
    uid: u32,
    gid: u32,
}

impl Asker {
    fn of(request: &Request) -> Self {
        Self {
            uid: request.uid().unwrap_or_default(),
            gid: request.gid().unwrap_or_default(),
        }
    }
}

fn inode(number: usize) -> INodeNo {
    INodeNo(number as u64 + 1)
}

fn number(inode: INodeNo) -> Done<usize> {
    let before = inode.0.checked_sub(1).ok_or(Errno::ENOENT)?;
    usize::try_from(before).map_err(|_| Errno::ENOENT)
}

fn text(name: &OsStr) -> Done<&str> {
    name.to_str().ok_or(Errno::EILSEQ)
}

fn sort(kind: Kind) -> FileType {
    match kind {
        Kind::Folder => FileType::Directory,
        Kind::File => FileType::RegularFile,
        Kind::Link => FileType::Symlink,
    }
}

/// What is mounted.
pub struct Mounted {
    /// What there is to begin with: all of the place, or what lies in its
    /// top folder if there is a `looker`.
    pub shown: Shown,
    /// What looks into its folders, each when somebody wants to see what
    /// lies in it. Without it the place is taken to stay as it is.
    pub looker: Option<Arc<dyn Looker>>,
    /// What does to the place what is done in the mount. Without it nothing
    /// can be changed.
    pub keeper: Option<Arc<dyn Keeper>>,
}

impl fmt::Debug for Mounted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.shown.fmt(f)
    }
}

impl View {
    fn new(mounted: Mounted, done: Arc<Notify>) -> io::Result<Self> {
        let Shown { tree, source, .. } = mounted.shown;
        if tree.is_file() || !source.capabilities().random_access {
            return Err(io::Error::other(
                "Mount a folder that supports range reads. Use cp for a single file.",
            ));
        }
        let nested = Nested::of(tree)
            .ok_or_else(|| io::Error::other("Source directory is missing. Rescan the source."))?;
        let files = Files::new(&nested, &source, mounted.looker, mounted.keeper);
        Ok(Self {
            files: Arc::new(files),
            runtime: Handle::current(),
            doing: Arc::default(),
            done,
        })
    }

    /// Does what may take a while beside whatever is asked meanwhile. It is
    /// begun right here, and often ends here too: to hand it over takes
    /// longer than many a request.
    fn later(&self, act: impl Future<Output = ()> + Send + 'static) {
        let doing = self.doing.clone().try_read_owned();
        let mut act = Box::pin(act);
        let _entered = self.runtime.enter();
        let mut once = Context::from_waker(Waker::noop());
        if act.as_mut().poll(&mut once).is_pending() {
            self.runtime.spawn(async move {
                let _doing = doing;
                act.await;
            });
        }
    }
}

/// What the system is told of an entry. Of one that nobody can change, only
/// that it can be read is said.
fn attributes(facts: Facts, changes: bool, asker: Asker) -> FileAttr {
    let time = facts.modified.unwrap_or(UNIX_EPOCH);
    let is_folder = facts.kind == Kind::Folder;
    FileAttr {
        ino: inode(facts.number),
        size: facts.size,
        blocks: facts.size.div_ceil(512),
        atime: time,
        mtime: time,
        ctime: time,
        crtime: time,
        kind: sort(facts.kind),
        perm: match (changes, is_folder) {
            (true, _) => facts.mode,
            (false, true) => 0o500,
            (false, false) => 0o400,
        },
        nlink: if is_folder { 2 } else { 1 },
        uid: asker.uid,
        gid: asker.gid,
        rdev: 0,
        blksize: BLOCK,
        flags: 0,
    }
}

fn enter(reply: ReplyEntry, found: Done<Facts>, changes: bool, asker: Asker) {
    match found {
        Ok(facts) => reply.entry(&TTL, &attributes(facts, changes, asker), Generation(0)),
        Err(error) => reply.error(error),
    }
}

fn end(reply: ReplyEmpty, done: Done<()>) {
    match done {
        Ok(()) => reply.ok(),
        Err(error) => reply.error(error),
    }
}

impl Filesystem for View {
    /// A file that others have changed is not read from what the system still
    /// has of it, also by whoever has had it open since before.
    #[cfg(target_os = "linux")]
    fn init(&mut self, _: &Request, config: &mut fuser::KernelConfig) -> io::Result<()> {
        // A system that does not know this looks when a file is opened.
        let _ = config.add_capabilities(fuser::InitFlags::FUSE_AUTO_INVAL_DATA);
        Ok(())
    }

    fn destroy(&self) {
        self.done.notify_one();
    }

    fn lookup(&self, req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let (files, name, asker) = (self.files.clone(), name.to_owned(), Asker::of(req));
        self.later(async move {
            let found = async {
                // Nothing is there under a name that is no text.
                let name = name.to_str().ok_or(Errno::ENOENT)?;
                files.find_now(number(parent)?, name).await
            };
            enter(reply, found.await, files.changes(), asker);
        });
    }

    fn getattr(&self, req: &Request, ino: INodeNo, _: Option<FileHandle>, reply: ReplyAttr) {
        let (files, asker) = (self.files.clone(), Asker::of(req));
        self.later(async move {
            let facts = async { files.facts_now(number(ino)?).await };
            match facts.await {
                Ok(facts) => reply.attr(&TTL, &attributes(facts, files.changes(), asker)),
                Err(error) => reply.error(error),
            }
        });
    }

    fn setattr(
        &self,
        req: &Request,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        _: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _: Option<SystemTime>,
        _: Option<FileHandle>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<BsdFileFlags>,
        _: bool,
        reply: ReplyAttr,
    ) {
        let asker = Asker::of(req);
        let is_given_away = |id: Option<u32>, own| id.is_some_and(|id| id != own);
        if is_given_away(uid, asker.uid) || is_given_away(gid, asker.gid) {
            return reply.error(Errno::EPERM);
        }
        let modified = mtime.map(|time| match time {
            TimeOrNow::SpecificTime(time) => time,
            TimeOrNow::Now => SystemTime::now(),
        });
        let files = self.files.clone();
        self.later(async move {
            let set = async {
                let number = number(ino)?;
                if let Some(size) = size {
                    files.resize(number, size).await?;
                }
                if mode.is_some() || modified.is_some() && size.is_none() {
                    files.record(number, mode, modified).await?;
                }
                files.facts(number)
            };
            match set.await {
                Ok(facts) => reply.attr(&TTL, &attributes(facts, true, asker)),
                Err(error) => reply.error(error),
            }
        });
    }

    fn access(&self, _: &Request, ino: INodeNo, mask: AccessFlags, reply: ReplyEmpty) {
        let facts = match number(ino).and_then(|number| self.files.facts(number)) {
            Ok(facts) => facts,
            Err(error) => return reply.error(error),
        };
        let changes = self.files.changes();
        if mask.contains(AccessFlags::W_OK) && !changes {
            reply.error(Errno::EROFS);
        } else if mask.contains(AccessFlags::X_OK)
            && facts.kind == Kind::File
            && !(changes && facts.mode & 0o111 != 0)
        {
            reply.error(Errno::EACCES);
        } else {
            reply.ok();
        }
    }

    fn readlink(&self, _: &Request, ino: INodeNo, reply: ReplyData) {
        match number(ino).and_then(|number| self.files.target(number)) {
            Ok(target) => reply.data(target.as_bytes()),
            Err(error) => reply.error(error),
        }
    }

    fn open(&self, _: &Request, ino: INodeNo, how: OpenFlags, _: bool, reply: ReplyOpen) {
        let writes = how.acc_mode() != OpenAccMode::O_RDONLY;
        match number(ino).and_then(|number| self.files.open(number, writes)) {
            Ok(()) if writes => reply.opened(WRITES, FopenFlags::empty()),
            // A system that knows the flag does not even ask.
            Ok(()) => reply.opened(READS, FopenFlags::FOPEN_NOFLUSH),
            Err(error) => reply.error(error),
        }
    }

    fn read(
        &self,
        _: &Request,
        ino: INodeNo,
        _: FileHandle,
        offset: u64,
        size: u32,
        _: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let files = self.files.clone();
        self.later(async move {
            let read = async { files.read(number(ino)?, offset, size).await };
            match read.await {
                Ok(bytes) => reply.data(&bytes),
                Err(error) => reply.error(error),
            }
        });
    }

    fn write(
        &self,
        _: &Request,
        ino: INodeNo,
        _: FileHandle,
        offset: u64,
        data: &[u8],
        _: WriteFlags,
        _: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let answer = |reply: ReplyWrite, written: Done<()>, len: usize| match written {
            Ok(()) => reply.written(u32::try_from(len).unwrap_or(u32::MAX)),
            Err(error) => reply.error(error),
        };
        let number = match number(ino) {
            Ok(number) => number,
            Err(error) => return reply.error(error),
        };
        if let Some(written) = self.files.write_now(number, offset, data) {
            return answer(reply, written, data.len());
        }
        let (files, data) = (self.files.clone(), data.to_vec());
        self.later(async move {
            let written = files.write(number, offset, &data).await;
            answer(reply, written, data.len());
        });
    }

    fn flush(&self, _: &Request, ino: INodeNo, fh: FileHandle, _: LockOwner, reply: ReplyEmpty) {
        if !self.files.changes() {
            // It is not asked for again.
            return reply.error(Errno::ENOSYS);
        }
        if fh == READS {
            return reply.ok();
        }
        let files = self.files.clone();
        self.later(async move {
            let saved = async { files.finish(number(ino)?, Moment::Closed).await };
            end(reply, saved.await);
        });
    }

    fn fsync(&self, _: &Request, ino: INodeNo, _: FileHandle, _: bool, reply: ReplyEmpty) {
        let files = self.files.clone();
        self.later(async move {
            let saved = async { files.finish(number(ino)?, Moment::Synced).await };
            end(reply, saved.await);
        });
    }

    fn release(
        &self,
        _: &Request,
        ino: INodeNo,
        fh: FileHandle,
        _: OpenFlags,
        _: Option<LockOwner>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        let is_left = |&number: &usize| self.files.close(number, fh == WRITES);
        let Some(number) = number(ino).ok().filter(is_left) else {
            return reply.ok();
        };
        let files = self.files.clone();
        self.later(async move {
            files.let_go(number).await;
            reply.ok();
        });
    }

    fn create(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        _: u32,
        _: i32,
        _: bool,
        _: Owner,
        reply: ReplyCreate,
    ) {
        let new = number(parent).and_then(|it| self.files.create(it, text(name)?, mode));
        match new {
            Ok(facts) => reply.created(
                &TTL,
                &attributes(facts, true, Asker::of(req)),
                Generation(0),
                WRITES,
                FopenFlags::empty(),
            ),
            Err(error) => reply.error(error),
        }
    }

    fn mkdir(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        _: u32,
        _: Owner,
        reply: ReplyEntry,
    ) {
        let (files, name, asker) = (self.files.clone(), name.to_owned(), Asker::of(req));
        self.later(async move {
            let new = async {
                let folder = number(parent)?;
                files.make_folder(folder, text(&name)?, mode).await
            };
            enter(reply, new.await, true, asker);
        });
    }

    fn unlink(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        self.remove(parent, name, false, reply);
    }

    fn rmdir(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        self.remove(parent, name, true, reply);
    }

    fn rename(
        &self,
        _: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        #[cfg(target_os = "linux")]
        let only_new = RenameFlags::RENAME_NOREPLACE;
        #[cfg(target_os = "macos")]
        let only_new = RenameFlags::RENAME_EXCL;
        if !only_new.contains(flags) {
            return reply.error(Errno::EINVAL);
        }
        let only_new = flags.contains(only_new);
        let (files, name, new) = (self.files.clone(), name.to_owned(), newname.to_owned());
        self.later(async move {
            let moved = async {
                let from = (number(parent)?, text(&name)?);
                let to = (number(newparent)?, text(&new)?);
                files.rename(from, to, only_new).await
            };
            end(reply, moved.await);
        });
    }

    fn opendir(&self, _: &Request, ino: INodeNo, _: OpenFlags, reply: ReplyOpen) {
        let files = self.files.clone();
        self.later(async move {
            let opened = async { files.open_folder(number(ino)?).await };
            match opened.await {
                Ok(handle) => reply.opened(FileHandle(handle), FopenFlags::empty()),
                Err(error) => reply.error(error),
            }
        });
    }

    fn readdir(
        &self,
        _: &Request,
        _: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let read = self
            .files
            .read_folder(fh.0, offset, &mut |at, number, kind, name| {
                reply.add(inode(number), at, sort(kind), name)
            });
        match read {
            Ok(()) => reply.ok(),
            Err(error) => reply.error(error),
        }
    }

    fn releasedir(&self, _: &Request, _: INodeNo, fh: FileHandle, _: OpenFlags, reply: ReplyEmpty) {
        self.files.close_folder(fh.0);
        reply.ok();
    }

    /// What was done to a folder is in the place already.
    fn fsyncdir(&self, _: &Request, _: INodeNo, _: FileHandle, _: bool, reply: ReplyEmpty) {
        reply.ok();
    }

    fn statfs(&self, _: &Request, _: INodeNo, reply: ReplyStatfs) {
        // Some programs look for room before they write.
        let files = self.files.clone();
        self.later(async move {
            let (all, free) = blocks(files.space().await);
            reply.statfs(all, free, free, 0, 0, BLOCK, 255, BLOCK);
        });
    }
}

/// How many blocks there are and how many of them are free, in a place with
/// this much `room`, or in one that nothing is written to.
fn blocks(room: Option<Room>) -> (u64, u64) {
    let Some(room) = room.map(Room::complete) else {
        return (0, 0);
    };
    let free = room.free.unwrap_or(ROOM);
    let used = room.used.unwrap_or(0);
    let all = room.total.unwrap_or(free.saturating_add(used)).max(free);
    let size = u64::from(BLOCK);
    (all / size, free / size)
}

impl View {
    fn remove(&self, folder: INodeNo, name: &OsStr, is_folder: bool, reply: ReplyEmpty) {
        let (files, name) = (self.files.clone(), name.to_owned());
        self.later(async move {
            let removed = async {
                let folder = number(folder)?;
                files.remove(folder, text(&name)?, is_folder).await
            };
            end(reply, removed.await);
        });
    }
}

/// Resolve an empty mount point before contacting a source. Check again
/// after listing it, immediately before handing the path to FUSE.
///
/// # Errors
///
/// Refuses a missing, nonempty or symbolic-link mount point.
pub fn mount_point(at: &Path) -> io::Result<PathBuf> {
    // Strip a trailing slash, which otherwise makes lstat follow a link.
    let path = at.components().collect::<PathBuf>();
    let invalid = || {
        io::Error::other(
            "Choose an existing empty directory as the mount point, without a symbolic link.",
        )
    };
    let meta = path
        .symlink_metadata()
        .map_err(|e| io::Error::new(e.kind(), format!("{} {e}", invalid())))?;
    if !meta.is_dir() || std::fs::read_dir(&path)?.next().is_some() {
        return Err(invalid());
    }
    path.canonicalize()
}

/// Mounts a directory until the user unmounts it or interrupts mux.
/// The callback runs after the OS has accepted the mount.
///
/// # Errors
///
/// Returns an error if the folder is unsuitable or FUSE cannot mount it.
pub async fn serve(
    mounted: Mounted,
    at: &Path,
    allow_other: bool,
    ready: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let at = mount_point(at)?;
    let done = Arc::new(Notify::new());
    let access = if mounted.keeper.is_some() {
        MountOption::RW
    } else {
        MountOption::RO
    };
    let view = View::new(mounted, done.clone())?;
    let (files, doing) = (view.files.clone(), view.doing.clone());
    let mut config = Config::default();
    if allow_other {
        config.acl = fuser::SessionACL::All;
    }
    config.mount_options = vec![
        access,
        MountOption::NoDev,
        MountOption::NoSuid,
        MountOption::NoExec,
        MountOption::FSName("mux".to_owned()),
    ];
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mount = tokio::task::spawn_blocking(move || fuser::spawn_mount(view, at, &config))
        .await?
        .map_err(|error| {
            #[cfg(target_os = "linux")]
            let hint = "Check access to /dev/fuse and install fusermount3";
            #[cfg(target_os = "macos")]
            let hint = "Use macOS 27 or later and enable the macFUSE 5.5 or later FSKit extension in System Settings";
            io::Error::new(error.kind(), format!("Mount failed. {hint}. {error}"))
        })?;
    let announced = ready();
    // If the receiving process closed its pipe, unmount before reporting
    // the write error. Never leave a detached mount behind.
    let stopped = announced.is_ok()
        && tokio::select! {
            () = done.notified() => true,
            _ = interrupt.recv() => false,
            _ = term.recv() => false,
        };
    let mut ended = tokio::task::spawn_blocking(move || {
        if stopped {
            mount.join()
        } else {
            mount.umount_and_join()
        }
    })
    .await?;
    // Nobody finds the mount any more. Whoever has a file in it open can go
    // on, and what they write is to be saved.
    let goes_on = ended.is_err() && files.is_written_to();
    let mut whole = pin!(async {
        if goes_on {
            done.notified().await;
        }
        drop(doing.write().await);
    });
    let is_whole = if let Ok(()) = tokio::time::timeout(PATIENCE, whole.as_mut()).await {
        true
    } else {
        tracing::warn!(
            "a file is still being written to or saved. mux ends when that is done. Interrupt it \
             again to stop now."
        );
        tokio::select! {
            () = whole => true,
            _ = interrupt.recv() => false,
            _ = term.recv() => false,
        }
    };
    if goes_on && is_whole {
        ended = Ok(());
    }
    files.end_all(is_whole).await;
    ended.and(announced)
}

#[cfg(test)]
mod tests;
