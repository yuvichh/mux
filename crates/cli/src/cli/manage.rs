//! File and folder management commands: `mkdir`, `rmdir`, `touch`, `rm`, `mv`.

#[cfg(any(feature = "ssh", feature = "cloud"))]
use super::reached;
use super::{
    cp::{self, Listing, Shown},
    exit::misuse,
    filters,
    tell::{Line, report},
    ui,
    vault::Vault,
};
use anyhow::{Context, bail};
use mux::artifact::{DEFAULT_CHUNK_SIZE, EntryKind, EntryMetadata, Timestamp, Tree};
use mux::filter::{Rules, Selection};
use mux::listing::removable;
use mux::store::{Folder, resolve_local};
use mux::{Location, engine};
#[cfg(any(feature = "ssh", feature = "cloud"))]
use mux::{engine::inspect::at_once, listing::rounds, place::Failure};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(clap::Args)]
pub(super) struct RmArgs {
    #[command(flatten)]
    filters: filters::Args,

    /// Files or folders to remove
    #[arg(required = true, value_name = "PLACE")]
    places: Vec<String>,

    /// Remove folders and their contents recursively
    #[arg(short = 'r', long)]
    recursive: bool,

    /// Say what would be removed without deleting anything
    #[arg(long)]
    dry_run: bool,
}

#[derive(clap::Args)]
pub(super) struct MvArgs {
    #[command(flatten)]
    filters: filters::Args,

    /// Sources to move, and last of all the destination
    #[arg(required = true, value_name = "PLACE")]
    places: Vec<String>,

    /// Say what would be moved without changing anything
    #[arg(long)]
    dry_run: bool,

    /// The most parts of a file to fetch at once from each source
    #[arg(long, default_value_t = 8, value_name = "N")]
    streams: usize,

    /// Give up after this long without receiving any data
    #[arg(long, default_value_t = 60, value_name = "SECONDS")]
    stall_timeout: u64,

    /// Cap average transfer speed (e.g. 500K, 10M, 2MB/s)
    #[arg(long, value_name = "RATE", value_parser = mux::filter::parse_rate)]
    bwlimit: Option<u64>,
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

fn check_local_target(raw: &str) -> anyhow::Result<PathBuf> {
    let trimmed = raw.trim_end_matches(['/', std::path::MAIN_SEPARATOR]);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return misuse(format!(
            "Refusing to modify {raw:?}. Name a specific file or folder."
        ));
    }
    let path = PathBuf::from(trimmed);
    if path.parent().is_none() || path.file_name().is_none() {
        return misuse(format!(
            "Refusing to modify root path {raw:?}. Name a specific file or folder."
        ));
    }
    Ok(path)
}

#[derive(Clone, Copy)]
enum SingleOp {
    Mkdir,
    Rmdir,
    Touch(Timestamp),
}

pub(super) async fn mkdir(places: &[String], json: bool) -> anyhow::Result<()> {
    apply_each(places, SingleOp::Mkdir, json).await
}

pub(super) async fn rmdir(places: &[String], json: bool) -> anyhow::Result<()> {
    apply_each(places, SingleOp::Rmdir, json).await
}

pub(super) async fn touch(places: &[String], json: bool) -> anyhow::Result<()> {
    apply_each(places, SingleOp::Touch(now()), json).await
}

async fn apply_each(places: &[String], op: SingleOp, json: bool) -> anyhow::Result<()> {
    let located: Vec<Location> = places
        .iter()
        .map(|p| mux::locate(p))
        .collect::<Result<_, _>>()?;
    for (raw, loc) in places.iter().zip(&located) {
        let (loc, vault) = &Vault::behind(loc)?;
        if let Some(vault) = vault {
            if matches!(op, SingleOp::Touch(_)) {
                return misuse(format!(
                    "`touch` cannot update {raw}: an encrypted file is never empty. `mux cp - \
                     {raw}` writes what it is given."
                ));
            }
            vault.fits().await?;
        }
        apply(raw, loc, op).await?;
        let line = match op {
            SingleOp::Mkdir => Line::Created { place: raw },
            SingleOp::Rmdir => Line::Removed {
                path: raw,
                dry_run: false,
            },
            SingleOp::Touch(_) => Line::Touched { place: raw },
        };
        report(json, &line, format_args!("{raw}"))?;
    }
    Ok(())
}

async fn apply(raw: &str, place: &Location, op: SingleOp) -> anyhow::Result<()> {
    match place {
        Location::Local(path) => apply_local(raw, path, op)?,
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => {
            let machine = reached::machine(remote).await?;
            match op {
                SingleOp::Mkdir => machine.mkdir(&remote.path).await?,
                SingleOp::Rmdir => machine.rmdir(&remote.path).await?,
                SingleOp::Touch(at) => machine.touch(&remote.path, at).await?,
            }
        }
        #[cfg(feature = "cloud")]
        Location::Cloud(cloud) => {
            let store = reached::store(cloud).await?;
            match op {
                SingleOp::Mkdir => store.mkdir(&cloud.path).await?,
                SingleOp::Rmdir => store.rmdir(&cloud.path).await?,
                SingleOp::Touch(at) => store.touch(&cloud.path, at).await?,
            }
        }
        _ => {
            let verb = match op {
                SingleOp::Mkdir => "`mkdir` cannot create",
                SingleOp::Rmdir => "`rmdir` cannot remove",
                SingleOp::Touch(_) => "`touch` cannot update",
            };
            return misuse(format!("{verb} {raw}. Choose a local, SSH or cloud path."));
        }
    }
    Ok(())
}

