//! Making a folder hold what a source holds.
//!
//! [`mirror`] decides what to do at each path. Local and remote
//! destinations share the planner and transfer engine. In two-way mode
//! the last successful comparison determines which files can be replaced.

use crate::artifact::{Artifact, DEFAULT_CHUNK_SIZE, EntryKind, Hash, Timestamp, Tree};
use crate::filter::{Rules, Selection};
use crate::mirror::{self, Compare, Match, Plan, Step};
use crate::place::{Failure, Observer, Sink, Source};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(feature = "ssh", feature = "cloud"))]
mod remote;
#[cfg(any(feature = "ssh", feature = "cloud"))]
pub use remote::Destination;
mod moves;
mod pair;
mod watch;
use crate::store::{self, Folder, Trash};
use crate::swarm::{self, Found, Node, Ticket};
use crate::{engine, engine::Copied};
pub use pair::{ConflictBatch, Pair, PairState};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
pub use watch::watch;

/// How a sync is to be carried out.
#[derive(Debug, Clone)]
pub struct Options {
    /// Take away what the destination has and the source has not.
    pub remove: bool,
    /// Keep what is taken away or replaced in a trash folder inside the
    /// destination.
    pub trash: bool,
    /// Optional custom backup directory instead of `.mux-trash`.
    pub backup_dir: Option<String>,
    /// Optional suffix appended to backed-up file names (e.g. `.bak`).
    pub suffix: String,
    /// Go on though more than half of what the destination has would be
    /// removed.
    pub force: bool,
    /// How to compare files that exist on both sides.
    pub compare: Compare,
    /// Limits for the copying.
    pub limits: engine::Options,
}

/// What a sync would do: the two places as they are, and the step for
/// each path.
#[derive(Debug)]
pub struct Looked {
    /// Paths whose ACLs are incompatible or were not requested locally.
    pub skipped_acls: usize,
    /// The step for each path.
    pub plan: Plan,
    /// What the source holds, as this system keeps it. The plan's steps
    /// name its entries.
    pub wanted: Tree,
    /// What the destination holds, if it holds anything.
    pub was: Option<Tree>,
    /// Destination paths protected by filters, relative to the sync root.
    pub excluded: BTreeSet<String>,
    /// The destination, as a path from the root of the file system.
    destination: PathBuf,
    implicit_directories: bool,
}

impl Looked {
    /// Why this sync is not to be carried out, if a rule forbids it. With
    /// `force`, removing more than half of what is there is allowed.
    pub fn stopped(&self, force: bool) -> Option<String> {
        let to = self.destination.display();
        let was = self.was.as_ref()?;
        if was.is_file() != self.wanted.is_file() {
            let kind = |tree: &Tree| if tree.is_file() { "a file" } else { "a folder" };
            return Some(format!(
                "the source is {} and {to} is {}: sync a file with a file, or a folder with a \
                 folder",
                kind(&self.wanted),
                kind(was),
            ));
        }
        let had = if self.implicit_directories {
            was.entries()
                .iter()
                .skip(1)
                .filter(|entry| entry.is_file())
                .count()
        } else {
            was.entries().len().saturating_sub(1)
        };
        (self.plan.removes_most_of(had) && !force).then(|| {
            format!(
                "this would remove {} of the {} things in {to}, which is more than half. If \
                 the source is what it should be, say so with --force.",
                self.plan.count(Step::Remove),
                had,
            )
        })
    }
}

/// What a sync did.
#[derive(Debug)]
pub struct Synced {
    /// What there was to do.
    pub looked: Looked,
    /// What was copied. `None` if nothing had to be.
    pub copied: Option<Copied>,
    /// Where what was taken away or replaced was put, if anything was.
    pub trash: Option<PathBuf>,
    /// Provider-returned validators (for example cloud `ETags`) for files
    /// written in this run, keyed by relative path.
    pub validators: BTreeMap<String, Vec<u8>>,
}

