use super::io;
use crate::error::{Error, Result};
use model::artifact::Owners;
use model::artifact::path::{depth, is_safe_target};
use model::artifact::{
    Artifact, Attributes, Entry, EntryKind, EntryMetadata, HardLink, Hash, Manifest,
    PERMISSION_BITS, Tree, is_part_name, to_usize,
};
use model::filter::{Ownership, Selection};
use model::mirror::TRASH;
use rayon::prelude::*;
use std::fs::File;
use std::path::{Path, PathBuf};

/// The result of hashing a local file or directory.
#[derive(Debug)]
pub struct Indexed {
    /// The artifact describing what was hashed.
    pub artifact: Artifact,
    /// Canonical path of the file or directory that was indexed.
    pub root: PathBuf,
    /// Entries that were left out: sockets, devices and the like, links that
    /// point outside the tree, and part files left by a download that has
    /// not finished.
    pub skipped: usize,
}

/// Something found on disk, and how the manifest will describe it.
struct Source {
    path: PathBuf,
    entry: Entry,
    metadata: EntryMetadata,
    #[cfg(unix)]
    identity: Option<(u64, u64)>,
}

impl Source {
    fn new(path: PathBuf, entry_path: String, kind: EntryKind, found: &std::fs::Metadata) -> Self {
        // A link's own permissions and time mean nothing and are not
        // restored, so they are recorded the same everywhere.
        let metadata = match kind {
            EntryKind::Symlink { .. } => EntryMetadata {
                mode: PERMISSION_BITS,
                modified: None,
            },
            EntryKind::File { .. } | EntryKind::Directory => EntryMetadata {
                mode: io::mode_of(found),
                modified: io::modified_of(found),
            },
        };
        Self {
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (found.is_file() && found.nlink() > 1).then(|| (found.dev(), found.ino()))
            },
            path,
            entry: Entry {
                path: entry_path,
                kind,
            },
            metadata,
        }
    }
}

// Only selected names participate. Neither device nor inode goes on the wire.
#[cfg(unix)]
fn hard_links(sources: &[Source], selection: &Selection) -> Result<Vec<HardLink>> {
    let mut links = Vec::new();
    if selection.hard_links {
        let mut first = std::collections::HashMap::new();
        for (i, source) in sources.iter().enumerate() {
            let Some(identity) = source.identity else {
                continue;
            };
            let alias = u32::try_from(i).map_err(|_| {
                unsupported(&source.path, "has too many entries to record hard links")
            })?;
            let target = *first.entry(identity).or_insert(alias);
            if target != alias {
                links.push(HardLink { alias, target });
            }
        }
    }
    Ok(links)
}

#[cfg(not(unix))]
fn hard_links(_: &[Source], selection: &Selection) -> Result<Vec<HardLink>> {
    if selection.hard_links {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Hard-link detection requires Unix. Omit --preserve hard-links.",
        )
        .into());
    }
    Ok(Vec::new())
}

fn owners(sources: &[Source], selection: &Selection) -> Result<Option<Owners>> {
    if selection.owner == Ownership::Omit {
        return Ok(None);
    }
    let mut rows = Vec::with_capacity(sources.len());
    for source in sources {
        if matches!(source.entry.kind, EntryKind::Symlink { .. }) {
            rows.push(None);
        } else {
            let meta = if selection.follow_links {
                source.path.metadata()?
            } else {
                source.path.symlink_metadata()?
            };
            if meta.is_symlink() {
                return Err(unsupported(
                    &source.path,
                    "changed during the scan. Retry the copy",
                ));
            }
            rows.push(Some(crate::owner::record(
                &meta,
                selection.owner == Ownership::Record,
            )?));
        }
    }
    Ok(Some(Owners(rows)))
}