/// Makes a folder at `place`, and says nothing of it.
#[cfg(any(feature = "web", unix))]
pub(super) async fn make_folder(place: &Location) -> anyhow::Result<()> {
    let (real, _) = Vault::behind(place)?;
    apply(&place.to_string(), &real, SingleOp::Mkdir).await
}

/// Removes the folder at `place` if nothing lies in it, and says nothing of
/// it.
#[cfg(any(feature = "web", unix))]
pub(super) async fn remove_folder(place: &Location) -> anyhow::Result<()> {
    let (real, _) = Vault::behind(place)?;
    apply(&place.to_string(), &real, SingleOp::Rmdir).await
}

/// Gives what is at `place` this mode and time, as far as the place keeps
/// either.
#[cfg(any(feature = "web", unix))]
pub(super) async fn record(place: &Location, metadata: EntryMetadata) -> anyhow::Result<()> {
    let (real, _) = Vault::behind(place)?;
    match &real {
        Location::Local(path) => mux::store::record(Path::new(path), metadata)?,
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => {
            let machine = reached::machine(remote).await?;
            machine.record(&remote.path, metadata).await?;
        }
        // An object keeps neither once it is there.
        _ => {}
    }
    Ok(())
}

fn apply_local(raw: &str, path: &str, op: SingleOp) -> anyhow::Result<()> {
    match op {
        SingleOp::Mkdir => {
            let target = check_local_target(path)?;
            if let Ok(meta) = std::fs::metadata(&target) {
                if !meta.is_dir() {
                    bail!("{raw} already exists and is not a directory.");
                }
            } else {
                std::fs::create_dir_all(&target)
                    .with_context(|| format!("Cannot create directory {raw}"))?;
            }
        }
        SingleOp::Rmdir => {
            let target = check_local_target(path)?;
            let meta = std::fs::symlink_metadata(&target)
                .with_context(|| format!("Nothing is at {raw}"))?;
            if !meta.is_dir() {
                bail!("{raw} is not a directory. Use `mux rm` to remove a file.");
            }
            std::fs::remove_dir(&target).with_context(|| {
                format!("Cannot remove directory {raw}. If it is not empty, use `mux rm -r`.")
            })?;
        }
        SingleOp::Touch(at) => {
            if path.ends_with(['/', std::path::MAIN_SEPARATOR]) {
                return misuse(format!(
                    "{raw} ends with a slash. Give a file path for `mux touch`."
                ));
            }
            let target = check_local_target(path)?;
            let sys_time = UNIX_EPOCH
                + Duration::from_secs(u64::try_from(at.seconds).unwrap_or(0))
                + Duration::from_nanos(u64::from(at.nanos));
            match std::fs::symlink_metadata(&target) {
                Ok(meta) if meta.is_dir() => bail!("{raw} is a directory. Choose a file path."),
                Ok(meta) if meta.is_symlink() => {
                    bail!("{raw} is a symbolic link. Name the target file directly.");
                }
                Ok(_) => {
                    std::fs::File::options()
                        .write(true)
                        .open(&target)
                        .with_context(|| format!("Cannot open {raw}"))?
                        .set_modified(sys_time)
                        .with_context(|| format!("Cannot update timestamp on {raw}"))?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let file = std::fs::File::create(&target)
                        .with_context(|| format!("Cannot create {raw}"))?;
                    let _ = file.set_modified(sys_time);
                }
                Err(e) => return Err(e).with_context(|| format!("Cannot inspect {raw}")),
            }
        }
    }
    Ok(())
}

pub(super) async fn rm(args: &RmArgs, json: bool) -> anyhow::Result<()> {
    let rules = args.filters.read()?;
    let located: Vec<Location> = args
        .places
        .iter()
        .map(|p| mux::locate(p))
        .collect::<Result<_, _>>()?;
    for (raw, place) in args.places.iter().zip(&located) {
        let (place, vault) = &Vault::behind(place)?;
        let vault = vault.as_ref();
        let mut rules = rules.clone();
        if let Some(vault) = vault {
            vault.fits().await?;
            rules = vault.rules(&rules);
        }
        let removal = Removal {
            raw,
            vault,
            recursive: args.recursive,
            dry_run: args.dry_run,
            rules: &rules,
            say: Say::Of { json },
        };
        let left = remove_from(&removal, place).await?;
        say_left(vault, raw, &left);
    }
    Ok(())
}