/// Why a sync was not carried out.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A rule stopped it before anything was changed. The text says which,
    /// and what to do.
    #[error("{0}")]
    Stopped(String),
    /// The source could not be looked at, or the copying failed.
    #[error(transparent)]
    Copy(#[from] engine::Error),
    /// The destination could not be looked at.
    #[error(transparent)]
    Scan(#[from] store::Error),
    /// Something at the destination could not be moved, removed or changed.
    #[error("cannot change {}: {source}", path.display())]
    Change {
        /// What could not be changed.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
}

/// Looks at what `sources` hold and at what `destination` holds, and works
/// out what a sync would do. Nothing is changed.
///
/// The destination is the folder, or the file, that is made to match: it
/// is not a folder to put a copy in. With `remove` unset, nothing that the
/// destination has and the source has not is to be taken away.
///
/// # Errors
///
/// Returns an error if either place cannot be looked at.
pub async fn look(
    sources: &[Arc<dyn Source>],
    destination: &Path,
    remove: bool,
) -> Result<Looked, Error> {
    Input::places(sources).look(destination, remove).await
}

/// Makes `destination` hold what `sources` hold. Each source holds the
/// same files, as for [`engine::copy`].
///
/// # Errors
///
/// Returns [`Error::Stopped`] if a rule forbids the sync, before anything
/// is changed, and the other errors if it fails part of the way. A sync
/// that failed is carried on with by running it again.
pub async fn sync(
    sources: Vec<Arc<dyn Source>>,
    destination: &Path,
    options: &Options,
    observer: Observer,
) -> Result<Synced, Error> {
    Input::places(&sources)
        .sync(destination, options, observer, |_| {})
        .await
}

/// A source of a one-way sync, with the verified snapshot for a ticket.
#[derive(Debug)]
pub struct Input<'a> {
    source: SourceOfSync<'a>,
    preserve_links: bool,
    preserve_owner: bool,
    preserve_acls: bool,
    selected: Option<pair::Selection<'a>>,
    protected: Rules,
    moves: Moves,
}

/// What becomes of a file that was moved in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moves {
    /// It is moved at the destination too.
    There,
    /// It is sent again, and what was there is taken away.
    Not,
}

#[derive(Debug)]
enum SourceOfSync<'a> {
    Places(&'a [Arc<dyn Source>]),
    Ticket {
        node: &'a Arc<Node>,
        ticket: &'a Ticket,
        found: Found,
    },
}

impl<'a> Input<'a> {
    /// Reads from one or more ordinary sources that hold the same files.
    pub fn places(sources: &'a [Arc<dyn Source>]) -> Self {
        Self {
            source: SourceOfSync::Places(sources),
            preserve_links: false,
            preserve_owner: false,
            preserve_acls: false,
            selected: None,
            protected: Rules::default(),
            moves: Moves::There,
        }
    }

    /// Apply these rules when inspecting a local destination.
    #[must_use]
    pub fn protect(mut self, rules: &Rules) -> Self {
        self.protected = rules.clone();
        self
    }

    /// Compare inode groups even after the last source link was split.
    #[must_use]
    pub fn preserve_links(mut self, enabled: bool) -> Self {
        self.preserve_links = enabled;
        self
    }

    /// Restore source ownership where permitted by the receiver.
    #[must_use]
    pub fn preserve_owner(mut self, enabled: bool) -> Self {
        self.preserve_owner = enabled;
        self
    }

    /// Apply access control lists from compatible sources.
    #[must_use]
    pub fn preserve_acls(mut self, enabled: bool) -> Self {
        self.preserve_acls = enabled;
        self
    }

    /// Finds the snapshot a ticket identifies and verifies its manifest.
    ///
    /// # Errors
    ///
    /// Returns an error if no peer can supply that manifest.
    pub async fn ticket(node: &'a Arc<Node>, ticket: &'a Ticket) -> crate::Result<Self> {
        let found = swarm::find(node, ticket).await?;
        Ok(Self {
            source: SourceOfSync::Ticket {
                node,
                ticket,
                found,
            },
            preserve_links: false,
            preserve_owner: false,
            preserve_acls: false,
            selected: None,
            protected: Rules::default(),
            moves: Moves::There,
        })
    }