fn acls(sources: &[Source], selection: &Selection) -> Result<Option<model::artifact::Acls>> {
    let Some(kind) = selection.acls else {
        return Ok(None);
    };
    if Some(kind) != crate::native_acl() {
        return Err(std::io::Error::other("Choose a native ACL format.").into());
    }
    let mut table = model::artifact::Acls::new(kind);
    for (i, source) in sources.iter().enumerate() {
        if matches!(source.entry.kind, EntryKind::Symlink { .. }) {
            continue;
        }
        let path = if selection.follow_links {
            source.path.canonicalize()?
        } else {
            source.path.clone()
        };
        let row = crate::acl::read(&path, source.entry.kind == EntryKind::Directory)?;
        if !row.access.is_empty() || !row.defaults.is_empty() {
            table.push(
                u32::try_from(i)
                    .map_err(|_| unsupported(&path, "has too many entries to record ACLs"))?,
                row,
            )?;
        }
    }
    Ok(Some(table))
}

fn attributes(sources: &[Source], selection: &Selection) -> Result<Option<Attributes>> {
    if !selection.xattrs {
        return Ok(None);
    }
    let mut table = Attributes::default();
    for (i, source) in sources.iter().enumerate() {
        if !matches!(source.entry.kind, EntryKind::Symlink { .. }) {
            let entry = u32::try_from(i).map_err(|_| {
                unsupported(&source.path, "has too many entries to record attributes")
            })?;
            crate::attrs::read(&source.path, entry, &mut table)?;
        }
    }
    Ok(Some(table))
}

/// Hashes `path` into an artifact without copying any data.
///
/// Files, directories and links are recorded, with their permissions and
/// the time each was last changed. A link is recorded as a link and is not
/// followed.
///
/// `on_bytes` is called from worker threads with the size of each chunk as it
/// is hashed.
///
/// # Errors
///
/// Returns an error if the path cannot be read, is neither a file nor a directory, or contains
/// a name that a manifest cannot hold, such as one that is not UTF-8.
pub fn index(path: &Path, chunk_size: u32, on_bytes: &(dyn Fn(u64) + Sync)) -> Result<Indexed> {
    index_filtered(path, chunk_size, on_bytes, &mut Selection::default())
}

/// Hashes only the selected entries of a folder.
/// Excluded directories are never opened.
///
/// # Errors
///
/// As for [`index`] on the selected paths.
pub fn index_filtered(
    path: &Path,
    chunk_size: u32,
    on_bytes: &(dyn Fn(u64) + Sync),
    selection: &mut Selection,
) -> Result<Indexed> {
    let (root, name) = named(path)?;
    let (sources, skipped, _) = walk(&root, selection)?;
    let acls = acls(&sources, selection)?;
    let owners = owners(&sources, selection)?;
    let links = hard_links(&sources, selection)?;
    let attrs = attributes(&sources, selection)?;

    let per_file: Vec<Vec<Hash>> = sources
        .par_iter()
        .map(|source| match source.entry.kind {
            EntryKind::File { size } => hash_file(&source.path, size, chunk_size, on_bytes),
            EntryKind::Directory | EntryKind::Symlink { .. } => Ok(Vec::new()),
        })
        .collect::<Result<_>>()?;

    let manifest = Manifest::new(
        name,
        chunk_size,
        sources
            .into_iter()
            .map(|source| (source.entry, source.metadata))
            .collect(),
        per_file.into_iter().flatten().collect(),
    );
    Ok(Indexed {
        artifact: Artifact::with_acls(manifest, links, attrs, owners, acls)?,
        root,
        skipped,
    })
}

/// What is at a path, without the digest of any of it.
#[derive(Debug)]
pub struct Scanned {
    /// The files, directories and links that were found.
    pub tree: Tree,
    /// Canonical path of the file or directory that was looked at.
    pub root: PathBuf,
    /// Entries that were left out, as [`Indexed::skipped`] counts them.
    pub skipped: usize,
    /// How many of those were regular mux part files.
    pub unfinished: usize,
}