/// Removes what is at `place` with all that lies in it, and says nothing of
/// it. Gives how many things were left there, because they are not
/// encrypted with the password that the place is.
#[cfg(any(feature = "web", unix))]
pub(super) async fn remove_quietly(place: &Location) -> anyhow::Result<usize> {
    let raw = place.to_string();
    let (real, vault) = &Vault::behind(place)?;
    let rules = Rules::default();
    let rules = match vault {
        Some(vault) => vault.rules(&rules),
        None => rules,
    };
    let removal = Removal {
        raw: &raw,
        vault: vault.as_ref(),
        recursive: true,
        dry_run: false,
        rules: &rules,
        say: Say::Nothing,
    };
    Ok(remove_from(&removal, real).await?.len())
}

/// Removes what is at `place`, and gives what was left there because the
/// rules leave it out.
async fn remove_from(removal: &Removal<'_>, place: &Location) -> anyhow::Result<BTreeSet<String>> {
    let raw = removal.raw;
    match place {
        Location::Local(path) => remove_local(removal, path).await,
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => remove_ssh(removal, remote).await,
        #[cfg(feature = "cloud")]
        Location::Cloud(cloud) => remove_cloud(removal, cloud).await,
        _ => misuse(format!(
            "`rm` cannot remove {raw}. Choose a local, SSH or cloud path."
        )),
    }
}

/// What is said of each thing that is removed.
#[derive(Clone, Copy)]
enum Say {
    Of {
        json: bool,
    },
    #[cfg(any(feature = "web", unix))]
    Nothing,
}

/// One place to remove, as the command line has it.
struct Removal<'a> {
    raw: &'a str,
    /// What the place is encrypted with, if it is.
    vault: Option<&'a Vault>,
    recursive: bool,
    dry_run: bool,
    rules: &'a Rules,
    say: Say,
}

impl Removal<'_> {
    /// Refuses a folder that is not to be removed with what is in it.
    fn check_folder(&self) -> anyhow::Result<()> {
        if self.recursive {
            return Ok(());
        }
        misuse(format!(
            "{} is a folder. Pass -r to remove it and its contents, or use `mux rmdir` for an \
             empty folder.",
            self.raw
        ))
    }

    /// Says that the entry at `path` in the place is removed.
    fn say(&self, path: &str) -> anyhow::Result<()> {
        #[cfg_attr(not(any(feature = "web", unix)), expect(irrefutable_let_patterns))]
        let Say::Of { json } = self.say else {
            return Ok(());
        };
        let shown = self.shown(path);
        report(
            json,
            &Line::Removed {
                path: &shown,
                dry_run: self.dry_run,
            },
            format_args!("remove\t{shown}"),
        )?;
        Ok(())
    }

    /// The entry at `path` in the place, as it is written.
    fn shown(&self, path: &str) -> String {
        let base = self.raw.trim_end_matches(['/', std::path::MAIN_SEPARATOR]);
        match self.vault {
            _ if path.is_empty() => base.to_owned(),
            Some(vault) => vault.below(path),
            None => format!("{base}/{path}"),
        }
    }
}

/// Says what in the encrypted folder `raw` was left there, and so the
/// folder.
fn say_left(vault: Option<&Vault>, raw: &str, excluded: &BTreeSet<String>) {
    let Some(vault) = vault else { return };
    let left_out = vault.sort(excluded);
    for (paths, why) in [
        (left_out.strange, "not encrypted with this password"),
        (left_out.unfinished, "a copy that was cut off"),
    ] {
        if let Some(first) = paths.first() {
            let things = ui::plural(paths.len(), "thing");
            eprintln!("note: left {things} in {raw}, {first} for one: {why}");
        }
    }
}

async fn remove_local(removal: &Removal<'_>, path: &str) -> anyhow::Result<BTreeSet<String>> {
    let raw = removal.raw;
    let target = check_local_target(path)?;
    let meta =
        std::fs::symlink_metadata(&target).with_context(|| format!("Nothing is at {raw}"))?;
    if !meta.is_dir() {
        removal.say("")?;
        if !removal.dry_run {
            std::fs::remove_file(&target).with_context(|| format!("Cannot remove {raw}"))?;
        }
        return Ok(BTreeSet::new());
    }
    removal.check_folder()?;
    let rules = removal.rules.clone();
    let scan_path = target.clone();
    let (scanned, selection) = tokio::task::spawn_blocking(move || {
        let mut selection = Selection::of_all(&rules);
        let scanned = mux::store::scan_filtered(&scan_path, DEFAULT_CHUNK_SIZE, &mut selection)?;
        Ok::<_, mux::store::Error>((scanned, selection))
    })
    .await
    .context("scanning folder was cut short")??;
    for path in selection.leftovers.iter().flatten() {
        removal.say(path)?;
        if !removal.dry_run {
            let on_disk = target.join(path);
            std::fs::remove_file(&on_disk)
                .with_context(|| format!("Cannot remove {}", removal.shown(path)))?;
        }
    }
    let tree = &scanned.tree;
    for idx in removable(tree, &selection.excluded, true) {
        let entry = &tree.entries()[idx];
        removal.say(&entry.path)?;
        if !removal.dry_run {
            let shown = removal.shown(&entry.path);
            let mut on_disk = target.clone();
            if !entry.path.is_empty() {
                on_disk.extend(entry.path.split('/'));
            }
            if entry.kind == EntryKind::Directory {
                std::fs::remove_dir(&on_disk)
                    .with_context(|| format!("Cannot remove folder {shown}"))?;
            } else {
                std::fs::remove_file(&on_disk).with_context(|| format!("Cannot remove {shown}"))?;
            }
        }
    }
    Ok(selection.excluded)
}

