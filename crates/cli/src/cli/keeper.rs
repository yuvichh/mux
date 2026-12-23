//! What `mux serve --write` changes a place with: a folder of this machine,
//! one on a machine reached by SSH, a store in the cloud, or any of them
//! encrypted.

#[cfg(any(feature = "ssh", feature = "cloud"))]
use super::reached;
use super::{
    cp::{self, Listing},
    exit::{Exit, misuse},
    files::{self, Opened},
    manage, ui,
    vault::Vault,
};
use anyhow::{Context, bail};
use mux::artifact::{DEFAULT_CHUNK_SIZE, PART_SUFFIX, Tree};
use mux::filter::{Rules, Selection};
use mux::place::{Failure, Pending, Sink, Source};
use mux::store::Folder;
use mux::web::serve::{self, Shown};
use mux::{Location, engine};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) struct Keeper {
    place: Location,
    /// Where files are while they arrive, if not beside where they go.
    rooms: Option<tempfile::TempDir>,
    next: AtomicU64,
}

impl Keeper {
    /// Refuses a place that nothing can be written to.
    pub(super) fn of(place: &Location) -> anyhow::Result<Self> {
        let rooms = match place {
            // A file that arrives beside where it goes is only given its
            // name when it is whole.
            Location::Local(_) => None,
            Location::Remote(_) | Location::Cloud(_) | Location::Crypt(_) => {
                let folder = cp::staging();
                std::fs::create_dir_all(&folder)
                    .and_then(|()| {
                        let mut making = tempfile::Builder::new();
                        making.prefix("serve-").tempdir_in(&folder)
                    })
                    .map(Some)
                    .with_context(|| {
                        format!(
                            "Cannot make a folder for files that arrive in {}. Set MUX_STAGING \
                             to a folder with room for them.",
                            folder.display()
                        )
                    })?
            }
            _ => {
                return misuse(format!(
                    "Nothing can be written to {place}. Remove --write, or name a folder here, \
                     over SSH or in cloud storage."
                ));
            }
        };
        Ok(Self {
            place: place.clone(),
            rooms,
            next: AtomicU64::new(0),
        })
    }

    /// The place of `path`.
    fn at(&self, path: &str, is_folder: bool) -> Location {
        let below = |root: &str| {
            let between = if root.is_empty() || root.ends_with('/') {
                ""
            } else {
                "/"
            };
            format!("{root}{between}{path}")
        };
        match self.place.clone() {
            Location::Local(root) => Location::Local(below(&root)),
            Location::Remote(root) => Location::Remote(mux::Remote {
                path: below(&root.path),
                ..root
            }),
            Location::Cloud(root) => Location::Cloud(mux::Cloud {
                path: below(&root.path),
                folder: is_folder,
                ..root
            }),
            Location::Crypt(root) => Location::Crypt(mux::Crypt {
                path: below(&root.path),
                folder: is_folder,
                ..root
            }),
            other => other,
        }
    }

    /// Where `path` is on this machine, if the place is a folder here and
    /// is not encrypted.
    fn here(&self, path: &str) -> anyhow::Result<Option<PathBuf>> {
        let Location::Local(root) = &self.place else {
            return Ok(None);
        };
        let mut here = PathBuf::from(root);
        let mut names = path.split('/').peekable();
        while let Some(name) = names.next() {
            here.push(name);
            // Whoever has put a link in the place of a folder since that
            // was listed leads nobody out of the place.
            if names.peek().is_some() && !std::fs::symlink_metadata(&here)?.is_dir() {
                return Err(Failure::Changed(format!("{} is no folder", here.display())).into());
            }
        }
        Ok(Some(here))
    }

    async fn look(&self, path: &str, is_folder: bool) -> anyhow::Result<Shown> {
        self.here(path)?;
        let place = self.at(path, is_folder);
        let mode = Listing::Serve { again: true };
        let Opened {
            source,
            tree,
            known,
        } = files::open_place(&place, mode, &Rules::default(), false).await?;
        Ok(Shown {
            tree,
            source,
            known,
        })
    }

    /// Copies what `sources` hold to `path`, in the place of a file that is
    /// there.
    async fn bring(
        &self,
        mut sources: Vec<Arc<dyn Source>>,
        path: &str,
        is_folder: bool,
    ) -> anyhow::Result<()> {
        let (to, vault) = Vault::behind(&self.at(path, is_folder))?;
        if let Some(vault) = vault {
            sources = vault.seal(sources, false).await?;
        }
        match &to {
            Location::Local(path) => {
                let path = Path::new(path);
                let (folder, name) = (path.parent(), path.file_name());
                let name = name.and_then(|name| name.to_str());
                let (Some(folder), Some(name)) = (folder, name) else {
                    bail!("{} has no name.", path.display());
                };
                copied(sources, name, |tree| Folder::inside(tree.clone(), folder)).await
            }
            #[cfg(feature = "ssh")]
            Location::Remote(remote) => {
                let machine = reached::machine(remote).await?;
                // Where a folder is encrypted, its path ends in `/`.
                let path = remote.path.trim_end_matches('/');
                let (folder, name) = match path.rsplit_once('/') {
                    Some(("", name)) => ("/", name),
                    Some(parts) => parts,
                    None => ("", path),
                };
                let make = |tree: &Arc<Tree>| {
                    mux::ssh::RemoteFolder::inside(&machine, tree.clone(), folder)
                };
                copied(sources, name, make).await
            }
            #[cfg(feature = "cloud")]
            Location::Cloud(cloud) => {
                let store = reached::store(cloud).await?;
                let staging = cp::staging_for(cloud);
                let path = cloud.path.trim_matches('/');
                let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
                let make = |tree: &Arc<Tree>| {
                    let place = mux::cloud::Stored::inside(&store, tree.clone(), folder, &staging);
                    place.directly()
                };
                copied(sources, name, make).await
            }
            other => bail!("{other} cannot be written to by this build of mux."),
        }
    }