/// Looks at what is at `path` and reads none of it: the files, directories
/// and links, with their sizes, permissions and times, as [`index`] records
/// them.
///
/// # Errors
///
/// As for [`index`].
pub fn scan(path: &Path, chunk_size: u32) -> Result<Scanned> {
    scan_filtered(path, chunk_size, &mut Selection::default())
}

/// Describes only the selected entries of a folder.
/// Excluded directories are never opened.
///
/// # Errors
///
/// As for [`scan`] on the selected paths.
pub fn scan_filtered(path: &Path, chunk_size: u32, selection: &mut Selection) -> Result<Scanned> {
    let (root, name) = named(path)?;
    let (sources, skipped, unfinished) = walk(&root, selection)?;
    let acls = acls(&sources, selection)?;
    let owners = owners(&sources, selection)?;
    let links = hard_links(&sources, selection)?;
    let attrs = attributes(&sources, selection)?;
    let entries = sources
        .into_iter()
        .map(|source| (source.entry, source.metadata))
        .collect();
    Ok(Scanned {
        tree: Tree::new(name, chunk_size, entries)?
            .with_hard_links(links)?
            .with_attributes(attrs)?
            .with_owners(owners)?
            .with_acls(acls)?,
        root,
        skipped,
        unfinished,
    })
}

/// Looks at what lies in one folder, `inside` in `root`, and in none of the
/// folders in it. They are found as if they were empty. The tree is that of
/// `root`: with the folders on the way, each of which has to be one, and no
/// link to one.
///
/// # Errors
///
/// As for [`scan`], and if `inside` is no folder.
pub(crate) fn scan_inside(root: &Path, inside: &str, chunk_size: u32) -> Result<Scanned> {
    let (root, name) = named(root)?;
    let mut walked = Walked::default();
    let mut directory = root.clone();
    let mut path = String::new();
    for name in std::iter::once("").chain(inside.split('/').filter(|name| !name.is_empty())) {
        if !name.is_empty() {
            directory.push(name);
            path.push_str(if path.is_empty() { "" } else { "/" });
            path.push_str(name);
        }
        let found = directory.symlink_metadata()?;
        if !found.is_dir() {
            return Err(std::io::Error::from(std::io::ErrorKind::NotADirectory).into());
        }
        let kind = EntryKind::Directory;
        let source = Source::new(directory.clone(), path.clone(), kind, &found);
        walked.sources.push(source);
    }
    let selection = &mut Selection::default();
    walked.list(&root, &directory, &[], selection, &mut Vec::new())?;
    let (sources, skipped, unfinished) = walked.in_order();
    let entries = sources
        .into_iter()
        .map(|source| (source.entry, source.metadata))
        .collect();
    Ok(Scanned {
        tree: Tree::new(name, chunk_size, entries)?,
        root,
        skipped,
        unfinished,
    })
}

/// `tree` as a folder on this system keeps it.
///
/// A sync compares what a source holds with what is found on disk. What
/// this system has no way to keep would be found different every time, and
/// no sync could make the difference go away. So it is put here as it will
/// be found: on a system that is not Unix, of a file's permissions only
/// whether it may be written, and of a directory neither its permissions
/// nor its time. On Unix the tree is as it was.
///
/// # Errors
///
/// Returns an error only if `tree` is not a tree, which it is.
pub fn as_kept(tree: &Tree) -> Result<Tree> {
    as_kept_under(tree, tree.name())
}

/// The tree as this system keeps it, stored under a new root name.
///
/// # Errors
///
/// Returns an error if the destination name cannot be used.
pub fn as_kept_under(tree: &Tree, name: &str) -> Result<Tree> {
    let entries = tree
        .entries()
        .iter()
        .zip(tree.recorded())
        .map(|(entry, &recorded)| (entry.clone(), io::as_kept(&entry.kind, recorded)))
        .collect();
    Ok(Tree::new(name, tree.chunk_size(), entries)?
        .with_hard_links(tree.hard_links().to_vec())?
        .with_attributes(tree.attributes().cloned())?
        .with_owners(tree.owners().cloned())?
        .with_acls(tree.acls().cloned())?)
}

