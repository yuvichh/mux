//! Compare both complete snapshots before either folder may change.
//! Keep only the most recent common digests, local to this machine.

use super::Input;
use crate::Location;
use crate::artifact::{DEFAULT_CHUNK_SIZE, EntryKind, Hash, Tree};
use crate::engine;
use crate::filter;
use crate::mirror::pair::{Files, Merge, Updates, merge_filtered};
use crate::place::Source;
use anyhow::{Context, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::NamedTempFile;

/// The two directions of a conflict-free comparison.
#[derive(Debug)]
pub struct Pair<'a> {
    left: Side<'a>,
    right: Side<'a>,
    path: PathBuf,
    plan: Merge,
}

#[derive(Debug)]
struct Side<'a> {
    sources: &'a [Arc<dyn Source>],
    tree: Arc<Tree>,
}

/// Keep the compared source and destination together with the plan.
#[derive(Debug)]
pub(super) struct Selection<'a> {
    pub(super) updates: &'a Updates,
    before: &'a Side<'a>,
}

impl Selection<'_> {
    /// An edited destination can still have its original size and timestamp.
    /// Re-read only the files that this direction would overwrite.
    pub(super) async fn unchanged(&self, current: Option<&Tree>) -> Result<bool, engine::Error> {
        for (path, expected) in &self.updates.replace {
            let Some(now) = current else { return Ok(false) };
            let find = |tree: &Tree| {
                tree.entries()
                    .binary_search_by(|entry| entry.path.cmp(path))
            };
            let (Ok(old), Ok(new)) = (find(&self.before.tree), find(now)) else {
                return Ok(false);
            };
            if self.before.tree.entries()[old].kind != now.entries()[new].kind {
                return Ok(false);
            }
            let source = &self.before.sources[0];
            let digest =
                engine::inspect::stream(source.as_ref(), &self.before.tree, old, |_| Ok(()))
                    .await?;
            if digest != *expected {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl<'a> Pair<'a> {
    /// Check the roots before reading them. An unordered pair uses the
    /// same state even if the next invocation reverses the command line.
    ///
    /// # Errors
    ///
    /// Refuses overlapping roots and state stored inside a sync root.
    pub async fn state(left: &Location, right: &Location) -> anyhow::Result<PathBuf> {
        let roots = [local(left)?, local(right)?];
        if let [Some(a), Some(b)] = &roots
            && (a.starts_with(b) || b.starts_with(a))
        {
            bail!("Choose two separate folders. A sync root cannot contain the other.");
        }
        if let (Location::Cloud(a), Location::Cloud(b)) = (left, right)
            && a.scheme == b.scheme
            && a.bucket == b.bucket
            && crate::mirror::overlap(&a.path, &b.path)
        {
            bail!("Choose non-overlapping cloud folders.");
        }
        let staging = std::env::var_os("MUX_STAGING")
            .filter(|x| !x.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::cache_dir().map(|p| p.join("mux/staging")))
            .context("Set MUX_STAGING to a private directory outside both folders.")?;
        let mut ancestor = std::path::absolute(&staging)?;
        while !ancestor.try_exists()? && ancestor.pop() {}
        let resolved = ancestor
            .canonicalize()?
            .join(staging_tail(&staging, &ancestor)?);
        let pairs = resolved.join("pairs");
        let pairs = match pairs.symlink_metadata() {
            Ok(meta) if meta.is_dir() => pairs.canonicalize()?,
            Ok(_) => {
                bail!("Use a private directory for MUX_STAGING/pairs without a symbolic link.")
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => pairs,
            Err(error) => return Err(error.into()),
        };
        for root in roots.iter().flatten() {
            if resolved.starts_with(root) || pairs.starts_with(root) {
                bail!("Set MUX_STAGING to a private directory outside both sync roots.");
            }
        }
        let mut names = [
            identity(left, roots[0].as_deref()).await?,
            identity(right, roots[1].as_deref()).await?,
        ];
        names.sort();
        let id = Hash::of(&serde_json::to_vec(&names)?);
        Ok(pairs.join(format!("{id}.json")))
    }

    /// Hash both roots and stop on every conflicting edit before writing.
    ///
    /// # Errors
    ///
    /// Refuses unreadable state, partial snapshots, conflicts and links.
    pub async fn compare(
        path: PathBuf,
        left: &'a [Arc<dyn Source>],
        right: &'a [Arc<dyn Source>],
    ) -> anyhow::Result<Self> {
        let all = filter::Selection::default();
        Self::compare_filtered(path, (left, &all), (right, &all)).await
    }

    /// Compare two selected snapshots. Carry forward the previous digest
    /// for every excluded file until both sides are compared again.
    ///
    /// # Errors
    ///
    /// As for [`Self::compare`].
    pub async fn compare_filtered(
        path: PathBuf,
        (left, first_walk): (&'a [Arc<dyn Source>], &filter::Selection),
        (right, second_walk): (&'a [Arc<dyn Source>], &filter::Selection),
    ) -> anyhow::Result<Self> {
        let last = read(&path)
            .with_context(|| format!("Cannot read the last sync. Check {}", path.display()))?;
        let ((a, first), (b, second)) = tokio::try_join!(snapshot(left), snapshot(right))?;
        let plan = merge_filtered((&a, &first, first_walk), (&b, &second, second_walk), last);
        if !plan.conflicts.is_empty() {
            bail!(
                "Two-way sync conflict at {:?}. Resolve the differences and retry. Neither folder was changed.",
                plan.conflicts
            );
        }
        Ok(Self {
            path,
            plan,
            left: Side {
                sources: left,
                tree: a,
            },
            right: Side {
                sources: right,
                tree: b,
            },
        })
    }

    /// The selected files from the first folder.
    pub fn to_right(&self) -> Input<'_> {
        Input {
            selected: Some(Selection {
                updates: &self.plan.to_right,
                before: &self.right,
            }),
            ..Input::places(self.left.sources)
        }
    }

    /// The selected files from the second folder.
    pub fn to_left(&self) -> Input<'_> {
        Input {
            selected: Some(Selection {
                updates: &self.plan.to_left,
                before: &self.left,
            }),
            ..Input::places(self.right.sources)
        }
    }

    /// Publish a baseline only after both directions have succeeded.
    ///
    /// # Errors
    ///
    /// An I/O error leaves the previous baseline in place.
    pub fn save(self) -> anyhow::Result<()> {
        let dir = self.path.parent().context("Missing pair state directory")?;
        std::fs::create_dir_all(dir)?;
        let mut temp = NamedTempFile::new_in(dir)?;
        let values: BTreeMap<_, _> = self
            .plan
            .common
            .into_iter()
            .map(|(p, d)| (p, d.to_string()))
            .collect();
        serde_json::to_writer(&mut temp, &values)?;
        temp.as_file().sync_all()?;
        temp.persist(self.path)?;
        Ok(())
    }
}

fn staging_tail(staging: &Path, ancestor: &Path) -> anyhow::Result<PathBuf> {
    let absolute = std::path::absolute(staging)?;
    let rest = absolute.strip_prefix(ancestor)?;
    if rest
        .components()
        .any(|p| p == std::path::Component::ParentDir)
    {
        bail!("Use an absolute MUX_STAGING path without '..'.");
    }
    Ok(rest.to_owned())
}

fn local(place: &Location) -> anyhow::Result<Option<PathBuf>> {
    match place {
        Location::Local(path) => {
            let path = Path::new(path);
            if path
                .components()
                .collect::<PathBuf>()
                .symlink_metadata()?
                .is_symlink()
            {
                bail!("Name the sync folder directly instead of through a symbolic link.");
            }
            Ok(Some(path.canonicalize()?))
        }
        Location::Cloud(_) | Location::Remote(_) => Ok(None),
        _ => bail!("Two-way sync needs two existing local, SSH or cloud folders."),
    }
}

async fn identity(place: &Location, path: Option<&Path>) -> anyhow::Result<String> {
    if let Some(root) = path {
        return Ok(format!(
            "local:{}",
            root.to_str().context("Choose a UTF-8 folder name.")?
        ));
    }
    if let Location::Remote(remote) = place {
        return Ok(remote.to_string().trim_end_matches('/').to_owned());
    }
    #[cfg(feature = "cloud")]
    if let Location::Cloud(cloud) = place {
        let namespace = crate::cloud::Store::namespace(cloud).await?;
        return Ok(format!(
            "{}\0{namespace}",
            cloud.to_string().trim_end_matches('/')
        ));
    }
    bail!("Choose a local, SSH or cloud folder.")
}

fn read(path: &Path) -> anyhow::Result<Files> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Files::new()),
        Err(error) => return Err(error.into()),
    };
    let values: BTreeMap<String, String> = serde_json::from_slice(&bytes)?;
    values
        .into_iter()
        .map(|(p, d)| Ok((p, d.parse().map_err(anyhow::Error::msg)?)))
        .collect()
}

async fn snapshot(sources: &[Arc<dyn Source>]) -> anyhow::Result<(Arc<Tree>, Files)> {
    let source = sources.first().context("Choose a readable source.")?;
    let tree = engine::plan(sources, None, DEFAULT_CHUNK_SIZE).await?.tree;
    if tree.is_file()
        || tree
            .entries()
            .iter()
            .any(|e| matches!(e.kind, EntryKind::Symlink { .. }))
    {
        bail!("Use two existing folders containing only regular files and directories.");
    }
    let mut files = Files::new();
    for (i, entry) in tree
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_file())
    {
        let digest = engine::inspect::stream(source.as_ref(), &tree, i, |_| Ok(())).await?;
        files.insert(entry.path.clone(), digest);
    }
    Ok((tree, files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;

    fn folder(path: &Path) -> Vec<Arc<dyn Source>> {
        let found = store::scan(path, DEFAULT_CHUNK_SIZE).unwrap();
        vec![Arc::new(store::Folder::whole(
            Arc::new(found.tree),
            found.root,
        ))]
    }

    #[tokio::test]
    async fn a_late_destination_edit_is_not_overwritten_by_the_original_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("pair.json");
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        for root in [&a, &b] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("file"), b"one").unwrap();
        }
        Pair::compare(state.clone(), &folder(&a), &folder(&b))
            .await
            .unwrap()
            .save()
            .unwrap();
        std::fs::write(a.join("file"), b"two").unwrap();
        let left = folder(&a);
        let right = folder(&b);
        let pair = Pair::compare(state, &left, &right).await.unwrap();
        let path = b.join("file");
        let time = path.metadata().unwrap().modified().unwrap();
        std::fs::write(&path, b"new").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        let result = pair
            .to_right()
            .sync(
                &b,
                &super::super::Options {
                    remove: false,
                    trash: false,
                    force: false,
                    limits: engine::Options::default(),
                },
                Arc::new(|_| {}),
                |_| {},
            )
            .await;
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(result.is_err());
    }
}
