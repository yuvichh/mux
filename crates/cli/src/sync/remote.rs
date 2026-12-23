//! Apply the ordinary mirror plan to a remote destination. Save replaced
//! objects before writing. Remove extras only after all transfers succeed.

use super::{
    Error, Input, Looked, Options, SourceOfSync, Synced, all_of, has_chunks, moves, now, to_bring,
};
use crate::artifact::{DEFAULT_CHUNK_SIZE, DigestKind, EntryKind, FileDigest, Tree};
#[cfg(feature = "cloud")]
use crate::cloud::{self, Store, Stored};
use crate::engine;
use crate::filter::{Rules, Selection};
use crate::listing;
use crate::mirror::{self, Compare, Match, Step};
use crate::place::{Failure, Observer, Precision, Said};
#[cfg(feature = "ssh")]
use crate::ssh::{self, Machine, RemoteFolder};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

impl From<Failure> for Error {
    fn from(why: Failure) -> Self {
        Self::Copy(why.into())
    }
}

/// A remote destination and its read-only listing.
#[derive(Debug)]
pub struct Destination {
    path: String,
    folder: bool,
    location: String,
    excluded: std::collections::BTreeSet<String>,
    backend: Backend,
}

#[derive(Debug)]
enum Backend {
    #[cfg(feature = "cloud")]
    Cloud {
        store: Store,
        inventory: Box<cloud::Inventory>,
        staging: PathBuf,
        place: crate::Cloud,
    },
    #[cfg(feature = "ssh")]
    Ssh {
        machine: Machine,
        inventory: ssh::Inventory,
        place: crate::Remote,
    },
}

impl Destination {
    /// Inspect the exact cloud prefix without creating it.
    ///
    /// # Errors
    ///
    /// Returns errors from the provider or an ambiguous listing.
    #[cfg(feature = "cloud")]
    pub async fn cloud(place: &crate::Cloud, staging: PathBuf) -> Result<Self, Error> {
        Self::cloud_filtered(place, staging, &Rules::default()).await
    }

    /// Inspect the selected entries of the destination.
    ///
    /// # Errors
    ///
    /// As for [`Self::cloud`] on the selected paths.
    #[cfg(feature = "cloud")]
    pub async fn cloud_filtered(
        place: &crate::Cloud,
        staging: PathBuf,
        rules: &Rules,
    ) -> Result<Self, Error> {
        let mut selection = Selection::new(rules);
        let store = Store::reach(place).await?;
        let inventory = store
            .inventory_filtered(&place.path, name(&place.path), &mut selection)
            .await?;
        Ok(Self {
            location: place.to_string(),
            excluded: selection.excluded,
            path: place.path.clone(),
            folder: place.folder,
            backend: Backend::Cloud {
                store,
                inventory: Box::new(inventory),
                staging,
                place: place.clone(),
            },
        })
    }

    /// Inspect the exact SFTP path without creating it.
    ///
    /// # Errors
    ///
    /// Refuses ambiguous or incomplete listings and symlink roots.
    #[cfg(feature = "ssh")]
    pub async fn ssh(place: &crate::Remote, options: &ssh::Options) -> Result<Self, Error> {
        Self::ssh_filtered(place, options, &Rules::default()).await
    }

    /// Inspect the selected entries of the destination.
    ///
    /// # Errors
    ///
    /// As for [`Self::ssh`] on the selected paths.
    #[cfg(feature = "ssh")]
    pub async fn ssh_filtered(
        place: &crate::Remote,
        options: &ssh::Options,
        rules: &Rules,
    ) -> Result<Self, Error> {
        let mut selection = Selection::new(rules);
        let machine = Machine::reach(&place.host, place.port, options).await?;
        let inventory = machine
            .inventory_filtered(&place.path, &mut selection)
            .await?;
        Ok(Self {
            location: place.to_string(),
            excluded: selection.excluded,
            path: place.path.trim_end_matches('/').to_owned(),
            folder: place.path.ends_with('/'),
            backend: Backend::Ssh {
                machine,
                inventory,
                place: place.clone(),
            },
        })
    }