/// The canonical form of `path`, and the name of what is there.
fn named(path: &Path) -> Result<(PathBuf, String)> {
    let root = path.canonicalize()?;
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| unsupported(&root, "has no usable UTF-8 name"))?
        .to_owned();
    Ok((root, name))
}

/// Total size in bytes of the regular files under `path`, for progress bars.
///
/// # Errors
///
/// Returns an error if the path, or anything under it, cannot be read.
pub fn measure(path: &Path) -> Result<u64> {
    measure_filtered(path, &mut Selection::default())
}

/// Counts bytes in the selected entries of a folder.
/// Excluded directories are never opened.
///
/// # Errors
///
/// As for [`measure`] on the selected paths.
pub fn measure_filtered(path: &Path, selection: &mut Selection) -> Result<u64> {
    let (sources, _, _) = walk(&path.canonicalize()?, selection)?;
    Ok(sources.iter().map(|source| source.entry.size()).sum())
}

/// Everything at and under `root` that a manifest records, the root first
/// and the rest in path order, and the number of things left out.
fn walk(root: &Path, selection: &mut Selection) -> Result<(Vec<Source>, usize, usize)> {
    let found = std::fs::metadata(root)?;
    let kind = if found.is_dir() {
        EntryKind::Directory
    } else if found.is_file() {
        EntryKind::File { size: found.len() }
    } else {
        return Err(unsupported(root, "is not a regular file or directory"));
    };
    let mut walked = Walked {
        sources: vec![Source::new(root.to_owned(), String::new(), kind, &found)],
        ..Walked::default()
    };
    if found.is_dir() {
        // Decide in the parent, before asking the OS to open a directory.
        let mut pending = vec![(root.to_owned(), vec![root.to_owned()])];
        while let Some((directory, ancestors)) = pending.pop() {
            walked.list(root, &directory, &ancestors, selection, &mut pending)?;
        }
    }
    Ok(walked.in_order())
}

/// What was found on the way through a folder.
#[derive(Default)]
struct Walked {
    sources: Vec<Source>,
    skipped: usize,
    unfinished: usize,
}

impl Walked {
    /// The root, the rest in path order, and the number of things left out.
    fn in_order(mut self) -> (Vec<Source>, usize, usize) {
        self.sources[1..].sort_by(|a, b| a.entry.path.cmp(&b.entry.path));
        (self.sources, self.skipped, self.unfinished)
    }

    /// Lists what is in one `directory`. The directories in it that are to
    /// be looked into are put into `pending`, each with its ancestors.
    fn list(
        &mut self,
        root: &Path,
        directory: &Path,
        ancestors: &[PathBuf],
        selection: &mut Selection,
        pending: &mut Vec<(PathBuf, Vec<PathBuf>)>,
    ) -> Result<()> {
        let dir_meta = if selection.follow_links {
            std::fs::metadata(directory)?
        } else {
            directory.symlink_metadata()?
        };
        if !dir_meta.is_dir() {
            return Err(unsupported(
                directory,
                "changed while being listed. Try again",
            ));
        }
        for item in std::fs::read_dir(directory)? {
            let entry = item?;
            let file_type = entry.file_type()?;
            let is_trash = directory == root && entry.file_name() == TRASH;
            if is_trash && selection.leftovers.is_none() {
                continue;
            }
            let on_disk = entry.path();
            let path = relative_path(root, &on_disk)?;
            // Directory-only rules can depend on the link's target type.
            let follow = selection.follow_links && file_type.is_symlink();
            if (!follow || selection.rules.excludes(&path, true))
                && selection.skip(&path, file_type.is_dir())
            {
                continue;
            }
            if entry.file_name().to_str().is_some_and(is_part_name) {
                self.skipped += 1;
                self.unfinished += usize::from(file_type.is_file());
                selection.leave_over(&path);
                continue;
            }
            // Asked of the file system directly, not taken from the walk. On
            // Windows the walk hands back what the parent directory has on
            // record for the entry, which can be out of date for a moment after
            // the entry changes.
            let found = if follow {
                let target = link_metadata(&on_disk)?;
                if selection.skip(&path, target.is_dir()) {
                    continue;
                }
                target
            } else {
                std::fs::symlink_metadata(&on_disk)?
            };
            let kind = if found.is_dir() {
                if selection.looks_into(&path) {
                    let next = next_ancestors(&on_disk, ancestors, selection.follow_links)?;
                    pending.push((on_disk.clone(), next));
                }
                EntryKind::Directory
            } else if found.is_file() {
                if selection.skip_file(&path, found.len(), io::modified_of(&found)) {
                    continue;
                }
                EntryKind::File { size: found.len() }
            } else if !follow && let Some(target) = link_target(&on_disk, &path) {
                EntryKind::Symlink { target }
            } else {
                self.skipped += 1;
                selection.leave_over(&path);
                continue;
            };
            self.sources.push(Source::new(on_disk, path, kind, &found));
        }
        Ok(())
    }
}

