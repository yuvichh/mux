//! A read-only view of a source. Directory contents and inode numbers are
//! fixed at mount time. Bytes are read on demand through the source.

use fuser::{
    AccessFlags, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, Generation, INodeNo,
    LockOwner, MountOption, OpenFlags, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty,
    ReplyEntry, Request,
};
use model::artifact::{EntryKind, Tree};
use model::place::Source;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::runtime::Handle;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Notify;

const TTL: Duration = Duration::from_secs(1);

/// Each lookup is relative to an already open directory. A path changed
/// into a link after the listing must not redirect a mounted read.
pub(super) fn open_below(root: &File, entry: &model::artifact::Entry) -> io::Result<File> {
    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::Mode;
    let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;
    let mut path = entry.path.rsplitn(2, '/');
    let name = path.next().unwrap_or_default();
    let mut parent = root.try_clone()?;
    if let Some(dir) = path.next() {
        for component in dir.split('/') {
            parent = openat(
                &parent,
                component,
                flags | OFlag::O_DIRECTORY,
                Mode::empty(),
            )?
            .into();
        }
    }
    let file = File::from(openat(&parent, name, flags, Mode::empty())?);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != entry.size() {
        return Err(io::Error::other(
            "The file changed. Remount the folder to refresh it.",
        ));
    }
    Ok(file)
}

struct View {
    tree: Arc<Tree>,
    source: Arc<dyn Source>,
    runtime: Handle,
    done: Arc<Notify>,
    children: HashMap<usize, Vec<usize>>,
    parent: Vec<usize>,
}

fn inode(i: usize) -> INodeNo {
    INodeNo(i as u64 + 1)
}

fn index(ino: INodeNo) -> Option<usize> {
    usize::try_from(ino.0.checked_sub(1)?).ok()
}

impl View {
    fn new(tree: Arc<Tree>, source: Arc<dyn Source>, done: Arc<Notify>) -> io::Result<Self> {
        if tree.is_file() || !source.capabilities().random_access {
            return Err(io::Error::other(
                "Mount a folder that supports range reads. Use cp for a single file.",
            ));
        }
        let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut parent = vec![0];
        let mut folders = HashMap::from([("", 0)]);
        for (i, entry) in tree.entries().iter().enumerate().skip(1) {
            let dir = entry.path.rsplit_once('/').map_or("", |(path, _)| path);
            let up = *folders.get(dir).ok_or_else(|| {
                io::Error::other("Source directory is missing. Rescan the source.")
            })?;
            parent.push(up);
            children.entry(up).or_default().push(i);
            if entry.kind == EntryKind::Directory {
                folders.insert(&entry.path, i);
            }
        }
        let view = Self {
            tree,
            source,
            children,
            parent,
            done,
            runtime: Handle::current(),
        };
        for (i, entry) in view.tree.entries().iter().enumerate() {
            if let EntryKind::Symlink { target } = &entry.kind
                && !view.link_stays_inside(view.parent[i], target)
            {
                return Err(io::Error::other(format!(
                    "Link {:?} leaves the mount or follows too many links. Fix it before mounting.",
                    entry.path
                )));
            }
        }
        Ok(view)
    }

    /// The kernel expands each link before walking the rest of the path.
    /// A link to a parent can make a later `..` cross the mount boundary
    /// even when both link targets pass the individual manifest checks.
    fn link_stays_inside(&self, mut dir: usize, target: &str) -> bool {
        let mut paths = vec![target.split('/')];
        let mut followed = 1;
        while let Some(path) = paths.last_mut() {
            let Some(name) = path.next() else {
                paths.pop();
                continue;
            };
            if name == ".." {
                if dir == 0 {
                    return false;
                }
                dir = self.parent[dir];
                continue;
            }
            let Some(next) = self.child(dir, name) else {
                // A dangling link cannot traverse the rest of its path.
                return true;
            };
            match &self.tree.entries()[next].kind {
                EntryKind::Directory => dir = next,
                EntryKind::File { .. } => return true,
                EntryKind::Symlink { target } => {
                    // Bound cycles and long chains as Linux does.
                    if followed >= 40 {
                        return false;
                    }
                    followed += 1;
                    paths.push(target.split('/'));
                }
            }
        }
        true
    }