    fn comparison(&self, compare: Compare) -> Compare {
        #[cfg(feature = "cloud")]
        if matches!(&self.backend, Backend::Cloud { place, .. } if place.scheme == "webdav") {
            return compare.without_preserved_times();
        }
        compare
    }

    fn plan(
        &self,
        source: &Tree,
        remove: bool,
        compare: Compare,
    ) -> (Option<Tree>, mirror::Plan, bool) {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => {
                let (tree, folders) = (inventory.tree(), inventory.directories());
                // A drive that keeps whole seconds is as a folder over SFTP.
                let plan = if folders && inventory.precision() == Precision::Seconds {
                    mirror::for_ssh_with(source, tree, remove, compare)
                } else {
                    mirror::for_store_with(source, tree, remove, folders, compare)
                };
                (tree.cloned(), plan, !folders)
            }
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => {
                let plan = mirror::for_ssh_with(source, inventory.tree(), remove, compare);
                (inventory.tree().cloned(), plan, false)
            }
        }
    }

    /// What the destination says of a file without its being read.
    pub(super) fn said(&self, tree: &Tree, file: usize) -> Said {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => inventory.said(&tree.entries()[file].path),
            #[cfg(feature = "ssh")]
            Backend::Ssh { .. } => {
                let _ = (tree, file);
                Said::default()
            }
        }
    }

    async fn digest(
        &self,
        kind: DigestKind,
        tree: &Tree,
        file: usize,
    ) -> Result<FileDigest, Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => {
                let entry = &tree.entries()[file];
                engine::inspect::digest_chunks(kind, entry.size(), |offset, len| {
                    inventory.read(&entry.path, offset, len)
                })
                .await
            }
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => {
                let source = inventory
                    .source()
                    .ok_or_else(|| Failure::Absent("Missing SSH destination snapshot.".into()))?;
                (engine::inspect::side(source, tree, &[], file).read)(kind).await
            }
        }
    }

    /// How finely it keeps the time of a file.
    pub(super) fn precision(&self) -> Precision {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => inventory.precision(),
            #[cfg(feature = "ssh")]
            Backend::Ssh { .. } => Precision::Seconds,
        }
    }

    /// As [`Self::digest`], of a file that is not fetched if it is large.
    pub(super) async fn digest_at_hand(
        &self,
        kind: DigestKind,
        tree: &Tree,
        file: usize,
    ) -> Result<Option<FileDigest>, Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { .. } => {
                if !mirror::pairing::may_read(false, tree.entries()[file].size()) {
                    return Ok(None);
                }
                self.digest(kind, tree, file).await.map(Some)
            }
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => {
                let Some(source) = inventory.source() else {
                    return Ok(None);
                };
                (engine::inspect::side_at_hand(source, tree, &[], file).read)(kind).await
            }
        }
    }

    /// How many files it is asked to do something with at a time.
    pub(super) fn at_once(&self) -> usize {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => inventory.at_once(),
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => inventory.at_once(),
        }
    }

    /// Makes a folder that files are moved into.
    pub(super) async fn make_folder(&self, path: &str) -> Result<(), Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => inventory.make_folder(path).await,
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => inventory.make_folder(path).await,
        }
    }

    /// Moves a file to a path where nothing is. Gives what tells its version
    /// from another, if that is said.
    pub(super) async fn move_file(&self, from: &str, to: &str) -> Result<Option<Vec<u8>>, Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => inventory.move_file(from, to).await,
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => {
                inventory.move_file(from, to).await?;
                Ok(None)
            }
        }
    }

    pub(super) async fn read_chunk(
        &self,
        tree: &Tree,
        file: usize,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => {
                inventory
                    .read(&tree.entries()[file].path, offset, len)
                    .await
            }
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => {
                let _ = tree;
                let source = inventory
                    .source()
                    .ok_or_else(|| Failure::Absent("Missing SSH destination snapshot.".into()))?;
                source.read(file, offset, len).await
            }
        }
    }

    fn trash_name(&self, path: String) -> PathBuf {
        let shown = match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { place, .. } => crate::Cloud {
                path,
                folder: true,
                ..place.clone()
            }
            .to_string(),
            #[cfg(feature = "ssh")]
            Backend::Ssh { place, .. } => crate::Remote {
                path,
                ..place.clone()
            }
            .to_string(),
        };
        PathBuf::from(shown)
    }

    /// Makes the folder `dir` that what is taken away is saved in, and the
    /// folders in it that `paths` lie in.
    async fn begin_backup(
        &self,
        dir: &str,
        custom: bool,
        paths: impl Iterator<Item = &str>,
    ) -> Result<(), Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => {
                let _ = custom;
                inventory.make_folder_at(dir).await?;
            }
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => inventory.begin_backup(dir, custom).await?,
        }
        for folders in listing::folders_above(paths) {
            let made = folders.into_iter().map(|folder| async move {
                let folder = format!("{dir}/{folder}");
                match &self.backend {
                    #[cfg(feature = "cloud")]
                    Backend::Cloud { inventory, .. } => inventory.make_folder_at(&folder).await,
                    #[cfg(feature = "ssh")]
                    Backend::Ssh { inventory, .. } => inventory.make_folder_at(&folder).await,
                }
            });
            engine::inspect::at_once(self.at_once(), made, |()| Ok(())).await?;
        }
        Ok(())
    }

    /// Saves a file at `to`, in a folder that is there.
    async fn backup(&self, path: &str, to: &str, custom: bool) -> Result<(), Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => {
                let _ = custom;
                inventory.backup(path, to).await
            }
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => inventory.backup(path, to, custom).await,
        }
    }

    async fn resolve_backup_dir(&self, raw: &str) -> Result<String, Error> {
        let to = match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { place, .. } => crate::Location::Cloud(place.clone()),
            #[cfg(feature = "ssh")]
            Backend::Ssh { place, .. } => crate::Location::Remote(place.clone()),
        };
        let dir = super::backup_dir(None, &to, raw)?;
        #[cfg(feature = "ssh")]
        match &self.backend {
            Backend::Ssh { inventory, .. } => inventory.check_backup_dir(&dir).await?,
            #[cfg(feature = "cloud")]
            Backend::Cloud { .. } => {}
        }
        Ok(dir)
    }

    async fn remove(&self, entry: &crate::artifact::Entry, trash: bool) -> Result<(), Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => {
                inventory.remove(&entry.path, !entry.is_file(), trash).await
            }
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => {
                let _ = trash;
                inventory.remove(&entry.path).await
            }
        }
    }
}