fn relative_path(root: &Path, on_disk: &Path) -> Result<String> {
    let relative = on_disk
        .strip_prefix(root)
        .map_err(|_| unsupported(on_disk, "is outside the indexed directory"))?;
    let names: Vec<&str> = relative
        .iter()
        .map(|c| c.to_str())
        .collect::<Option<_>>()
        .ok_or_else(|| unsupported(on_disk, "has a non-UTF-8 name"))?;
    Ok(names.join("/"))
}

fn next_ancestors(dir: &Path, ancestors: &[PathBuf], track: bool) -> Result<Vec<PathBuf>> {
    if !track {
        return Ok(Vec::new());
    }
    let canon = dir.canonicalize()?;
    if ancestors.contains(&canon) {
        return Err(unsupported(
            dir,
            "is a symbolic link loop. Remove the cycle or omit --copy-links",
        ));
    }
    let mut next = ancestors.to_vec();
    next.push(canon);
    Ok(next)
}

fn link_metadata(on_disk: &Path) -> Result<std::fs::Metadata> {
    match std::fs::metadata(on_disk) {
        Ok(meta) => Ok(meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(unsupported(
            on_disk,
            "is a broken symbolic link. Fix its target or omit --copy-links",
        )),
        Err(e) => Err(e.into()),
    }
}

/// Where the link at `on_disk` points, if it is a link whose target stays
/// inside the tree. `path` is the link's own path in the manifest.
fn link_target(on_disk: &Path, path: &str) -> Option<String> {
    let target = std::fs::read_link(on_disk).ok()?;
    let target = target.to_str()?;
    // Windows writes a relative target with its own separator.
    #[cfg(windows)]
    let target = target.replace('\\', "/");
    is_safe_target(target.as_bytes(), depth(path.as_bytes())).then(|| target.to_owned())
}

fn hash_file(
    path: &Path,
    size: u64,
    chunk_size: u32,
    on_bytes: &(dyn Fn(u64) + Sync),
) -> Result<Vec<Hash>> {
    let chunk_size = u64::from(chunk_size);
    let file = File::open(path)?;
    (0..size.div_ceil(chunk_size))
        .into_par_iter()
        .map_init(Vec::new, |buf: &mut Vec<u8>, index| {
            let offset = index * chunk_size;
            let len = (size - offset).min(chunk_size);
            buf.resize(to_usize(len), 0);
            io::read_exact_at(&file, buf, offset)?;
            on_bytes(len);
            Ok(Hash::of(buf))
        })
        .collect()
}

fn unsupported(path: &Path, reason: &str) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("{} {reason}", path.display()),
    ))
}
