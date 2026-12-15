//! Apply the ordinary mirror plan to a remote destination. Save replaced
//! objects before writing. Remove extras only after all transfers succeed.

use super::{Error, Input, Looked, Options, SourceOfSync, Synced, now, to_bring};
use crate::artifact::{DEFAULT_CHUNK_SIZE, EntryKind, Tree};
#[cfg(feature = "cloud")]
use crate::cloud::{self, Store, Stored};
use crate::engine;
use crate::filter::{Rules, Selection};
use crate::mirror::{self, Step};
use crate::place::{Failure, Observer};
#[cfg(feature = "ssh")]
use crate::ssh::{self, Machine, RemoteFolder};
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

    fn plan(&self, source: &Tree, remove: bool) -> (Option<Tree>, mirror::Plan, bool) {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => {
                let plan =
                    mirror::for_store(source, inventory.tree(), remove, inventory.directories());
                (inventory.tree().cloned(), plan, !inventory.directories())
            }
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => {
                let plan = mirror::for_ssh(source, inventory.tree(), remove);
                (inventory.tree().cloned(), plan, false)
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

    async fn backup(&self, path: &str, to: &str) -> Result<(), Failure> {
        match &self.backend {
            #[cfg(feature = "cloud")]
            Backend::Cloud { inventory, .. } => inventory.backup(path, to).await,
            #[cfg(feature = "ssh")]
            Backend::Ssh { inventory, .. } => inventory.backup(path, to).await,
        }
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
        let wanted = match &self.source {
            SourceOfSync::Places(sources) => {
                engine::plan(sources, Some(name.clone()), DEFAULT_CHUNK_SIZE)
                    .await?
                    .tree
                    .as_ref()
                    .clone()
            }
            SourceOfSync::Ticket { found, .. } => found.artifact.tree().as_ref().clone(),
        };
        check_source(to, &wanted)?;
        let (was, mut plan, implicit_directories) = to.plan(&wanted, options.remove);
        self.select(&mut plan, &wanted, was.as_ref(), &to.excluded)
            .await?;
        let looked = Looked {
            plan,
            wanted,
            was,
            excluded: to.excluded.clone(),
            destination: PathBuf::from(&to.location),
            implicit_directories,
        };
        check_types(&looked)?;
        let mut synced = Synced {
            looked,
            copied: None,
            trash: None,
        };
        if preview || synced.looked.plan.is_done() {
            return Ok(synced);
        }
        if let Some(why) = synced.looked.stopped(options.force) {
            return Err(Error::Stopped(why));
        }
        if options.trash {
            synced.trash = back_up(to, &synced.looked).await?;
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
            synced.copied = Some(match &to.backend {
                #[cfg(feature = "cloud")]
                Backend::Cloud { store, staging, .. } => {
                    let open = |tree: &Arc<Tree>| {
                        copying(tree);
                        Arc::new(Stored::at(store, tree.clone(), &to.path, staging))
                    };
                    self.bring(picked, name, open, limits, observer).await?
                }
                #[cfg(feature = "ssh")]
                Backend::Ssh { machine, .. } => {
                    let (parent, _) = split(&to.path);
                    let open = |tree: &Arc<Tree>| {
                        copying(tree);
                        Arc::new(RemoteFolder::inside(machine, tree.clone(), parent))
                    };
                    self.bring(picked, name, open, limits, observer).await?
                }
            });
        }
        if let Some(was) = &synced.looked.was {
            for step in synced
                .looked
                .plan
                .steps
                .iter()
                .rev()
                .filter(|s| s.step == Step::Remove)
            {
                if let Some(entry) = step.destination.and_then(|i| was.entries().get(i)) {
                    to.remove(entry, options.trash).await?;
                }
            }
        }
        Ok(synced)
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

async fn back_up(to: &Destination, looked: &Looked) -> Result<Option<PathBuf>, Error> {
    let Some(was) = &looked.was else {
        return Ok(None);
    };
    let (parent, below) = if was.is_file() {
        split(&to.path)
    } else {
        (to.path.as_str(), "")
    };
    let now = now();
    let prefix = if parent.is_empty() || parent == "/" {
        parent.to_owned()
    } else {
        format!("{parent}/")
    };
    let dir = format!("{prefix}{}/{}.{:09}", mirror::TRASH, now.seconds, now.nanos);
    let mut saved = false;
    for step in &looked.plan.steps {
        if matches!(step.step, Step::Remove | Step::Replace)
            && let Some(entry) = step.destination.and_then(|i| was.entries().get(i))
            && entry.is_file()
        {
            let path = if was.is_file() { below } else { &entry.path };
            to.backup(&entry.path, &format!("{dir}/{path}")).await?;
            saved = true;
        }
    }
    Ok(saved.then(|| to.trash_name(dir)))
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
            "Remote sync cannot preserve the link {:?}. Move it aside before syncing.",
            link.path
        )));
    }
    Ok(())
}