fn name(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("root")
}

impl Input<'_> {
    /// Plans or executes a sync to an exact remote path. A preview only
    /// looks up metadata and never creates a folder or a staging area.
    ///
    /// # Errors
    ///
    /// Refuses ambiguous names, type conflicts and unrepresentable links.
    /// A failed transfer stops before removal of destination-only files.
    pub async fn to_remote(
        self,
        to: &Destination,
        options: &Options,
        preview: bool,
        observer: Observer,
        copying: impl FnOnce(&Arc<Tree>),
    ) -> Result<Synced, Error> {
        let name = name(&to.path).to_owned();
        let backup = match &options.backup_dir {
            Some(raw) => Some(to.resolve_backup_dir(raw).await?),
            None => None,
        };
        let looked = self.plan_remote(to, &name, options).await?;
        let mut synced = Synced {
            looked,
            copied: None,
            trash: None,
            validators: BTreeMap::new(),
        };
        if preview || synced.looked.plan.is_done() {
            return Ok(synced);
        }
        if let Some(why) = synced.looked.stopped(options.force) {
            return Err(Error::Stopped(why));
        }
        synced.validators = moves::move_there(to, &synced.looked).await?;
        if options.trash {
            synced.trash = back_up(to, &synced.looked, backup, &options.suffix).await?;
        }
        let picked = to_bring(&synced.looked.plan, &synced.looked.wanted);
        if !picked.is_empty()
            && synced
                .looked
                .plan
                .steps
                .iter()
                .any(|p| matches!(p.step, Step::Add | Step::Replace))
        {
            let limits = options.limits.clone();
            let force_replace = to.comparison(options.compare).method == Match::Checksum;
            synced.copied = Some(match &to.backend {
                #[cfg(feature = "cloud")]
                Backend::Cloud { store, staging, .. } => {
                    let made = std::sync::OnceLock::new();
                    // What comes from other machines is passed on to others
                    // meanwhile, and so has to be here.
                    let passed_on = matches!(self.source, SourceOfSync::Ticket { .. });
                    let open = |tree: &Arc<Tree>| {
                        copying(tree);
                        let place = Stored::at(store, tree.clone(), &to.path, staging);
                        let place = if passed_on { place } else { place.directly() };
                        let place = Arc::new(place);
                        made.get_or_init(|| Arc::clone(&place)).clone()
                    };
                    let copied = self
                        .bring(picked, name, open, limits, observer, force_replace)
                        .await?;
                    if let Some(place) = made.get() {
                        synced.validators.extend(place.validators());
                    }
                    copied
                }
                #[cfg(feature = "ssh")]
                Backend::Ssh { machine, .. } => {
                    let (parent, _) = split(&to.path);
                    let open = |tree: &Arc<Tree>| {
                        copying(tree);
                        Arc::new(RemoteFolder::inside(machine, tree.clone(), parent))
                    };
                    self.bring(picked, name, open, limits, observer, force_replace)
                        .await?
                }
            });
        }
        if let Some(was) = &synced.looked.was {
            let steps = synced.looked.plan.steps.iter().rev();
            let removed = steps.filter(|planned| planned.step == Step::Remove);
            let removed = removed.filter_map(|planned| planned.destination);
            for round in listing::rounds(was, removed) {
                let gone = round.into_iter().map(|at| &was.entries()[at]);
                let gone = gone.map(|entry| to.remove(entry, options.trash));
                engine::inspect::at_once(to.at_once(), gone, |()| Ok(())).await?;
            }
        }
        Ok(synced)
    }

    async fn plan_remote(
        &self,
        to: &Destination,
        name: &str,
        options: &Options,
    ) -> Result<Looked, Error> {
        let (wanted, source_plan) = match &self.source {
            SourceOfSync::Places(sources) => {
                let plan = engine::plan(sources, Some(name.to_owned()), DEFAULT_CHUNK_SIZE).await?;
                (plan.tree.as_ref().clone(), Some(plan))
            }
            SourceOfSync::Ticket { found, .. } => (found.artifact.tree().as_ref().clone(), None),
        };
        check_source(to, &wanted)?;
        if let Some(acls) = wanted.acls() {
            return Err(Error::Stopped(format!(
                "This source records {} ACLs. Choose a local Linux or macOS destination.",
                acls.count()
            )));
        }
        if let Some(owners) = wanted.owners() {
            return Err(Error::Stopped(format!(
                "This source records ownership for {} entries. Choose a local Linux or macOS destination.",
                owners.count()
            )));
        }
        if let Some(attrs) = wanted.attributes() {
            return Err(Error::Stopped(format!(
                "This source records {} extended attributes. Choose a local Linux or macOS destination.",
                attrs.len()
            )));
        }
        if !wanted.hard_links().is_empty() {
            return Err(Error::Stopped(format!(
                "This source has {} hard links. Choose a local Unix destination to keep them.",
                wanted.hard_links().len()
            )));
        }
        let compare = to.comparison(options.compare);
        let (was, mut plan, implicit_directories) = to.plan(&wanted, options.remove, compare);
        if compare.method == Match::Checksum
            && let Some(was_tree) = was.as_ref()
        {
            let candidates = plan.checksum_candidates(&wanted, Some(was_tree));
            if !candidates.is_empty() {
                let matched = self
                    .verify_remote_checksums(source_plan.as_ref(), to, was_tree, &candidates)
                    .await?;
                plan.apply_checksums(&wanted, was_tree, &matched, false);
            }
        }
        self.select(&mut plan, &wanted, was.as_ref(), &to.excluded)
            .await?;
        if let Some(was) = &was {
            let source = (&wanted, source_plan.as_ref());
            self.recognise_there(&mut plan, source, was, to).await?;
        }
        let looked = Looked {
            skipped_acls: 0,
            plan,
            wanted,
            was,
            excluded: to.excluded.clone(),
            destination: PathBuf::from(&to.location),
            implicit_directories,
        };
        check_types(&looked)?;
        Ok(looked)
    }

    async fn verify_remote_checksums(
        &self,
        source_plan: Option<&engine::Plan>,
        to: &Destination,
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
                        engine::inspect::Side {
                            said: to.said(was, dst_idx),
                            read: move |kind| to.digest(kind, was, dst_idx),
                        },
                    );
                    async move { Ok((step_idx, same.await?)) }
                });
                all_of(&mut matched, compared).await?;
            }
            SourceOfSync::Ticket { found, .. } => {
                let compared = candidates.iter().map(|&(step_idx, src_idx, dst_idx)| {
                    let read = move |offset, len| to.read_chunk(was, dst_idx, offset, len);
                    async move { Ok((step_idx, has_chunks(&found.artifact, src_idx, read).await?)) }
                });
                all_of(&mut matched, compared).await?;
            }
        }
        Ok(matched)
    }
}