    /// Plans a sync into the exact destination without changing its contents.
    ///
    /// # Errors
    ///
    /// Returns an error if either place cannot be examined.
    pub async fn look(&self, destination: &Path, remove: bool) -> Result<Looked, Error> {
        self.look_with(destination, remove, Compare::default())
            .await
    }

    /// Plans a sync into the exact destination under explicit comparison rules.
    ///
    /// # Errors
    ///
    /// Returns an error if either place cannot be examined.
    pub async fn look_with(
        &self,
        destination: &Path,
        remove: bool,
        compare: Compare,
    ) -> Result<Looked, Error> {
        let destination = std::path::absolute(destination).map_err(|source| Error::Change {
            path: destination.to_owned(),
            source,
        })?;
        let Some(name) = destination.file_name() else {
            let said = format!("{} has no name to sync under", destination.display());
            return Err(Error::Stopped(said));
        };
        let name = name
            .to_str()
            .ok_or_else(|| {
                Error::Stopped(format!(
                    "{} has no usable UTF-8 name",
                    destination.display()
                ))
            })?
            .to_owned();
        // A trailing slash makes symlink_metadata follow a directory link on Unix.
        let destination = destination.with_file_name(&name);
        let (wanted, source_plan) = match &self.source {
            SourceOfSync::Places(sources) => {
                let plan = engine::plan(sources, Some(name), DEFAULT_CHUNK_SIZE)
                    .await
                    .map_err(engine::Error::from)?;
                (store::as_kept(&plan.tree)?, Some(plan))
            }
            SourceOfSync::Ticket { found, .. } => {
                (store::as_kept_under(found.artifact.tree(), &name)?, None)
            }
        };
        let wanted = self.local_metadata(wanted).await?;
        let selection = self.destination_selection(compare, &wanted)?;
        let links = selection.hard_links;
        let skipped_acls = wanted
            .acls()
            .filter(|_| selection.acls.is_none())
            .map_or(0, crate::artifact::Acls::count);
        let (was, excluded) = there(destination.clone(), selection).await?;
        let reserved = |tree: &Tree| {
            tree.entries()
                .iter()
                .any(|entry| entry.path.eq_ignore_ascii_case(mirror::TRASH))
        };
        if wanted.name().eq_ignore_ascii_case(mirror::TRASH)
            || reserved(&wanted)
            || was.as_ref().is_some_and(reserved)
        {
            return Err(Error::Stopped(format!(
                "{} is reserved for sync trash",
                mirror::TRASH
            )));
        }
        let mut plan = mirror::plan_with(&wanted, was.as_ref(), remove, compare);
        if compare.method == Match::Checksum
            && let Some(was_tree) = was.as_ref()
        {
            let candidates = plan.checksum_candidates(&wanted, Some(was_tree));
            if !candidates.is_empty() {
                let dest_folder = Folder::whole(Arc::new(was_tree.clone()), destination.clone());
                let matched = self
                    .verify_local_checksums(
                        source_plan.as_ref(),
                        &dest_folder,
                        was_tree,
                        &candidates,
                    )
                    .await?;
                plan.apply_checksums(&wanted, was_tree, &matched, true);
            }
        }
        if let Some(tree) = &was {
            plan.preserve_metadata(&wanted, tree);
        }
        if links && let Some(tree) = &was {
            plan.preserve_links(&wanted, tree).map_err(|path| {
                Error::Stopped(format!(
                    "A directory blocks the hard link at {path:?}. Move it aside or use --delete."
                ))
            })?;
        }
        self.select(&mut plan, &wanted, was.as_ref(), &excluded)
            .await?;
        if let Some(was) = &was {
            let source = (&wanted, source_plan.as_ref());
            self.recognise_here(&mut plan, source, was, &destination)
                .await?;
        }
        Ok(Looked {
            skipped_acls,
            plan,
            wanted,
            was,
            excluded,
            destination,
            implicit_directories: false,
        })
    }