    fn attr(&self, req: &Request, i: usize) -> Option<FileAttr> {
        let entry = self.tree.entries().get(i)?;
        let time = self
            .tree
            .metadata(i)?
            .modified
            .and_then(super::io::system_time)
            .unwrap_or(UNIX_EPOCH);
        let kind = self.kind(i);
        let size = match &entry.kind {
            EntryKind::Symlink { target } => target.len() as u64,
            _ => entry.size(),
        };
        let dir = kind == FileType::Directory;
        Some(FileAttr {
            ino: inode(i),
            size,
            blocks: size.div_ceil(512),
            kind,
            atime: time,
            mtime: time,
            ctime: time,
            crtime: time,
            perm: if dir { 0o500 } else { 0o400 },
            nlink: if dir { 2 } else { 1 },
            uid: req.uid().unwrap_or_default(),
            gid: req.gid().unwrap_or_default(),
            rdev: 0,
            flags: 0,
            blksize: 4096,
        })
    }

    fn name(&self, i: usize) -> &str {
        let path = &self.tree.entries()[i].path;
        path.rsplit('/').next().unwrap_or(path)
    }

    fn kind(&self, i: usize) -> FileType {
        match self.tree.entries()[i].kind {
            EntryKind::Directory => FileType::Directory,
            EntryKind::File { .. } => FileType::RegularFile,
            EntryKind::Symlink { .. } => FileType::Symlink,
        }
    }

    fn child(&self, parent: usize, name: &str) -> Option<usize> {
        let children = self.children.get(&parent)?;
        let at = children
            .binary_search_by(|&i| self.name(i).cmp(name))
            .ok()?;
        children.get(at).copied()
    }

    async fn bytes(&self, ino: INodeNo, offset: u64, size: u32) -> Result<Vec<u8>, Errno> {
        let i = index(ino).ok_or(Errno::ENOENT)?;
        let entry = self.tree.entries().get(i).ok_or(Errno::ENOENT)?;
        if !entry.is_file() {
            return Err(Errno::EISDIR);
        }
        let left = entry.size().saturating_sub(offset);
        let len = size.min(u32::try_from(left).unwrap_or(u32::MAX));
        if len == 0 {
            return Ok(Vec::new());
        }
        self.source
            .read(i, offset, len)
            .await
            .map_err(|_| Errno::EIO)
    }
}