    async fn save(&self, arrived: &Path, path: &str) -> anyhow::Result<()> {
        if let Some(to) = self.here(path)? {
            let from = arrived.to_owned();
            return blocking(move || {
                // It stays what it was besides its content: a script that is
                // saved can still be run.
                if let Ok(old) = std::fs::symlink_metadata(&to)
                    && old.is_file()
                {
                    std::fs::set_permissions(&from, old.permissions())?;
                }
                std::fs::rename(&from, &to)
            })
            .await;
        }
        let arrived = Location::Local(arrived.to_string_lossy().into_owned());
        let (mode, mut all) = (Listing::Available, Selection::default());
        let sources = cp::read_sources(&arrived, None, None, &[], mode, &mut all).await?;
        self.bring(sources, path, false).await
    }

    async fn make_folder(&self, path: &str) -> anyhow::Result<()> {
        if let Some(path) = self.here(path)? {
            return blocking(move || std::fs::create_dir(path)).await;
        }
        manage::make_folder(&self.at(path, true)).await
    }

    async fn remove(&self, path: &str, is_folder: bool) -> anyhow::Result<()> {
        if let Some(path) = self.here(path)? {
            return blocking(move || {
                if is_folder {
                    std::fs::remove_dir_all(path)
                } else {
                    std::fs::remove_file(path)
                }
            })
            .await;
        }
        let left = manage::remove_quietly(&self.at(path, is_folder)).await?;
        if left > 0 {
            bail!(
                "{} in it cannot be read with this password. It was left there.",
                ui::plural(left, "thing")
            );
        }
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str, is_folder: bool) -> anyhow::Result<()> {
        if let (Some(from), Some(to)) = (self.here(from)?, self.here(to)?) {
            return blocking(move || std::fs::rename(from, to)).await;
        }
        manage::rename(&self.at(from, is_folder), &self.at(to, is_folder)).await
    }

    async fn copy(&self, from: &str, to: &str, is_folder: bool) -> anyhow::Result<()> {
        let source = self.look(from, is_folder).await?.source;
        self.bring(vec![source], to, is_folder).await
    }
}

/// Runs what waits for a disk where it may wait.
async fn blocking(
    act: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> anyhow::Result<()> {
    let done = tokio::task::spawn_blocking(act).await;
    done.context("a change was cut short")?.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Failure::Absent(error.to_string()).into()
        } else {
            error.into()
        }
    })
}

/// Copies what `sources` hold into the place that `make` makes, as `name`.
async fn copied<S: Source + Sink + 'static>(
    sources: Vec<Arc<dyn Source>>,
    name: &str,
    make: impl FnOnce(&Arc<Tree>) -> S,
) -> anyhow::Result<()> {
    engine::copy_with(
        sources,
        Some(name.to_owned()),
        DEFAULT_CHUNK_SIZE,
        |tree| Arc::new(make(tree)),
        engine::Options::default(),
        Arc::new(|_| {}),
        engine::CopyMode::Replacing,
    )
    .await?;
    Ok(())
}

/// Why something was not done, as the server asks for it.
fn told<T>(done: anyhow::Result<T>) -> Result<T, Failure> {
    done.map_err(|error| {
        let why = format!("{error:#}");
        match Exit::of(&error) {
            Exit::Absent => Failure::Absent(why),
            Exit::Unreachable => Failure::Unreachable(why),
            Exit::Changed => Failure::Changed(why),
            Exit::Corrupt => Failure::Corrupt(why),
            _ => Failure::Fatal(why),
        }
    })
}

impl serve::Keeper for Keeper {
    fn room(&self, path: &str) -> Result<PathBuf, Failure> {
        let next = self.next.fetch_add(1, Ordering::Relaxed);
        if let Some(rooms) = &self.rooms {
            return Ok(rooms.path().join(next.to_string()));
        }
        let mut room = told(self.here(path))?
            .ok_or_else(|| Failure::Fatal(format!("{path} is not on this machine")))?;
        room.set_file_name(format!(".mux-{}-{next}{PART_SUFFIX}", std::process::id()));
        Ok(room)
    }

    fn save<'a>(&'a self, arrived: &'a Path, path: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { told(self.save(arrived, path).await) })
    }

    fn make_folder<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { told(self.make_folder(path).await) })
    }

    fn remove<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, ()> {
        Box::pin(async move { told(self.remove(path, is_folder).await) })
    }

    fn rename<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()> {
        Box::pin(async move { told(self.rename(from, to, is_folder).await) })
    }

    fn copy<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()> {
        Box::pin(async move { told(self.copy(from, to, is_folder).await) })
    }

    fn look<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, Shown> {
        Box::pin(async move { told(self.look(path, is_folder).await) })
    }
}