    async fn local_metadata(&self, wanted: Tree) -> Result<Tree, Error> {
        if !self.preserve_owner {
            return Ok(wanted);
        }
        if wanted.owners().is_none() {
            return Err(Error::Stopped(
                "No ownership records. Ask the sender to use --preserve owner or omit the option."
                    .into(),
            ));
        }
        tokio::task::spawn_blocking(move || store::local_owners(wanted))
            .await
            .map_err(|e| Error::Scan(cut_short(&e)))?
            .map_err(Error::Scan)
    }

    fn destination_selection(&self, compare: Compare, wanted: &Tree) -> Result<Selection, Error> {
        let links = self.preserve_links || !wanted.hard_links().is_empty();
        let attrs = wanted.attributes().is_some();
        let owners = self.preserve_owner && wanted.owners().is_some();
        if self.preserve_acls && wanted.acls().is_none() {
            return Err(Error::Stopped(
                "No ACL records. Ask the sender to use --preserve acls or omit the option.".into(),
            ));
        }
        if (attrs || owners) && !cfg!(any(target_os = "linux", target_os = "macos")) {
            return Err(Error::Stopped(
                "Choose a local Linux or macOS destination to preserve this metadata.".into(),
            ));
        }
        if (links || attrs || owners || self.preserve_acls)
            && (!cfg!(unix)
                || compare.ignore_existing
                || compare.update
                || compare.method == Match::SizeOnly)
        {
            return Err(Error::Stopped("Use a local Unix destination and default comparison or --checksum to preserve metadata.".into()));
        }
        let mut selection = Selection::new(&self.protected);
        selection.hard_links = links;
        if wanted
            .acls()
            .is_some_and(|a| a.applies(self.preserve_acls, store::native_acl()))
        {
            selection.acls = store::native_acl();
        }
        selection.xattrs = attrs;
        if owners {
            selection.owner = crate::filter::Ownership::Compare;
        }
        Ok(selection)
    }

    async fn verify_local_checksums(
        &self,
        source_plan: Option<&engine::Plan>,
        dest: &Folder,
        was: &Tree,
        candidates: &[(usize, usize, usize)],
    ) -> Result<Vec<(usize, bool)>, Error> {
        let mut matched = Vec::with_capacity(candidates.len());
        match &self.source {
            SourceOfSync::Places(sources) => {
                let source = sources
                    .first()
                    .ok_or_else(|| engine::Error::Place(Failure::Fatal("missing source".into())))?;
                let plan = source_plan
                    .ok_or_else(|| engine::Error::Place(Failure::Fatal("missing plan".into())))?;
                let compared = candidates.iter().map(|&(step_idx, src_idx, dst_idx)| {
                    let same = engine::inspect::same(
                        engine::inspect::side(source.as_ref(), &plan.tree, plan.known(), src_idx),
                        engine::inspect::side(dest, was, &[], dst_idx),
                    );
                    async move { Ok((step_idx, same.await?)) }
                });
                all_of(&mut matched, compared).await?;
            }
            SourceOfSync::Ticket { found, .. } => {
                let compared = candidates.iter().map(|&(step_idx, src_idx, dst_idx)| {
                    let read = move |offset, len| Source::read(dest, dst_idx, offset, len);
                    async move { Ok((step_idx, has_chunks(&found.artifact, src_idx, read).await?)) }
                });
                all_of(&mut matched, compared).await?;
            }
        }
        Ok(matched)
    }

