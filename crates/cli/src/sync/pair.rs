//! Compare both complete snapshots before either folder may change.
//! Keep only the most recent common digests, local to this machine.

use super::Input;
use crate::Location;
use crate::artifact::{DEFAULT_CHUNK_SIZE, EntryKind, FileDigest, Hash, Tree};
use crate::engine;
use crate::filter;
use crate::mirror::pair::{ConflictCopy, Files, Merge, Policy, Updates, merge_filtered_with};
use crate::place::{Capabilities, Description, Failure, Pending, Reader, Source};
use anyhow::{Context, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::NamedTempFile;

/// Identity and cache metadata for a two-way sync pair.
#[derive(Debug, Clone)]
pub struct PairState {
    path: PathBuf,
    left_key: String,
    right_key: String,
    left_cache: bool,
    right_cache: bool,
}

impl PairState {
    fn from_path(path: PathBuf) -> Self {
        Self {
            path,
            left_key: String::new(),
            right_key: String::new(),
            left_cache: false,
            right_cache: false,
        }
    }
}

/// The two directions of a conflict-free comparison.
#[derive(Debug)]
pub struct Pair<'a> {
    left: Side<'a>,
    right: Side<'a>,
    state: PairState,
    previous_validators: BTreeMap<String, BTreeMap<String, String>>,
    plan: Merge,
}

#[derive(Debug)]
struct Side<'a> {
    sources: &'a [Arc<dyn Source>],
    tree: Arc<Tree>,
    observed: Files,
    seen_validators: BTreeMap<String, String>,
    written_validators: BTreeMap<String, String>,
}

/// Conflict copies sourced from one side, ready to be written to both folders
/// before either winning copy overwrites the original path.
#[derive(Debug)]
pub struct ConflictBatch {
    sources: [Arc<dyn Source>; 1],
    updates: Updates,
}

impl ConflictBatch {
    /// Input carrying only the renamed conflict copies to add on a destination.
    pub fn input(&self) -> Input<'_> {
        Input {
            selected: Some(Selection {
                updates: &self.updates,
                before: None,
            }),
            ..Input::places(&self.sources)
        }
    }
}

/// Keep the compared source and destination together with the plan.
#[derive(Debug)]
pub(super) struct Selection<'a> {
    pub(super) updates: &'a Updates,
    before: Option<&'a Side<'a>>,
}

impl Selection<'_> {
    /// An edited destination can still have its original size and timestamp.
    /// Re-read only the files that this direction would overwrite or remove.
    pub(super) async fn unchanged(&self, current: Option<&Tree>) -> Result<bool, engine::Error> {
        let mut checks = self
            .updates
            .replace
            .iter()
            .chain(&self.updates.remove)
            .peekable();
        if checks.peek().is_none() {
            return Ok(true);
        }
        let Some(before) = self.before else {
            return Ok(false);
        };
        let mut read = Vec::new();
        for (path, expected) in checks {
            let Some(now) = current else { return Ok(false) };
            let find = |tree: &Tree| {
                tree.entries()
                    .binary_search_by(|entry| entry.path.cmp(path))
            };
            let (Ok(old), Ok(new)) = (find(&before.tree), find(now)) else {
                return Ok(false);
            };
            if before.tree.entries()[old].kind != now.entries()[new].kind {
                return Ok(false);
            }
            read.push((old, expected));
        }
        let source = before.sources[0].as_ref();
        let digests = read.into_iter().map(|(old, expected)| async move {
            let digest = engine::inspect::digest(source, &before.tree, &[], old).await?;
            Ok::<_, Failure>(digest == *expected)
        });
        let mut is_same = true;
        let compared = engine::inspect::in_order(digests, |same| {
            is_same &= same;
            Ok(())
        });
        compared.await?;
        Ok(is_same)
    }
}

/// Present selected entries of a source under new conflict paths.
#[derive(Debug)]
struct RenamedSource {
    source: Arc<dyn Source>,
    specs: Vec<RenamedEntry>,
}

#[derive(Debug)]
enum RenamedEntry {
    Dir(usize),
    File {
        orig: usize,
        path: String,
        digest: FileDigest,
    },
}

