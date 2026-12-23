//! What `mux serve --write` and `mux mount --write` change a place with: a
//! folder of this machine, one on a machine reached by SSH, a store in the
//! cloud, or any of them encrypted.

#[cfg(any(feature = "ssh", feature = "cloud"))]
use super::reached;
use super::{
    cp::{self, Listing},
    exit::{Exit, misuse},
    files::{self, Opened},
    manage, room, ui,
    vault::Vault,
};
use anyhow::{Context, bail};
use mux::artifact::{DEFAULT_CHUNK_SIZE, EntryMetadata, Tree};
use mux::filter::Selection;
use mux::keeper::{Keeper, Shown};
use mux::place::{Failure, Pending, Room, Sink, Source};
use mux::store::{Disk, Folder};
use mux::{Location, engine};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// What changes `place`. Refuses one that nothing can be written to.
pub(super) fn of(place: &Location) -> anyhow::Result<Arc<dyn Keeper>> {
    match place {
        Location::Local(root) => Ok(Arc::new(Disk::new(root))),
        Location::Remote(_) | Location::Cloud(_) | Location::Crypt(_) => {
            Ok(Arc::new(Elsewhere::new(place)?))
        }
        _ => misuse(format!(
            "Nothing can be written to {place}. Remove --write, or name a folder here, over SSH \
             or in cloud storage."
        )),
    }
}

/// A place that paths are given in.
pub(super) struct Within(pub(super) Location);

impl Within {
    /// The place of `path`.
    fn at(&self, path: &str, is_folder: bool) -> Location {
        let below = |root: &str| {
            // The place itself is written as it was given.
            let between = if root.is_empty() || path.is_empty() || root.ends_with('/') {
                ""
            } else {
                "/"
            };
            format!("{root}{between}{path}")
        };
        match self.0.clone() {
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

    /// What is at `path`, or in the folder there as deep as `depth` says.
    pub(super) async fn look(
        &self,
        path: &str,
        is_folder: bool,
        depth: Option<usize>,
    ) -> anyhow::Result<Shown> {
        let place = self.at(path, is_folder);
        let mode = Listing::Kept { again: true };
        let selection = Selection {
            depth,
            ..Selection::default()
        };
        let Opened {
            source,
            tree,
            known,
        } = files::open_place(&place, mode, selection).await?;
        Ok(Shown {
            tree,
            source,
            known,
        })
    }
}

/// Changes a place that files are sent to when they are whole.
struct Elsewhere {
    place: Within,
    /// Where files are until then.
    rooms: tempfile::TempDir,
    next: AtomicU64,
    /// How much room there was at the place when it was last asked.
    space: tokio::sync::Mutex<Option<(Instant, Room)>>,
}

/// For how long that is taken to be so. Some programs ask before every file,
/// and a drive takes a while to answer.
const SPACE_LASTS: Duration = Duration::from_secs(10);

impl Elsewhere {
    fn new(place: &Location) -> anyhow::Result<Self> {
        let folder = cp::staging();
        let rooms = std::fs::create_dir_all(&folder).and_then(|()| {
            let mut making = tempfile::Builder::new();
            making.prefix("written-").tempdir_in(&folder)
        });
        let rooms = rooms.with_context(|| {
            format!(
                "Cannot make a folder for files on their way in {}. Set MUX_STAGING to a folder \
                 with room for them.",
                folder.display()
            )
        })?;
        Ok(Self {
            place: Within(place.clone()),
            rooms,
            next: AtomicU64::new(0),
            space: tokio::sync::Mutex::default(),
        })
    }

    async fn space(&self) -> anyhow::Result<Room> {
        let place = &self.place.0;
        let (behind, _) = Vault::behind(place)?;
        let said = room::of(&place.to_string(), &behind).await?;
        Ok(said.unwrap_or_default())
    }

    /// Copies what `sources` hold to `path`, in the place of a file that is
    /// there.
    async fn bring(
        &self,
        mut sources: Vec<Arc<dyn Source>>,
        path: &str,
        is_folder: bool,
    ) -> anyhow::Result<()> {
        let (to, vault) = Vault::behind(&self.place.at(path, is_folder))?;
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

    /// Copies the file at `path` to `room`.
    async fn fetch(&self, path: &str, room: &str) -> anyhow::Result<()> {
        let source = self.place.look(path, false, None).await?.source;
        let room = Path::new(room);
        let (Some(folder), Some(name)) = (room.parent(), room.file_name()) else {
            bail!("{} has no name.", room.display());
        };
        let name = name.to_string_lossy();
        copied(vec![source], &name, |tree| {
            Folder::inside(tree.clone(), folder)
        })
        .await
    }

    async fn save(&self, room: &str, path: &str) -> anyhow::Result<()> {
        let arrived = Location::Local(room.to_owned());
        let (mode, mut all) = (Listing::Available, Selection::default());
        let sources = cp::read_sources(&arrived, None, None, &[], mode, &mut all).await?;
        self.bring(sources, path, false).await
    }

    async fn remove(&self, path: &str, is_folder: bool) -> anyhow::Result<()> {
        let left = manage::remove_quietly(&self.place.at(path, is_folder)).await?;
        if left > 0 {
            bail!(
                "{} in it cannot be read with this password. It was left there.",
                ui::plural(left, "thing")
            );
        }
        Ok(())
    }

    async fn copy(&self, from: &str, to: &str, is_folder: bool) -> anyhow::Result<()> {
        let source = self.place.look(from, is_folder, None).await?.source;
        self.bring(vec![source], to, is_folder).await
    }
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

/// Why something was not done, as whoever shows the place asks for it.
pub(super) fn told<T>(done: anyhow::Result<T>) -> Result<T, Failure> {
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

impl Keeper for Elsewhere {
    /// A place that did not answer is not asked again at once either.
    fn space(&self) -> Pending<'_, Room> {
        Box::pin(async {
            let mut space = self.space.lock().await;
            if let Some((asked, room)) = *space
                && asked.elapsed() < SPACE_LASTS
            {
                return Ok(room);
            }
            let room = self.space().await;
            *space = Some((Instant::now(), *room.as_ref().unwrap_or(&Room::default())));
            told(room)
        })
    }

    fn room(&self, _: &str) -> Result<String, Failure> {
        let next = self.next.fetch_add(1, Ordering::Relaxed);
        let room = self.rooms.path().join(next.to_string());
        let room = room.into_os_string().into_string();
        room.map_err(|room| {
            Failure::Fatal(format!(
                "{} is not written in UTF-8. Set MUX_STAGING to a folder that is.",
                Path::new(&room).display()
            ))
        })
    }

    /// Out of the folder that goes when mux ends.
    fn put_aside(&self, room: &str, path: &str) -> String {
        let name = path.rsplit('/').next().unwrap_or(path);
        let folder = cp::staging().join("unsaved");
        let number = Path::new(room).file_name().unwrap_or_default();
        let new = format!("{}-{}-{name}", std::process::id(), number.display());
        let new = folder.join(new);
        let moved = std::fs::create_dir_all(&folder).and_then(|()| std::fs::rename(room, &new));
        match moved {
            Ok(()) => new.display().to_string(),
            Err(_) => room.to_owned(),
        }
    }

    fn fetch<'a>(&'a self, path: &'a str, room: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { told(self.fetch(path, room).await) })
    }

    fn save<'a>(&'a self, room: &'a str, path: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { told(self.save(room, path).await) })
    }

    fn make_folder<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { told(manage::make_folder(&self.place.at(path, true)).await) })
    }