    /// Carries out the same plan as a dry run. `copying` receives the selected
    /// tree so observers can name the files in transfer events.
    ///
    /// # Errors
    ///
    /// Returns an error if a rule stops the sync or a transfer fails.
    pub async fn sync(
        self,
        destination: &Path,
        options: &Options,
        observer: Observer,
        copying: impl FnOnce(&Arc<Tree>),
    ) -> Result<Synced, Error> {
        let looked = self
            .look_with(destination, options.remove, options.compare)
            .await?;
        if let Some(why) = looked.stopped(options.force) {
            return Err(Error::Stopped(why));
        }
        let mut synced = Synced {
            looked,
            copied: None,
            trash: None,
            validators: BTreeMap::new(),
        };
        if synced.looked.plan.is_done() {
            return Ok(synced);
        }
        let (destination, wanted) = (synced.looked.destination.clone(), &synced.looked.wanted);
        // Both are there: `look` found the name.
        let parent = destination.parent().unwrap_or(Path::new("")).to_owned();
        let name = wanted.name().to_owned();

        // A folder keeps its trash inside itself. A file has no inside, and its
        // trash is beside it.
        let (trash_in, below) = if wanted.is_file() {
            (parent.clone(), Some(name.clone()))
        } else {
            (destination.clone(), None)
        };
        let trash = local_trash(&destination, &trash_in, options)?;
        let clearing = Clearing {
            root: trash_in.clone(),
            below,
            trash,
        };
        moves::move_here(&synced.looked, &clearing).await?;
        synced.trash = make_way(&synced.looked, clearing).await?;

        let picked = to_bring(&synced.looked.plan, &synced.looked.wanted);
        if !picked.is_empty() {
            let preserve_owner = self.preserve_owner;
            let preserve_acls = self.preserve_acls;
            let open = |tree: &Arc<Tree>| {
                copying(tree);
                Arc::new(
                    Folder::replacing(tree.clone(), &parent)
                        .ownership(preserve_owner)
                        .access_lists(preserve_acls),
                )
            };
            let replace = options.compare.method == Match::Checksum
                || self.preserve_links
                || preserve_owner
                || preserve_acls
                || wanted.attributes().is_some()
                || !wanted.hard_links().is_empty();
            let copied = self
                .bring(
                    picked,
                    name,
                    open,
                    options.limits.clone(),
                    observer,
                    replace,
                )
                .await?;
            synced.copied = Some(copied);
        }
        touch(&synced.looked, &destination).await?;
        Ok(synced)
    }

    async fn select(
        &self,
        plan: &mut Plan,
        source: &Tree,
        destination: Option<&Tree>,
        excluded: &BTreeSet<String>,
    ) -> Result<(), Error> {
        if let Some(selected) = &self.selected
            && (!selected.updates.select(plan, source, destination)
                || !selected.unchanged(destination).await?)
        {
            return Err(Error::Stopped(
                "The folders changed during sync. Check the paths and run sync again.".into(),
            ));
        }
        plan.protect(source, destination, excluded).map_err(|path| Error::Stopped(format!(
            "Copying {path:?} would overwrite an excluded path. Adjust the filters or rename the source."
        )))
    }

    async fn bring<P: Source + Sink + 'static>(
        self,
        picked: Vec<usize>,
        name: String,
        open: impl FnOnce(&Arc<Tree>) -> Arc<P>,
        limits: engine::Options,
        observer: Observer,
        force_replace: bool,
    ) -> Result<Copied, Error> {
        let copied = match self.source {
            SourceOfSync::Places(sources) => {
                let parts: Vec<_> = sources
                    .iter()
                    .map(|source| engine::part(source.clone(), picked.clone()))
                    .collect();
                let mode = if let Some(selected) = self.selected {
                    engine::CopyMode::Selected(&selected.updates.files)
                } else if force_replace {
                    engine::CopyMode::Replacing
                } else {
                    engine::CopyMode::Compare(Compare::default())
                };
                engine::copy_with(
                    parts,
                    Some(name),
                    DEFAULT_CHUNK_SIZE,
                    open,
                    limits,
                    observer,
                    mode,
                )
                .await?
            }
            SourceOfSync::Ticket {
                node,
                mut found,
                ticket,
            } => {
                crate::origins::add(&mut found, ticket).await;
                found
                    .fetch_entries(node, &picked, &name, open, limits, observer)
                    .await?
            }
        };
        Ok(copied)
    }
}