impl RenamedSource {
    fn new(source: Arc<dyn Source>, tree: &Tree, copies: &[&ConflictCopy]) -> anyhow::Result<Self> {
        let mut dirs = BTreeSet::from([0usize]);
        let mut file_specs = Vec::with_capacity(copies.len());
        for copy in copies {
            let orig = tree
                .entries()
                .binary_search_by(|e| e.path.as_str().cmp(copy.source.as_str()))
                .ok()
                .context("Conflict source disappeared from snapshot.")?;
            for (i, _) in copy.source.match_indices('/') {
                let parent = &copy.source[..i];
                let idx = tree
                    .entries()
                    .binary_search_by(|e| e.path.as_str().cmp(parent))
                    .ok()
                    .context("Conflict parent directory missing from snapshot.")?;
                dirs.insert(idx);
            }
            file_specs.push((
                copy.path.clone(),
                RenamedEntry::File {
                    orig,
                    path: copy.path.clone(),
                    digest: copy.digest,
                },
            ));
        }
        let mut items: Vec<(String, RenamedEntry)> = dirs
            .into_iter()
            .filter(|&i| i != 0)
            .map(|i| (tree.entries()[i].path.clone(), RenamedEntry::Dir(i)))
            .chain(file_specs)
            .collect();
        items.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let mut specs = Vec::with_capacity(items.len() + 1);
        specs.push(RenamedEntry::Dir(0));
        specs.extend(items.into_iter().map(|(_, spec)| spec));
        Ok(Self { source, specs })
    }

    fn orig(&self, file: usize) -> Result<usize, Failure> {
        match self.specs.get(file) {
            Some(RenamedEntry::Dir(orig) | RenamedEntry::File { orig, .. }) => Ok(*orig),
            None => Err(Failure::Absent(format!("there is no file {file}"))),
        }
    }
}

impl Source for RenamedSource {
    fn capabilities(&self) -> Capabilities {
        self.source.capabilities()
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(async move {
            let whole = self.source.describe().await?;
            let missing =
                |place: usize| Failure::Fatal(format!("the source has no entry {place} to pick"));
            let mut entries = Vec::with_capacity(self.specs.len());
            let mut known = Vec::with_capacity(self.specs.len());
            for spec in &self.specs {
                match spec {
                    RenamedEntry::Dir(orig) => {
                        let entry = whole.entries.get(*orig).ok_or_else(|| missing(*orig))?;
                        let info = whole.known.get(*orig).ok_or_else(|| missing(*orig))?;
                        entries.push(entry.clone());
                        known.push(info.clone());
                    }
                    RenamedEntry::File { orig, path, digest } => {
                        let (mut entry, meta) = whole
                            .entries
                            .get(*orig)
                            .ok_or_else(|| missing(*orig))?
                            .clone();
                        let mut info = whole
                            .known
                            .get(*orig)
                            .ok_or_else(|| missing(*orig))?
                            .clone();
                        entry.path.clone_from(path);
                        info.digest = Some(*digest);
                        info.validator = digest.to_string().into_bytes();
                        entries.push((entry, meta));
                        known.push(info);
                    }
                }
            }
            Ok(Description {
                name: whole.name,
                entries,
                known,
            })
        })
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        match self.orig(file) {
            Ok(orig) => self.source.open(orig, offset, len),
            Err(failure) => Box::pin(std::future::ready(Err(failure))),
        }
    }

    fn read(&self, file: usize, offset: u64, len: u32) -> Pending<'_, Vec<u8>> {
        match self.orig(file) {
            Ok(orig) => self.source.read(orig, offset, len),
            Err(failure) => Box::pin(std::future::ready(Err(failure))),
        }
    }
}

impl<'a> Pair<'a> {
    /// Check the roots before reading them. An unordered pair uses the
    /// same state even if the next invocation reverses the command line.
    ///
    /// # Errors
    ///
    /// Refuses overlapping roots and state stored inside a sync root.
    pub async fn state(left: &Location, right: &Location) -> anyhow::Result<PairState> {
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
        let left_id = identity(left, roots[0].as_deref()).await?;
        let right_id = identity(right, roots[1].as_deref()).await?;
        let left_key = Hash::of(left_id.as_bytes()).to_string();
        let right_key = Hash::of(right_id.as_bytes()).to_string();
        let mut names = [left_id, right_id];
        names.sort();
        let id = Hash::of(&serde_json::to_vec(&names)?);
        Ok(PairState {
            path: pairs.join(format!("{id}.json")),
            left_key,
            right_key,
            left_cache: matches!(left, Location::Cloud(_)),
            right_cache: matches!(right, Location::Cloud(_)),
        })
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
        Self::compare_filtered_with(path, (left, &all), (right, &all), Policy::default()).await
    }