fn check_types(looked: &Looked) -> Result<(), Error> {
    if let Some(was) = &looked.was {
        check_links(was)?;
        for step in &looked.plan.steps {
            if let (Some(a), Some(b)) = (step.source, step.destination)
                && looked.wanted.entries()[a].is_file() != was.entries()[b].is_file()
            {
                return Err(Error::Stopped(format!(
                    "A file and a folder share the path {:?}. Move one aside before syncing.",
                    was.entries()[b].path
                )));
            }
        }
    }
    Ok(())
}

fn split(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some(("", file)) => ("/", file),
        Some(parts) => parts,
        None => ("", path),
    }
}

async fn back_up(
    to: &Destination,
    looked: &Looked,
    backup: Option<String>,
    suffix: &str,
) -> Result<Option<PathBuf>, Error> {
    let Some(was) = &looked.was else {
        return Ok(None);
    };
    let (parent, below) = if was.is_file() {
        split(&to.path)
    } else {
        (to.path.as_str(), "")
    };
    let (dir, custom) = if let Some(dir) = backup {
        (dir, true)
    } else {
        let now = now();
        let prefix = if parent.is_empty() || parent == "/" {
            parent.to_owned()
        } else {
            format!("{parent}/")
        };
        (
            format!("{prefix}{}/{}.{:09}", mirror::TRASH, now.seconds, now.nanos),
            false,
        )
    };
    let steps = looked.plan.steps.iter();
    let taken = steps.filter(|planned| matches!(planned.step, Step::Remove | Step::Replace));
    let taken = taken.filter_map(|planned| was.entries().get(planned.destination?));
    let taken = taken.filter(|entry| entry.is_file());
    let saved: Vec<(&str, &str)> = taken
        .map(|entry| match entry.path.as_str() {
            "" => ("", below),
            path => (path, path),
        })
        .collect();
    if saved.is_empty() {
        return Ok(None);
    }
    let paths = saved.iter().map(|(_, path)| *path);
    to.begin_backup(&dir, custom, paths).await?;
    let dir_of = &dir;
    let kept = saved.into_iter().map(|(from, path)| async move {
        let at = format!("{dir_of}/{path}{suffix}");
        to.backup(from, &at, custom).await
    });
    engine::inspect::at_once(to.at_once(), kept, |()| Ok(())).await?;
    Ok(Some(to.trash_name(dir)))
}

fn check_source(to: &Destination, wanted: &Tree) -> Result<(), Error> {
    if wanted.is_file() && to.folder {
        return Err(Error::Stopped(
            "For a single file, give the exact destination filename without a trailing slash."
                .into(),
        ));
    }
    if to
        .path
        .split('/')
        .any(|n| n.eq_ignore_ascii_case(mirror::TRASH))
        || wanted
            .entries()
            .iter()
            .any(|e| e.path.eq_ignore_ascii_case(mirror::TRASH))
    {
        return Err(Error::Stopped(format!(
            "{} is reserved for sync trash. Choose another path.",
            mirror::TRASH
        )));
    }
    check_links(wanted)
}

fn check_links(wanted: &Tree) -> Result<(), Error> {
    if let Some(link) = wanted
        .entries()
        .iter()
        .find(|e| matches!(e.kind, EntryKind::Symlink { .. }))
    {
        return Err(Error::Stopped(format!(
            "Remote sync cannot preserve the link {:?}. Pass --copy-links (-L) to transfer its target, or move it aside before syncing.",
            link.path
        )));
    }
    Ok(())
}