/// Compares several files at a time, and adds to `matched` what comes of each.
async fn all_of<W>(
    matched: &mut Vec<(usize, bool)>,
    compared: impl Iterator<Item = W>,
) -> Result<(), Error>
where
    W: Future<Output = Result<(usize, bool), Failure>>,
{
    let done = engine::inspect::in_order(compared, |one| {
        matched.push(one);
        Ok(())
    });
    Ok(done.await.map_err(engine::Error::from)?)
}

/// Whether the file that `read` reads has the chunks that `file` has in the
/// artifact.
async fn has_chunks<R>(
    artifact: &Artifact,
    file: usize,
    read: impl Fn(u64, u32) -> R,
) -> Result<bool, Failure>
where
    R: Future<Output = Result<Vec<u8>, Failure>>,
{
    for chunk in artifact.file_chunks(file) {
        let Some(at) = artifact.locate(chunk) else {
            return Ok(false);
        };
        let bytes = read(at.offset, at.len).await?;
        if Some(Hash::of(&bytes)) != artifact.chunk_hash(chunk) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What is at the destination now, as this system keeps it. Nothing, if
/// nothing is there.
async fn there(
    path: PathBuf,
    mut selection: Selection,
) -> Result<(Option<Tree>, BTreeSet<String>), Error> {
    tokio::task::spawn_blocking(move || {
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            return Err(Error::Stopped(format!(
                "{} is a symbolic link. Name the destination directly",
                path.display()
            )));
        }
        let tree = match store::scan_filtered(&path, DEFAULT_CHUNK_SIZE, &mut selection) {
            Ok(scanned) => Some(store::as_kept(&scanned.tree)?),
            Err(store::Error::Io(e))
                if e.kind() == std::io::ErrorKind::NotFound
                    && !path.try_exists().unwrap_or(true) =>
            {
                None
            }
            Err(e) => return Err(e.into()),
        };
        Ok((tree, selection.excluded))
    })
    .await
    .map_err(|stopped| cut_short(&stopped))?
}

fn cut_short(stopped: &tokio::task::JoinError) -> store::Error {
    store::Error::Io(std::io::Error::other(format!(
        "work on the destination was cut short: {stopped}"
    )))
}

fn separate_local(root: &Path, backup: &Path) -> Result<(), Error> {
    let resolve = |path: &Path| {
        store::resolve_local(path).map_err(|source| Error::Change {
            path: path.to_owned(),
            source,
        })
    };
    let (a, b) = (resolve(root)?, resolve(backup)?);
    if a.starts_with(&b) || b.starts_with(&a) {
        return Err(Error::Stopped(
            "Choose a --backup-dir separate from both sync paths.".into(),
        ));
    }
    Ok(())
}

/// Validate a custom backup location before listing or previewing a sync.
///
/// # Errors
///
/// Refuses a different store or a backup inside either sync tree.
pub fn check_backup(from: &crate::Location, to: &crate::Location, raw: &str) -> Result<(), Error> {
    backup_dir(Some(from), to, raw).map(drop)
}

fn backup_dir(
    from: Option<&crate::Location>,
    to: &crate::Location,
    raw: &str,
) -> Result<String, Error> {
    use crate::Location;
    let location = crate::locate(raw).map_err(|e| Error::Stopped(e.to_string()))?;
    match (to, location) {
        (Location::Local(dst), Location::Local(path)) => {
            separate_local(Path::new(dst), Path::new(&path))?;
            if let Some(Location::Local(src)) = from {
                separate_local(Path::new(src), Path::new(&path))?;
            }
            Ok(path)
        }
        (Location::Cloud(dst), backup) => {
            let dir = match backup {
                Location::Cloud(other)
                    if other.scheme == dst.scheme && other.bucket == dst.bucket =>
                {
                    other.path
                }
                Location::Local(path) => path,
                _ => {
                    return Err(Error::Stopped(
                        "Choose a --backup-dir in the destination bucket or Drive.".into(),
                    ));
                }
            };
            let dir = dir.trim_matches('/');
            check_remote_dir(&dst.path, dir)?;
            if let Some(Location::Cloud(src)) = from
                && src.scheme == dst.scheme
                && src.bucket == dst.bucket
            {
                check_remote_dir(&src.path, dir)?;
            }
            Ok(dir.to_owned())
        }
        (Location::Remote(dst), backup) => {
            let dir = match backup {
                Location::Remote(other) if other.host == dst.host && other.port == dst.port => {
                    other.path
                }
                Location::Local(path) => path,
                _ => {
                    return Err(Error::Stopped(
                        "Choose a --backup-dir on the destination SSH host.".into(),
                    ));
                }
            };
            let dir = dir.trim_end_matches('/');
            check_remote_dir(dst.path.trim_end_matches('/'), dir)?;
            Ok(dir.to_owned())
        }
        _ => Err(Error::Stopped(
            "Choose a --backup-dir on the same machine as the destination.".into(),
        )),
    }
}

fn check_remote_dir(root: &str, dir: &str) -> Result<(), Error> {
    if dir
        .trim_start_matches('/')
        .split('/')
        .any(|p| matches!(p, "" | "." | ".."))
        || mirror::overlap(root, dir)
    {
        return Err(Error::Stopped(
            "Choose a named --backup-dir separate from both sync paths, without '.' or '..'."
                .into(),
        ));
    }
    Ok(())
}

fn local_trash(
    destination: &Path,
    trash_in: &Path,
    options: &Options,
) -> Result<Option<Trash>, Error> {
    if !options.trash {
        return Ok(None);
    }
    let Some(raw) = options.backup_dir.as_deref() else {
        return Ok(Some(Trash::with_suffix(trash_in, now(), &options.suffix)));
    };
    let crate::Location::Local(dir_str) =
        crate::locate(raw).map_err(|e| Error::Stopped(e.to_string()))?
    else {
        return Err(Error::Stopped(
            "Choose a local folder for --backup-dir when syncing to a local destination.".into(),
        ));
    };
    let backup = std::path::absolute(Path::new(&dir_str)).map_err(|source| Error::Change {
        path: PathBuf::from(&dir_str),
        source,
    })?;
    separate_local(destination, &backup)?;
    Ok(Some(Trash::at_dir(trash_in, &backup, &options.suffix)))
}

fn now() -> Timestamp {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp {
        seconds: i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
        nanos: since.subsec_nanos(),
    }
}

/// Where things are taken away from, and where they are put.
struct Clearing {
    /// The folder that paths are counted from.
    root: PathBuf,
    /// What every path lies below, if the destination is one file: its
    /// name.
    below: Option<String>,
    /// The trash, if one is kept.
    trash: Option<Trash>,
}

impl Clearing {
    /// The path of an entry, counted from the root.
    fn path(&self, entry: &str) -> String {
        match (&self.below, entry) {
            (Some(below), "") => below.clone(),
            (Some(below), entry) => format!("{below}/{entry}"),
            (None, entry) => entry.to_owned(),
        }
    }

    fn on_disk(&self, path: &str) -> PathBuf {
        let mut on_disk = self.root.clone();
        on_disk.extend(path.split('/').filter(|part| !part.is_empty()));
        on_disk
    }

    /// Takes away what is at `path`: into the trash, or for good.
    fn take(&self, path: &str) -> std::io::Result<()> {
        match &self.trash {
            Some(trash) => trash.take(path),
            None => store::remove(&self.on_disk(path)),
        }
    }

    /// Sees that the file at `path`, which is about to be replaced, is
    /// still to be had afterwards. It stays where it is until then.
    fn keep(&self, path: &str) -> std::io::Result<()> {
        match &self.trash {
            Some(trash) => trash.keep(path),
            None => Ok(()),
        }
    }
}

/// Takes away what the plan removes, and what stands where something of
/// another kind is to go. A file that another file replaces stays until
/// the new one is whole, and is kept in the trash as well.
///
/// Returns the trash folder, if anything was put in it.
async fn make_way(looked: &Looked, clearing: Clearing) -> Result<Option<PathBuf>, Error> {
    let Some(was) = &looked.was else {
        return Ok(None);
    };
    // What to do with what the destination has, by its path there.
    let mut to_take: Vec<String> = Vec::new();
    let mut to_keep: Vec<String> = Vec::new();
    for planned in &looked.plan.steps {
        let Some(old) = planned
            .destination
            .and_then(|entry| was.entries().get(entry))
        else {
            continue;
        };
        let new = planned
            .source
            .and_then(|entry| looked.wanted.entries().get(entry));
        let both_files = old.is_file() && new.is_some_and(crate::artifact::Entry::is_file);
        match planned.step {
            Step::Replace if both_files => to_keep.push(clearing.path(&old.path)),
            Step::Remove | Step::Replace => to_take.push(clearing.path(&old.path)),
            Step::Keep | Step::Add | Step::Touch | Step::Move | Step::Blocked => {}
        }
    }
    if to_take.is_empty() && to_keep.is_empty() {
        return Ok(None);
    }
    let work = tokio::task::spawn_blocking(move || {
        // What was in a folder may have been moved, and the folder with it.
        to_take.retain(|path| clearing.on_disk(path).symlink_metadata().is_ok());
        if to_take.is_empty() && to_keep.is_empty() {
            return Ok(None);
        }
        let failed = |path: &String, source| Error::Change {
            path: clearing.on_disk(path),
            source,
        };
        if let Some(trash) = &clearing.trash {
            if std::fs::symlink_metadata(trash.folder()).is_ok_and(|m| m.is_symlink()) {
                return Err(Error::Stopped(format!(
                    "{} is a symbolic link. Sync backup directory must be a directory",
                    trash.folder().display()
                )));
            }
            if let Some(at) = trash.folder().parent()
                && std::fs::symlink_metadata(at).is_ok_and(|m| m.is_symlink())
            {
                return Err(Error::Stopped(format!(
                    "{} is a symbolic link. Sync trash must be a directory",
                    at.display()
                )));
            }
        }
        // In the order of the paths: a folder goes with all that is in
        // it, and what was in it is then no longer there to take.
        for path in &to_take {
            clearing.take(path).map_err(|e| failed(path, e))?;
        }
        for path in &to_keep {
            clearing.keep(path).map_err(|e| failed(path, e))?;
        }
        Ok(clearing.trash.map(|trash| trash.folder().to_owned()))
    });
    work.await
        .unwrap_or_else(|stopped| Err(Error::Scan(cut_short(&stopped))))
}

/// The entries of the source to copy: what the plan adds or replaces, and
/// every directory. A directory costs nothing to bring, and bringing it
/// puts its time right after what was done inside it.
fn to_bring(plan: &Plan, wanted: &Tree) -> Vec<usize> {
    plan.steps
        .iter()
        .filter_map(|planned| {
            let entry = planned.source?;
            (matches!(planned.step, Step::Add | Step::Replace)
                || wanted.entries()[entry].kind == EntryKind::Directory)
                .then_some(entry)
        })
        .collect()
}

/// Gives each file that the plan touches the permissions the source's has.
async fn touch(looked: &Looked, destination: &Path) -> Result<(), Error> {
    let mut touched = Vec::new();
    for planned in &looked.plan.steps {
        let entry = planned.source.filter(|_| planned.step == Step::Touch);
        let Some((described, recorded)) = entry.and_then(|entry| {
            Some((
                looked.wanted.entries().get(entry)?,
                looked.wanted.metadata(entry)?,
            ))
        }) else {
            continue;
        };
        if described.is_file() {
            let mut path = destination.to_owned();
            path.extend(described.path.split('/').filter(|part| !part.is_empty()));
            touched.push((path, recorded));
        }
    }
    if touched.is_empty() {
        return Ok(());
    }
    let work = tokio::task::spawn_blocking(move || {
        for (path, recorded) in touched {
            store::touch(&path, recorded).map_err(|source| Error::Change { path, source })?;
        }
        Ok(())
    });
    work.await
        .unwrap_or_else(|stopped| Err(Error::Scan(cut_short(&stopped))))
}