/// Removes the entries `picked` of `tree`, up to `most` at a time, and says each
/// that is gone.
#[cfg(any(feature = "ssh", feature = "cloud"))]
async fn remove_many<W>(
    most: usize,
    tree: &Tree,
    picked: Vec<usize>,
    remove: impl Fn(usize) -> W,
    say: impl Fn(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()>
where
    W: Future<Output = Result<(), Failure>>,
{
    for round in rounds(tree, picked) {
        let gone = round.into_iter().map(|at| {
            let removed = remove(at);
            async move {
                removed.await?;
                Ok(at)
            }
        });
        at_once(most, gone, |at| say(&tree.entries()[at].path)).await?;
    }
    Ok(())
}

/// Removes one entry of `tree`, which the inventory of a machine is of.
#[cfg(feature = "ssh")]
async fn machine_removes(
    inventory: &mux::ssh::Inventory,
    tree: &Tree,
    at: usize,
) -> Result<(), Failure> {
    if at == 0 {
        return inventory.remove_root().await;
    }
    inventory.remove(&tree.entries()[at].path).await
}

/// As [`machine_removes`], of a store. A folder of a bucket may be there only
/// in the names of its files, and is not to be asked for then.
#[cfg(feature = "cloud")]
async fn store_removes(
    inventory: &mux::cloud::Inventory,
    tree: &Tree,
    at: usize,
) -> Result<(), Failure> {
    if at == 0 {
        return inventory.remove_root(true).await;
    }
    let entry = &tree.entries()[at];
    inventory.remove(&entry.path, !entry.is_file(), true).await
}

#[cfg(feature = "ssh")]
async fn remove_ssh(
    removal: &Removal<'_>,
    remote: &mux::Remote,
) -> anyhow::Result<BTreeSet<String>> {
    let trimmed = remote.path.trim_end_matches('/');
    if trimmed.is_empty() {
        return misuse("Refusing to remove the SSH home or root directory. Give a named path.");
    }
    let machine = reached::machine(remote).await?;
    let mut selection = Selection::of_all(removal.rules);
    let inventory = machine.inventory_filtered(trimmed, &mut selection).await?;
    let leftovers = selection.leftovers.unwrap_or_default();
    if inventory.tree().is_none() && leftovers.is_empty() {
        bail!("Nothing is at {}.", removal.raw);
    }
    if inventory.tree().is_some_and(|tree| !tree.is_file()) {
        removal.check_folder()?;
    }
    let inventory = &inventory;
    let gone = leftovers.into_iter().map(|path| async move {
        if !removal.dry_run {
            inventory.remove_leftover(&path).await?;
        }
        Ok(path)
    });
    at_once(inventory.at_once(), gone, |path| removal.say(&path)).await?;
    let Some(tree) = inventory.tree() else {
        return Ok(selection.excluded);
    };
    let picked = removable(tree, &selection.excluded, true);
    let gone = |at| async move {
        if removal.dry_run {
            return Ok(());
        }
        machine_removes(inventory, tree, at).await
    };
    remove_many(inventory.at_once(), tree, picked, gone, |path| {
        removal.say(path)
    })
    .await?;
    Ok(selection.excluded)
}

#[cfg(feature = "cloud")]
async fn remove_cloud(
    removal: &Removal<'_>,
    cloud: &mux::Cloud,
) -> anyhow::Result<BTreeSet<String>> {
    let raw = removal.raw;
    let trimmed = cloud.path.trim_matches('/');
    if trimmed.is_empty() {
        return misuse(format!(
            "Refusing to remove the root of {raw}. Give a specific path inside the store."
        ));
    }
    let store = reached::store(cloud).await?;
    let mut selection = Selection::of_all(removal.rules);
    let name = trimmed.rsplit('/').next().unwrap_or("root");
    let inventory = store
        .inventory_filtered(trimmed, name, &mut selection)
        .await?;
    let Some(tree) = inventory.tree() else {
        bail!("Nothing is at {raw}.");
    };
    if !tree.is_file() {
        removal.check_folder()?;
    }
    let inventory = &inventory;
    let leftovers = selection.leftovers.unwrap_or_default();
    let gone = leftovers.into_iter().map(|path| async move {
        if !removal.dry_run {
            inventory.remove(&path, false, true).await?;
        }
        Ok(path)
    });
    at_once(inventory.at_once(), gone, |path| removal.say(&path)).await?;
    let mut picked = removable(tree, &selection.excluded, true);
    picked.retain(|&at| inventory.holds(&tree.entries()[at].path));
    let gone = |at| async move {
        if removal.dry_run {
            return Ok(());
        }
        store_removes(inventory, tree, at).await
    };
    remove_many(inventory.at_once(), tree, picked, gone, |path| {
        removal.say(path)
    })
    .await?;
    Ok(selection.excluded)
}

pub(super) async fn mv(args: &MvArgs, json: bool) -> anyhow::Result<()> {
    let Some((to_raw, from_raws)) = args.places.split_last() else {
        return misuse("Say what to move, and then where to move it.");
    };
    if from_raws.is_empty() {
        return misuse("Say what to move, and then where to move it.");
    }
    let mut rules = args.filters.read()?;
    let to = mux::locate(to_raw)?;
    if !matches!(
        to,
        Location::Local(_) | Location::Remote(_) | Location::Cloud(_) | Location::Crypt(_)
    ) {
        return misuse(format!(
            "`mv` cannot move into {to_raw}. Choose a local, SSH or cloud destination."
        ));
    }
    let sources: Vec<Location> = from_raws
        .iter()
        .map(|s| mux::locate(s))
        .collect::<Result<_, _>>()?;
    for (raw, src) in from_raws.iter().zip(&sources) {
        if !matches!(
            src,
            Location::Local(_) | Location::Remote(_) | Location::Cloud(_) | Location::Crypt(_)
        ) {
            return misuse(format!(
                "`mv` cannot move from {raw}. Choose a local, SSH or cloud source."
            ));
        }
        if matches!(src, Location::Crypt(_)) != matches!(to, Location::Crypt(_)) {
            return misuse(format!(
                "`mv` does not encrypt or decrypt. Copy with `mux cp {raw} {to_raw}`, and then \
                 remove {raw} with `mux rm`."
            ));
        }
    }
    // Both places have one password, so what is encrypted is moved as it is.
    let (to, vault) = Vault::behind(&to)?;
    let plain = rules.is_empty();
    if let Some(vault) = &vault {
        vault.fits().await?;
        rules = vault.rules(&rules);
    }
    for (from_raw, src) in from_raws.iter().zip(&sources) {
        let (src, from) = &Vault::behind(src)?;
        if let Some(from) = from {
            if from.is_all_of_it() {
                return misuse(format!(
                    "{from_raw} is all of an encrypted folder, whose own name is not encrypted. \
                     Name something in it, or move the folder itself without `crypt:`."
                ));
            }
            from.fits().await?;
        }
        let moving = Moving {
            from_raw,
            to_raw,
            from: from.as_ref(),
            vault: vault.as_ref(),
            dry_run: args.dry_run,
            json,
        };
        if plain && try_same_place_move(&moving, src, &to).await? {
            continue;
        }
        move_across(&moving, src, &to, args, &rules).await?;
    }
    Ok(())
}

/// Moves what is at `from` to `to`, which is in the same place, and says
/// nothing of it.
#[cfg(any(feature = "web", unix))]
pub(super) async fn rename(from: &Location, to: &Location) -> anyhow::Result<()> {
    let (from, _) = &Vault::behind(from)?;
    let (to, _) = &Vault::behind(to)?;
    match (from, to) {
        (Location::Local(from), Location::Local(to)) => {
            std::fs::rename(from, to).with_context(|| format!("Cannot move {from} to {to}"))?;
        }
        #[cfg(feature = "ssh")]
        (Location::Remote(a), Location::Remote(b)) => {
            let machine = reached::machine(a).await?;
            machine.rename(&a.path, &b.path).await?;
        }
        #[cfg(feature = "cloud")]
        (Location::Cloud(a), Location::Cloud(b)) => {
            let store = reached::store(a).await?;
            store.move_path(&a.path, &b.path, false).await?;
        }
        _ => return misuse(format!("{from} cannot be moved.")),
    }
    Ok(())
}

/// One thing to move, as the command line has it.
struct Moving<'a> {
    from_raw: &'a str,
    to_raw: &'a str,
    /// The encrypted places it is moved from and to, if they are encrypted.
    from: Option<&'a Vault>,
    vault: Option<&'a Vault>,
    dry_run: bool,
    json: bool,
}

impl Moving<'_> {
    /// The place `real`, as the command line would name it.
    fn shown(&self, real: &str) -> String {
        self.vault
            .map_or_else(|| real.to_owned(), |vault| vault.shown(real))
    }

    /// Says that `source` is moved, and is now at `destination`.
    fn say(&self, source: &str, destination: &str) -> anyhow::Result<()> {
        report(
            self.json,
            &Line::Moved {
                source,
                destination,
                dry_run: self.dry_run,
            },
            format_args!("move\t{source}\t{destination}"),
        )?;
        Ok(())
    }
}

