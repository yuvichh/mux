//! What `mux mount` looks into a place with, one folder at a time: a folder
//! of this machine, one on a machine reached by SSH, a store in the cloud, or
//! any of them encrypted.

#[cfg(feature = "cloud")]
use super::keeper::Within;
use super::{keeper::told, vault::Vault};
use anyhow::Context;
use mux::Location;
use mux::artifact::DEFAULT_CHUNK_SIZE;
use mux::engine;
use mux::keeper::{Inside, Looker, Manner, Shown};
use mux::place::{Pending, Source};
use mux::store::Disk;
use std::sync::Arc;

/// What looks into `place`. `None` for one that is always listed as a whole,
/// and does not change: a repository or an image.
pub(super) fn of(place: &Location) -> anyhow::Result<Option<Arc<dyn Looker>>> {
    let (behind, vault) = Vault::behind(place)?;
    let behind = match behind {
        Location::Local(root) => Behind::Disk(Disk::new(root)),
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => Behind::Machine(remote),
        #[cfg(feature = "cloud")]
        Location::Cloud(cloud) => Behind::Store(cloud),
        _ => return Ok(None),
    };
    Ok(Some(Arc::new(Folders { behind, vault })))
}

/// The folders of a place.
struct Folders {
    /// Where they are, under the names they have there.
    behind: Behind,
    /// What turns those into the ones that are shown.
    vault: Option<Vault>,
}

enum Behind {
    Disk(Disk),
    #[cfg(feature = "ssh")]
    Machine(mux::Remote),
    #[cfg(feature = "cloud")]
    Store(mux::Cloud),
}

impl Behind {
    /// What lies in the folder at `path`, and the path that this folder has
    /// in what is given.
    async fn look_into<'a>(&self, path: &'a str) -> anyhow::Result<(Arc<dyn Source>, &'a str)> {
        Ok(match self {
            Self::Disk(disk) => (disk.look_into(path).await?.shown.source, path),
            #[cfg(feature = "ssh")]
            Self::Machine(remote) => {
                let machine = super::reached::machine(remote).await?;
                let (found, _) = machine.look_into(&remote.path, path).await?;
                (Arc::new(found), path)
            }
            #[cfg(feature = "cloud")]
            Self::Store(cloud) => {
                // It is reached once, and not for each folder.
                super::reached::store(cloud).await?;
                let place = Within(Location::Cloud(cloud.clone()));
                (place.look(path, true, Some(1)).await?.source, "")
            }
        })
    }
}

impl Folders {
    async fn look_into(&self, path: &str) -> anyhow::Result<Inside> {
        let Some(vault) = &self.vault else {
            let (source, below) = self.behind.look_into(path).await?;
            return shown(source, below).await;
        };
        let sealed = vault.sealed(path)?;
        let (source, below) = self.behind.look_into(&sealed).await?;
        let below = if below.is_empty() { below } else { path };
        shown(vault.open(source).await?, below).await
    }
}

/// What `source` holds, in which the folder at `path` was looked into.
async fn shown(source: Arc<dyn Source>, path: &str) -> anyhow::Result<Inside> {
    let plan = engine::plan(std::slice::from_ref(&source), None, DEFAULT_CHUNK_SIZE).await?;
    let known = plan.known().to_vec();
    let mut entries = plan.tree.entries().iter();
    let folder = entries.position(|entry| entry.path == path);
    Ok(Inside {
        folder: folder.context("the folder is not in what was listed")?,
        shown: Shown {
            tree: plan.tree,
            source,
            known,
        },
    })
}

impl Looker for Folders {
    fn manner(&self) -> Manner {
        // An encrypted file is always written anew.
        let in_place = self.vault.is_none();
        match &self.behind {
            Behind::Disk(disk) => Manner {
                in_place,
                ..disk.manner()
            },
            #[cfg(feature = "ssh")]
            Behind::Machine(_) => Manner {
                in_place,
                has_folders: true,
            },
            #[cfg(feature = "cloud")]
            Behind::Store(cloud) => Manner {
                in_place: false,
                has_folders: !["s3", "gs", "az"].contains(&cloud.scheme.as_str()),
            },
        }
    }

    fn look_into<'a>(&'a self, path: &'a str) -> Pending<'a, Inside> {
        Box::pin(async move { told(self.look_into(path).await) })
    }
}