impl Filesystem for View {
    fn destroy(&self) {
        self.done.notify_one();
    }
    fn lookup(&self, req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let attr = index(parent)
            .and_then(|p| self.child(p, name.to_str()?))
            .and_then(|i| self.attr(req, i));
        match attr {
            Some(attr) => reply.entry(&TTL, &attr, Generation(0)),
            None => reply.error(Errno::ENOENT),
        }
    }
    fn getattr(&self, req: &Request, ino: INodeNo, _: Option<FileHandle>, reply: ReplyAttr) {
        match index(ino).and_then(|i| self.attr(req, i)) {
            Some(attr) => reply.attr(&TTL, &attr),
            None => reply.error(Errno::ENOENT),
        }
    }
    fn access(&self, _: &Request, ino: INodeNo, mask: AccessFlags, reply: ReplyEmpty) {
        let Some(entry) = index(ino).and_then(|i| self.tree.entries().get(i)) else {
            return reply.error(Errno::ENOENT);
        };
        if mask.contains(AccessFlags::W_OK) {
            reply.error(Errno::EROFS);
        } else if mask.contains(AccessFlags::X_OK) && entry.is_file() {
            reply.error(Errno::EACCES);
        } else {
            reply.ok();
        }
    }
    fn readlink(&self, _: &Request, ino: INodeNo, reply: ReplyData) {
        match index(ino)
            .and_then(|i| self.tree.entries().get(i))
            .map(|e| &e.kind)
        {
            Some(EntryKind::Symlink { target }) => reply.data(target.as_bytes()),
            _ => reply.error(Errno::EINVAL),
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
        match self.runtime.block_on(self.bytes(ino, offset, size)) {
            Ok(bytes) => reply.data(&bytes),
            Err(e) => reply.error(e),
        }
    }
    fn readdir(
        &self,
        _: &Request,
        ino: INodeNo,
        _: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let Some(i) = index(ino).filter(|&i| i < self.parent.len()) else {
            return reply.error(Errno::ENOENT);
        };
        if self.kind(i) != FileType::Directory {
            return reply.error(Errno::ENOTDIR);
        }
        let dots = [(i, "."), (self.parent[i], "..")];
        let children = self
            .children
            .get(&i)
            .into_iter()
            .flatten()
            .map(|&child| (child, self.name(child)));
        for (at, (child, name)) in dots
            .into_iter()
            .chain(children)
            .enumerate()
            .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        {
            if reply.add(inode(child), at as u64 + 1, self.kind(child), name) {
                break;
            }
        }
        reply.ok();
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
    tree: Arc<Tree>,
    source: Arc<dyn Source>,
    at: &Path,
    allow_other: bool,
    ready: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let at = mount_point(at)?;
    let done = Arc::new(Notify::new());
    let view = View::new(tree, source, done.clone())?;
    let mut config = Config::default();
    if allow_other {
        config.acl = fuser::SessionACL::All;
    }
    config.mount_options = vec![
        MountOption::RO,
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
    tokio::task::spawn_blocking(move || {
        if stopped {
            mount.join()
        } else {
            mount.umount_and_join()
        }
    })
    .await??;
    announced
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Folder, scan};
    #[tokio::test]
    async fn the_mount_looks_up_children_and_reads_just_the_requested_range() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("sub")).unwrap();
        std::fs::write(tmp.path().join("sub/data"), b"abcdef").unwrap();
        let found = scan(tmp.path(), model::artifact::DEFAULT_CHUNK_SIZE).unwrap();
        let tree = Arc::new(found.tree);
        let source = Arc::new(Folder::for_mount(tree.clone(), found.root).unwrap());
        let view = View::new(tree, source, Arc::default()).unwrap();
        let dir = view.child(0, "sub").unwrap();
        let file = inode(view.child(dir, "data").unwrap());
        assert_eq!(view.child(0, "data"), None);
        assert_eq!(view.bytes(file, 1, 3).await.unwrap(), b"bcd");
        assert_eq!(view.bytes(file, 4, 8).await.unwrap(), b"ef");
        assert_eq!(view.bytes(file, 8, 1).await.unwrap(), b"");
        assert_eq!(view.bytes(inode(dir), 0, 1).await, Err(Errno::EISDIR));
        assert_eq!(view.bytes(INodeNo(0), 0, 1).await, Err(Errno::ENOENT));
        assert_eq!(
            view.bytes(INodeNo(u64::MAX), 0, 1).await,
            Err(Errno::ENOENT)
        );
    }
    #[tokio::test]
    async fn link_chains_cannot_lead_a_reader_out_of_the_mount() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("source");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("data"), b"inside").unwrap();
        symlink("..", root.join("sub/up")).unwrap();
        symlink("sub/up/data", root.join("safe")).unwrap();
        let mount = || {
            let found = scan(&root, model::artifact::DEFAULT_CHUNK_SIZE).unwrap();
            let tree = Arc::new(found.tree);
            let source = Arc::new(Folder::for_mount(tree.clone(), found.root).unwrap());
            View::new(tree, source, Arc::default())
        };
        assert!(mount().is_ok());
        symlink("sub/up/../outside", root.join("escape")).unwrap();
        assert!(mount().is_err());
        std::fs::remove_file(root.join("escape")).unwrap();
        symlink("loop", root.join("loop")).unwrap();
        assert!(mount().is_err());
    }
    #[tokio::test]
    async fn a_directory_changed_to_a_link_cannot_redirect_mounted_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("source");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/data"), b"inside").unwrap();
        let found = scan(&root, model::artifact::DEFAULT_CHUNK_SIZE).unwrap();
        let tree = Arc::new(found.tree);
        let source = Arc::new(Folder::for_mount(tree.clone(), found.root).unwrap());
        let view = View::new(tree, source, Arc::default()).unwrap();
        let file = inode(view.child(view.child(0, "sub").unwrap(), "data").unwrap());
        let outside = tmp.path().join("unrelated");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("data"), b"secret").unwrap();
        std::fs::rename(root.join("sub"), root.join("saved")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
        assert_eq!(view.bytes(file, 0, 6).await, Err(Errno::EIO));
    }
}