    /// Compare two selected snapshots under the default policy.
    ///
    /// # Errors
    ///
    /// As for [`Self::compare`].
    pub async fn compare_filtered(
        path: PathBuf,
        left: (&'a [Arc<dyn Source>], &filter::Selection),
        right: (&'a [Arc<dyn Source>], &filter::Selection),
    ) -> anyhow::Result<Self> {
        Self::compare_filtered_with(path, left, right, Policy::default()).await
    }

    /// Compare two selected snapshots under `policy`. Carry forward the
    /// previous digest for every excluded file until both sides are compared again.
    ///
    /// # Errors
    ///
    /// As for [`Self::compare`].
    pub async fn compare_filtered_with(
        path: PathBuf,
        left: (&'a [Arc<dyn Source>], &filter::Selection),
        right: (&'a [Arc<dyn Source>], &filter::Selection),
        policy: Policy,
    ) -> anyhow::Result<Self> {
        Self::compare_with(PairState::from_path(path), left, right, policy, false).await
    }

    /// Compare two selected snapshots using `state`, reusing cached cloud
    /// validators for unchanged objects unless `force_checksum` is set.
    ///
    /// # Errors
    ///
    /// As for [`Self::compare`].
    pub async fn compare_with(
        state: PairState,
        (left, first_walk): (&'a [Arc<dyn Source>], &filter::Selection),
        (right, second_walk): (&'a [Arc<dyn Source>], &filter::Selection),
        policy: Policy,
        force_checksum: bool,
    ) -> anyhow::Result<Self> {
        let saved = read(&state.path).with_context(|| {
            format!("Cannot read the last sync. Check {}", state.path.display())
        })?;
        let empty_cache = BTreeMap::new();
        let left_cached = saved
            .validators
            .get(&state.left_key)
            .unwrap_or(&empty_cache);
        let right_cached = saved
            .validators
            .get(&state.right_key)
            .unwrap_or(&empty_cache);
        let ((a, first, left_seen), (b, second, right_seen)) = tokio::try_join!(
            snapshot(
                left,
                &saved.common,
                left_cached,
                state.left_cache,
                force_checksum
            ),
            snapshot(
                right,
                &saved.common,
                right_cached,
                state.right_cache,
                force_checksum
            )
        )?;
        let plan = merge_filtered_with(
            (&a, &first, first_walk),
            (&b, &second, second_walk),
            saved.common,
            policy,
        );
        if !plan.conflicts.is_empty() {
            bail!(
                "Two-way sync conflict at {:?}. Resolve the differences or choose a --conflict policy, then retry. Neither folder was changed.",
                plan.conflicts
            );
        }
        Ok(Self {
            state,
            previous_validators: saved.validators,
            plan,
            left: Side {
                sources: left,
                tree: a,
                observed: first,
                seen_validators: left_seen,
                written_validators: BTreeMap::new(),
            },
            right: Side {
                sources: right,
                tree: b,
                observed: second,
                seen_validators: right_seen,
                written_validators: BTreeMap::new(),
            },
        })
    }

    /// Record provider validators returned atomically while writing updates
    /// to one side of the pair so the next run can skip re-reading them.
    pub fn record_validators(&mut self, right_side: bool, validators: BTreeMap<String, Vec<u8>>) {
        let (use_cache, target) = if right_side {
            (self.state.right_cache, &mut self.right.written_validators)
        } else {
            (self.state.left_cache, &mut self.left.written_validators)
        };
        if !use_cache {
            return;
        }
        for (path, bytes) in validators {
            if !bytes.is_empty() {
                target.insert(path, STANDARD.encode(&bytes));
            }
        }
    }

    /// Check the >50% mass-deletion guard across both sides before mutating
    /// either folder.
    ///
    /// # Errors
    ///
    /// Stops before either direction runs if either side would lose more than
    /// half of its files without `--force`.
    pub fn check_deletions(&self, force: bool) -> anyhow::Result<()> {
        if force {
            return Ok(());
        }
        for (side, remove) in [
            (&self.right, &self.plan.to_right.remove),
            (&self.left, &self.plan.to_left.remove),
        ] {
            let had = side
                .tree
                .entries()
                .iter()
                .skip(1)
                .filter(|entry| entry.is_file())
                .count();
            if remove.len() * 2 > had {
                bail!(
                    "This would remove {} of the {} files in one folder, which is more than half. \
                     If the deletions are intended, pass --force. Neither folder was changed.",
                    remove.len(),
                    had
                );
            }
        }
        Ok(())
    }

    /// Conflict copies to materialize on both folders before winners overwrite
    /// the original paths, tagged with whether the bytes come from the first folder.
    ///
    /// # Errors
    ///
    /// Returns an error if a conflict source is missing from its snapshot.
    pub fn conflict_batches(&self) -> anyhow::Result<Vec<(bool, ConflictBatch)>> {
        let mut batches = Vec::new();
        for (from_left, side) in [(true, &self.left), (false, &self.right)] {
            let group: Vec<&ConflictCopy> = self
                .plan
                .conflict_copies
                .iter()
                .filter(|c| c.from_left == from_left)
                .collect();
            if group.is_empty() {
                continue;
            }
            let source = side
                .sources
                .first()
                .context("Missing source for conflict copy.")?;
            let renamed = Arc::new(RenamedSource::new(Arc::clone(source), &side.tree, &group)?);
            let mut updates = Updates::default();
            for copy in group {
                updates.files.insert(copy.path.clone(), copy.digest);
            }
            batches.push((
                from_left,
                ConflictBatch {
                    sources: [renamed],
                    updates,
                },
            ));
        }
        Ok(batches)
    }

    fn direction<'b>(from: &'b Side<'b>, to: &'b Side<'b>, updates: &'b Updates) -> Input<'b> {
        Input {
            selected: Some(Selection {
                updates,
                before: Some(to),
            }),
            ..Input::places(from.sources)
        }
    }

    /// The selected updates and removals for the second folder.
    pub fn to_right(&self) -> Input<'_> {
        Self::direction(&self.left, &self.right, &self.plan.to_right)
    }

    /// The selected updates and removals for the first folder.
    pub fn to_left(&self) -> Input<'_> {
        Self::direction(&self.right, &self.left, &self.plan.to_left)
    }

    /// Publish a baseline only after both directions have succeeded.
    ///
    /// # Errors
    ///
    /// An I/O error leaves the previous baseline in place.
    pub fn save(self) -> anyhow::Result<()> {
        let dir = self
            .state
            .path
            .parent()
            .context("Missing pair state directory")?;
        std::fs::create_dir_all(dir)?;
        let mut validators = BTreeMap::new();
        for (key, use_cache, side, updates) in [
            (
                &self.state.left_key,
                self.state.left_cache,
                &self.left,
                &self.plan.to_left,
            ),
            (
                &self.state.right_key,
                self.state.right_cache,
                &self.right,
                &self.plan.to_right,
            ),
        ] {
            if !use_cache || key.is_empty() {
                continue;
            }
            let prev = self.previous_validators.get(key);
            let mut next = BTreeMap::new();
            for (path, common_digest) in &self.plan.common {
                if let Some(v) = side.written_validators.get(path) {
                    next.insert(path.clone(), v.clone());
                } else if !updates.files.contains_key(path)
                    && !updates.remove.contains_key(path)
                    && side.observed.get(path) == Some(common_digest)
                {
                    if let Some(v) = side.seen_validators.get(path) {
                        next.insert(path.clone(), v.clone());
                    }
                } else if !side.observed.contains_key(path)
                    && !updates.files.contains_key(path)
                    && !updates.remove.contains_key(path)
                    && let Some(v) = prev.and_then(|m| m.get(path))
                {
                    next.insert(path.clone(), v.clone());
                }
            }
            if !next.is_empty() {
                validators.insert(key.clone(), next);
            }
        }
        let mut temp = NamedTempFile::new_in(dir)?;
        let common: BTreeMap<_, _> = self
            .plan
            .common
            .into_iter()
            .map(|(p, d)| (p, d.to_string()))
            .collect();
        let stored = StateV2 {
            version: 2,
            common,
            validators,
        };
        serde_json::to_writer(&mut temp, &stored)?;
        temp.as_file().sync_all()?;
        temp.persist(self.state.path)?;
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

#[derive(Serialize, Deserialize)]
struct StateV2 {
    version: u32,
    common: BTreeMap<String, String>,
    #[serde(default)]
    validators: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredState {
    V2(StateV2),
    V1(BTreeMap<String, String>),
}

struct LoadedState {
    common: Files,
    validators: BTreeMap<String, BTreeMap<String, String>>,
}

fn read(path: &Path) -> anyhow::Result<LoadedState> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LoadedState {
                common: Files::new(),
                validators: BTreeMap::new(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    let (raw_common, validators) = match serde_json::from_slice::<StoredState>(&bytes)? {
        StoredState::V2(state) => {
            if state.version != 2 {
                bail!("Unsupported pair state version {}.", state.version);
            }
            (state.common, state.validators)
        }
        StoredState::V1(common) => (common, BTreeMap::new()),
    };
    let common = raw_common
        .into_iter()
        .map(|(p, d)| Ok((p, d.parse().map_err(anyhow::Error::msg)?)))
        .collect::<anyhow::Result<Files>>()?;
    Ok(LoadedState { common, validators })
}

async fn snapshot(
    sources: &[Arc<dyn Source>],
    last_common: &Files,
    cached_validators: &BTreeMap<String, String>,
    use_cache: bool,
    force_checksum: bool,
) -> anyhow::Result<(Arc<Tree>, Files, BTreeMap<String, String>)> {
    let source = sources.first().context("Choose a readable source.")?;
    let planned = engine::plan(sources, None, DEFAULT_CHUNK_SIZE).await?;
    let (planned, tree) = (&planned, &planned.tree);
    if tree.is_file()
        || tree
            .entries()
            .iter()
            .any(|e| matches!(e.kind, EntryKind::Symlink { .. }))
    {
        bail!("Use two existing folders containing only regular files and directories.");
    }
    let mut files = Files::new();
    let mut seen_validators = BTreeMap::new();
    let entries = tree.entries().iter().enumerate();
    let looked = entries
        .filter(|(_, e)| e.is_file())
        .map(|(i, entry)| async move {
            let known = &planned.known()[i];
            let encoded = (use_cache && !known.validator.is_empty())
                .then(|| STANDARD.encode(&known.validator));
            let digest = if let Some(FileDigest::Sha256(bytes)) = known.digest {
                FileDigest::Sha256(bytes)
            } else if use_cache
                && !force_checksum
                && let Some(validator) = encoded.as_ref()
                && cached_validators.get(&entry.path) == Some(validator)
                && let Some(&previous) = last_common.get(&entry.path)
            {
                previous
            } else {
                engine::inspect::digest(source.as_ref(), tree, &[], i).await?
            };
            Ok((entry, encoded, digest))
        });
    let looked = engine::inspect::in_order(looked, |(entry, encoded, digest)| {
        if let Some(validator) = encoded {
            seen_validators.insert(entry.path.clone(), validator);
        }
        files.insert(entry.path.clone(), digest);
        Ok::<_, anyhow::Error>(())
    });
    looked.await?;
    Ok((tree.clone(), files, seen_validators))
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
                    backup_dir: None,
                    suffix: String::new(),
                    force: false,
                    compare: crate::mirror::Compare::default(),
                    limits: engine::Options::default(),
                },
                Arc::new(|_| {}),
                |_| {},
            )
            .await;
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn a_late_destination_edit_is_not_deleted_by_two_way_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("pair.json");
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        for root in [&a, &b] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("file"), b"one").unwrap();
            std::fs::write(root.join("stay"), b"keep").unwrap();
        }
        Pair::compare(state.clone(), &folder(&a), &folder(&b))
            .await
            .unwrap()
            .save()
            .unwrap();
        std::fs::remove_file(a.join("file")).unwrap();
        let left = folder(&a);
        let right = folder(&b);
        let all = filter::Selection::default();
        let pair = Pair::compare_filtered_with(
            state,
            (&left, &all),
            (&right, &all),
            Policy {
                delete: true,
                conflict: crate::mirror::reconcile::Conflict::Stop,
            },
        )
        .await
        .unwrap();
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
                    remove: true,
                    trash: false,
                    backup_dir: None,
                    suffix: String::new(),
                    force: true,
                    compare: crate::mirror::Compare::default(),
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