async fn try_same_place_move(
    moving: &Moving<'_>,
    src: &Location,
    to: &Location,
) -> anyhow::Result<bool> {
    match (src, to) {
        (Location::Local(src_str), Location::Local(dst_str)) => {
            move_local_same(moving, src_str, dst_str)
        }
        #[cfg(feature = "ssh")]
        (Location::Remote(a), Location::Remote(b)) if a.host == b.host && a.port == b.port => {
            move_ssh_same(moving, a, b).await?;
            Ok(true)
        }
        #[cfg(feature = "cloud")]
        (Location::Cloud(a), Location::Cloud(b))
            if a.scheme == b.scheme && a.bucket == b.bucket =>
        {
            move_cloud_same(moving, a, b).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn check_local_move_overlap(
    from_raw: &str,
    src_path: &Path,
    dst_path: &Path,
    reject_same: bool,
) -> anyhow::Result<()> {
    let is_dir = std::fs::symlink_metadata(src_path).is_ok_and(|m| m.is_dir());
    if is_dir
        && let (Ok(c_src), Ok(r_dst)) = (src_path.canonicalize(), resolve_local(dst_path))
        && r_dst.starts_with(&c_src)
    {
        return misuse(format!("Cannot move {from_raw} into itself."));
    }
    if reject_same
        && let (Ok(r_src), Ok(r_dst)) = (resolve_local(src_path), resolve_local(dst_path))
        && (r_src == r_dst || r_dst.starts_with(&r_src) || r_src.starts_with(&r_dst))
    {
        return misuse(format!("Cannot move {from_raw} onto or inside itself."));
    }
    Ok(())
}

fn move_local_same(moving: &Moving<'_>, src_str: &str, dst_str: &str) -> anyhow::Result<bool> {
    let from_raw = moving.from_raw;
    let src_path = check_local_target(src_str)?;
    if !src_path.exists() && std::fs::symlink_metadata(&src_path).is_err() {
        bail!("Nothing is at {from_raw}.");
    }
    let (folder, name) = cp::destination(dst_str);
    let final_name = match name {
        Some(name) => name,
        None => src_path
            .file_name()
            .context("Source has no file name.")?
            .to_string_lossy()
            .into_owned(),
    };
    let dst_path = folder.join(&final_name);
    check_local_move_overlap(from_raw, &src_path, &dst_path, false)?;
    let dst_shown = moving.shown(&dst_path.to_string_lossy());
    if moving.dry_run {
        moving.say(from_raw, &dst_shown)?;
        return Ok(true);
    }
    if !folder.exists() {
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("Cannot create folder {}", folder.display()))?;
    }
    match std::fs::rename(&src_path, &dst_path) {
        Ok(()) => {
            moving.say(from_raw, &dst_shown)?;
            Ok(true)
        }
        Err(e) if is_cross_device(&e) => Ok(false),
        Err(e) => Err(e).with_context(|| format!("Cannot move {from_raw} to {dst_shown}")),
    }
}

#[cfg(feature = "ssh")]
async fn move_ssh_same(
    moving: &Moving<'_>,
    a: &mux::Remote,
    b: &mux::Remote,
) -> anyhow::Result<()> {
    let from_raw = moving.from_raw;
    let machine = reached::machine(a).await?;
    let src_path = a.path.trim_end_matches('/');
    let src_name = src_path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .context("Source SSH path has no name.")?;
    let dst_is_dir = b.path.is_empty()
        || b.path.ends_with('/')
        || machine.is_folder(&b.path).await? == Some(true);
    let dst_path = if dst_is_dir {
        let dir = b.path.trim_end_matches('/');
        if dir.is_empty() {
            src_name.to_owned()
        } else {
            format!("{dir}/{src_name}")
        }
    } else {
        b.path.clone()
    };
    if mux::mirror::overlap(src_path, &dst_path) && src_path != dst_path {
        return misuse(format!("Cannot move {from_raw} into itself."));
    }
    let dst_shown = mux::Remote {
        path: dst_path.clone(),
        ..b.clone()
    }
    .to_string();
    if !moving.dry_run {
        if let Some((parent, _)) = dst_path.rsplit_once('/')
            && !parent.is_empty()
        {
            machine.mkdir(parent).await?;
        }
        machine.rename(src_path, &dst_path).await?;
    }
    moving.say(from_raw, &moving.shown(&dst_shown))
}

#[cfg(feature = "cloud")]
async fn move_cloud_same(
    moving: &Moving<'_>,
    a: &mux::Cloud,
    b: &mux::Cloud,
) -> anyhow::Result<()> {
    let store = reached::store(a).await?;
    let src_path = a.path.trim_matches('/');
    let src_name = src_path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .context("Source cloud path has no name.")?;
    let dst_is_dir = b.folder || b.path.is_empty() || store.is_folder(&b.path).await?;
    let dst_path = if dst_is_dir {
        let dir = b.path.trim_matches('/');
        if dir.is_empty() {
            src_name.to_owned()
        } else {
            format!("{dir}/{src_name}")
        }
    } else {
        b.path.trim_matches('/').to_owned()
    };
    let pairs = store.move_path(src_path, &dst_path, moving.dry_run).await?;
    for (src, dst) in pairs {
        let src = moving.from.map_or(src.clone(), |vault| vault.shown(&src));
        moving.say(&src, &moving.shown(&dst))?;
    }
    Ok(())
}

fn is_cross_device(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::CrossesDevices
}

#[cfg(any(feature = "ssh", feature = "cloud"))]
fn same_or_inside(src_p: &str, dst_p: &str) -> bool {
    if src_p == dst_p {
        return true;
    }
    if !src_p.is_empty()
        && dst_p
            .strip_prefix(src_p)
            .is_some_and(|rest| rest.starts_with('/'))
    {
        return true;
    }
    if let Some(name) = src_p.rsplit('/').next().filter(|n| !n.is_empty()) {
        let into = if dst_p.is_empty() {
            name.to_owned()
        } else {
            format!("{dst_p}/{name}")
        };
        if into == src_p {
            return true;
        }
    }
    false
}

fn check_cross_move_overlap(from_raw: &str, src: &Location, to: &Location) -> anyhow::Result<()> {
    match (src, to) {
        (Location::Local(src_str), Location::Local(dst_str)) => {
            let src_path = check_local_target(src_str)?;
            let (folder, name) = cp::destination(dst_str);
            let final_name = match name {
                Some(name) => name,
                None => src_path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            };
            check_local_move_overlap(from_raw, &src_path, &folder.join(final_name), true)
        }
        #[cfg(feature = "ssh")]
        (Location::Remote(a), Location::Remote(b))
            if a.host == b.host
                && a.port == b.port
                && same_or_inside(a.path.trim_end_matches('/'), b.path.trim_end_matches('/')) =>
        {
            misuse(format!("Cannot move {from_raw} onto or inside itself."))
        }
        #[cfg(feature = "cloud")]
        (Location::Cloud(a), Location::Cloud(b))
            if a.scheme == b.scheme
                && a.bucket == b.bucket
                && same_or_inside(a.path.trim_matches('/'), b.path.trim_matches('/')) =>
        {
            misuse(format!("Cannot move {from_raw} onto or inside itself."))
        }
        _ => Ok(()),
    }
}

async fn move_across(
    moving: &Moving<'_>,
    src: &Location,
    to: &Location,
    args: &MvArgs,
    rules: &Rules,
) -> anyhow::Result<()> {
    let from_raw = moving.from_raw;
    check_cross_move_overlap(from_raw, src, to)?;
    let local_to = match to {
        Location::Local(p) => Some(p.as_str()),
        _ => None,
    };
    let mut selection = Selection::new(rules);
    let sources =
        cp::read_sources(src, local_to, None, &[], Listing::Complete, &mut selection).await?;
    let planned = engine::plan(&sources, None, DEFAULT_CHUNK_SIZE).await?;
    let tree = planned.tree;
    if moving.dry_run {
        return moving.say(from_raw, moving.to_raw);
    }
    let limits = engine::Options {
        requests_per_supplier: args.streams.max(1),
        stall_timeout: Duration::from_secs(args.stall_timeout),
        bandwidth_limit: args.bwlimit,
        ..engine::Options::default()
    };
    let (dst_shown, skipped_links) = copy_for_move(moving, to, sources, limits).await?;
    let mut protected = selection.excluded;
    say_left(moving.from, from_raw, &protected);
    if skipped_links > 0 {
        for entry in tree.entries() {
            if matches!(entry.kind, EntryKind::Symlink { .. }) {
                protected.insert(entry.path.clone());
            }
        }
        eprintln!(
            "note: kept {} on source because destination cannot represent links",
            ui::plural(skipped_links, "link")
        );
    }
    remove_moved_source(from_raw, src, &tree, &protected).await?;
    moving.say(from_raw, &moving.shown(&dst_shown))
}

async fn run_move_copy<S, F>(
    showing: Shown,
    sources: Vec<Arc<dyn mux::place::Source>>,
    name: Option<String>,
    limits: engine::Options,
    make: F,
) -> anyhow::Result<(engine::Copied, Option<Arc<S>>)>
where
    S: mux::place::Source + mux::place::Sink + 'static,
    F: Fn(&Arc<Tree>) -> S,
{
    let sink = std::sync::OnceLock::new();
    let copied = engine::copy_with(
        sources,
        name,
        DEFAULT_CHUNK_SIZE,
        |t| {
            showing.copying(t);
            sink.get_or_init(|| Arc::new(make(t))).clone()
        },
        limits,
        showing.observer(),
        engine::CopyMode::Replacing,
    )
    .await;
    showing.done();
    Ok((copied?, sink.into_inner()))
}

async fn copy_for_move(
    moving: &Moving<'_>,
    to: &Location,
    sources: Vec<Arc<dyn mux::place::Source>>,
    limits: engine::Options,
) -> anyhow::Result<(String, usize)> {
    let (from_raw, to_raw, json) = (moving.from_raw, moving.to_raw, moving.json);
    match to {
        Location::Local(dst) => {
            let (folder, name) = cp::destination(dst);
            let showing = Shown::new(json, from_raw, to_raw, &folder);
            showing.through(moving.vault);
            let (copied, _) = run_move_copy(showing, sources, name, limits, |t| {
                Folder::inside(t.clone(), &folder)
            })
            .await?;
            let saved = folder.join(copied.tree.name());
            Ok((saved.to_string_lossy().into_owned(), 0))
        }
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => {
            let machine = reached::machine(remote).await?;
            let path = remote.path.as_str();
            let is_dir = path.is_empty()
                || path.ends_with('/')
                || machine.is_folder(path).await? == Some(true);
            let (dir, name) = if is_dir {
                (path.to_owned(), None)
            } else {
                match path.rsplit_once('/') {
                    Some(("", n)) => ("/".to_owned(), Some(n.to_owned())),
                    Some((d, n)) => (d.to_owned(), Some(n.to_owned())),
                    None => (String::new(), Some(path.to_owned())),
                }
            };
            let showing = Shown::exact(json, from_raw, to_raw);
            showing.through(moving.vault);
            let (copied, made) = run_move_copy(showing, sources, name, limits, |t| {
                mux::ssh::RemoteFolder::inside(&machine, t.clone(), &dir)
            })
            .await?;
            let skipped = made.map_or(0, |p| p.skipped_links());
            let final_path = if dir.is_empty() {
                copied.tree.name().to_owned()
            } else if dir.ends_with('/') {
                format!("{dir}{}", copied.tree.name())
            } else {
                format!("{dir}/{}", copied.tree.name())
            };
            let shown = mux::Remote {
                path: final_path,
                ..remote.clone()
            }
            .to_string();
            Ok((shown, skipped))
        }
        #[cfg(feature = "cloud")]
        Location::Cloud(cloud) => {
            let store = reached::store(cloud).await?;
            let staging = cp::staging_for(cloud);
            let is_dir = cloud.folder || store.is_folder(&cloud.path).await?;
            let (dir, name) = if is_dir {
                (cloud.path.clone(), None)
            } else {
                let (d, n) = cloud
                    .path
                    .rsplit_once('/')
                    .unwrap_or(("", cloud.path.as_str()));
                (d.to_owned(), Some(n.to_owned()))
            };
            let showing = Shown::exact(json, from_raw, to_raw);
            showing.through(moving.vault);
            let (copied, made) = run_move_copy(showing, sources, name, limits, |t| {
                mux::cloud::Stored::inside(&store, t.clone(), &dir, &staging).directly()
            })
            .await?;
            let skipped = made.map_or(0, |p| p.left_out());
            let final_path = if dir.is_empty() {
                copied.tree.name().to_owned()
            } else {
                format!("{}/{}", dir.trim_end_matches('/'), copied.tree.name())
            };
            let shown = mux::Cloud {
                path: final_path,
                folder: false,
                ..cloud.clone()
            }
            .to_string();
            Ok((shown, skipped))
        }
        _ => misuse(format!("`mv` cannot move into {to_raw}.")),
    }
}

async fn remove_moved_source(
    from_raw: &str,
    src: &Location,
    tree: &Tree,
    protected: &BTreeSet<String>,
) -> anyhow::Result<()> {
    match src {
        Location::Local(path) => {
            let target = check_local_target(path)?;
            for idx in removable(tree, protected, true) {
                let entry = &tree.entries()[idx];
                let mut on_disk = target.clone();
                if !entry.path.is_empty() {
                    on_disk.extend(entry.path.split('/'));
                }
                if entry.kind == EntryKind::Directory {
                    std::fs::remove_dir(&on_disk)
                        .with_context(|| format!("Cannot remove source folder {from_raw}"))?;
                } else {
                    std::fs::remove_file(&on_disk)
                        .with_context(|| format!("Cannot remove source {from_raw}"))?;
                }
            }
            Ok(())
        }
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => {
            let machine = reached::machine(remote).await?;
            let inventory = machine
                .inventory_filtered(remote.path.trim_end_matches('/'), &mut Selection::default())
                .await?;
            let picked = removable(tree, protected, true);
            let gone = |at| machine_removes(&inventory, tree, at);
            remove_many(inventory.at_once(), tree, picked, gone, |_| Ok(())).await
        }
        #[cfg(feature = "cloud")]
        Location::Cloud(cloud) => {
            let store = reached::store(cloud).await?;
            let trimmed = cloud.path.trim_matches('/');
            let name = trimmed.rsplit('/').next().unwrap_or("root");
            let inventory = store
                .inventory_filtered(trimmed, name, &mut Selection::default())
                .await?;
            let mut picked = removable(tree, protected, true);
            picked.retain(|&at| inventory.holds(&tree.entries()[at].path));
            let gone = |at| store_removes(&inventory, tree, at);
            remove_many(inventory.at_once(), tree, picked, gone, |_| Ok(())).await
        }
        _ => Ok(()),
    }
}