    fn remove<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, ()> {
        Box::pin(async move { told(self.remove(path, is_folder).await) })
    }

    fn remove_empty<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { told(manage::remove_folder(&self.place.at(path, true)).await) })
    }

    fn rename<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()> {
        let (from, to) = (self.place.at(from, is_folder), self.place.at(to, is_folder));
        Box::pin(async move { told(manage::rename(&from, &to).await) })
    }

    fn copy<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()> {
        Box::pin(async move { told(self.copy(from, to, is_folder).await) })
    }

    fn record<'a>(&'a self, path: &'a str, metadata: EntryMetadata) -> Pending<'a, ()> {
        Box::pin(async move { told(manage::record(&self.place.at(path, false), metadata).await) })
    }

    fn look<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, Shown> {
        Box::pin(async move { told(self.place.look(path, is_folder, None).await) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_given_in_a_place() {
        for (root, path, expected) in [
            ("/folder", "", "/folder"),
            ("/folder", "a/b", "/folder/a/b"),
            ("/", "a", "/a"),
            ("host:", "a", "host:a"),
            ("host:/folder/", "a", "host:/folder/a"),
            ("s3://bucket", "", "s3://bucket"),
            ("s3://bucket", "a", "s3://bucket/a/"),
            ("s3://bucket/folder", "", "s3://bucket/folder/"),
            ("s3://bucket/folder/", "a/b", "s3://bucket/folder/a/b/"),
            ("crypt:/folder//", "", "crypt:/folder"),
            ("crypt:/folder//", "a/b", "crypt:/folder//a/b/"),
            ("crypt:/folder//sub", "", "crypt:/folder//sub/"),
        ] {
            let within = Within(mux::locate(root).unwrap());
            assert_eq!(within.at(path, true).to_string(), expected, "{root}");
        }
    }
}
