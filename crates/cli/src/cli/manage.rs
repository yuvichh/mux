//! File and folder management commands: `mkdir`, `rmdir`, `touch`, `rm`, `mv`.

use super::{
    cp::{self, Listing, Shown},
    exit::misuse,
    filters,
    tell::{Line, report},
    ui,
};
use anyhow::{Context, bail};
use mux::artifact::{DEFAULT_CHUNK_SIZE, EntryKind, Timestamp, Tree};
use mux::filter::{Rules, Selection};
use mux::listing::removable;
use mux::store::Folder;
use mux::{Location, engine};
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
        match loc {
            Location::Local(path) => apply_local(raw, path, op)?,
            #[cfg(feature = "ssh")]
            Location::Remote(remote) => {
                let machine =
                    mux::ssh::Machine::reach(&remote.host, remote.port, &cp::how_to_reach())
                        .await?;
                match op {
                    SingleOp::Mkdir => machine.mkdir(&remote.path).await?,
                    SingleOp::Rmdir => machine.rmdir(&remote.path).await?,
                    SingleOp::Touch(at) => machine.touch(&remote.path, at).await?,
                }
            }
            #[cfg(feature = "cloud")]
            Location::Cloud(cloud) => {
                let store = mux::cloud::Store::reach(cloud).await?;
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

fn apply_local(raw: &str, path: &str, op: SingleOp) -> anyhow::Result<()> {
    match op {
        SingleOp::Mkdir => {
            let target = check_local_target(path)?;
            if let Ok(meta) = std::fs::symlink_metadata(&target) {
                if meta.is_symlink() || !meta.is_dir() {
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
    for (raw, loc) in args.places.iter().zip(&located) {
        remove_location(raw, loc, args.recursive, args.dry_run, &rules, json).await?;
    }
    Ok(())
}

async fn remove_location(
    raw: &str,
    loc: &Location,
    recursive: bool,
    dry_run: bool,
    rules: &Rules,
    json: bool,
) -> anyhow::Result<()> {
    match loc {
        Location::Local(path) => remove_local(raw, path, recursive, dry_run, rules, json).await,
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => remove_ssh(raw, remote, recursive, dry_run, rules, json).await,
        #[cfg(feature = "cloud")]
        Location::Cloud(cloud) => remove_cloud(raw, cloud, recursive, dry_run, rules, json).await,
        _ => misuse(format!(
            "`rm` cannot remove {raw}. Choose a local, SSH or cloud path."
        )),
    }
}

async fn remove_local(
    raw: &str,
    path: &str,
    recursive: bool,
    dry_run: bool,
    rules: &Rules,
    json: bool,
) -> anyhow::Result<()> {
    let target = check_local_target(path)?;
    let meta =
        std::fs::symlink_metadata(&target).with_context(|| format!("Nothing is at {raw}"))?;
    if !meta.is_dir() {
        report(
            json,
            &Line::Removed { path: raw, dry_run },
            format_args!("remove\t{raw}"),
        )?;
        if !dry_run {
            std::fs::remove_file(&target).with_context(|| format!("Cannot remove {raw}"))?;
        }
        return Ok(());
    }
    if !recursive {
        return misuse(format!(
            "{raw} is a folder. Pass -r to remove it and its contents, or use `mux rmdir` for an empty folder."
        ));
    }
    let rules = rules.clone();
    let scan_path = target.clone();
    let (scanned, selection) = tokio::task::spawn_blocking(move || {
        let mut selection = Selection::new(&rules);
        let scanned = mux::store::scan_filtered(&scan_path, DEFAULT_CHUNK_SIZE, &mut selection)?;
        Ok::<_, mux::store::Error>((scanned, selection))
    })
    .await
    .context("scanning folder was cut short")??;
    remove_local_tree(
        raw,
        &target,
        &scanned.tree,
        &selection.excluded,
        dry_run,
        json,
    )
}

fn remove_local_tree(
    raw: &str,
    root: &Path,
    tree: &Tree,
    excluded: &BTreeSet<String>,
    dry_run: bool,
    json: bool,
) -> anyhow::Result<()> {
    let base = raw.trim_end_matches(['/', std::path::MAIN_SEPARATOR]);
    for idx in removable(tree, excluded, true) {
        let entry = &tree.entries()[idx];
        let shown = if entry.path.is_empty() {
            base.to_owned()
        } else {
            format!("{base}/{}", entry.path)
        };
        report(
            json,
            &Line::Removed {
                path: &shown,
                dry_run,
            },
            format_args!("remove\t{shown}"),
        )?;
        if !dry_run {
            let mut on_disk = root.to_owned();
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
    Ok(())
}

#[cfg(feature = "ssh")]
async fn remove_ssh(
    raw: &str,
    remote: &mux::Remote,
    recursive: bool,
    dry_run: bool,
    rules: &Rules,
    json: bool,
) -> anyhow::Result<()> {
    let trimmed = remote.path.trim_end_matches('/');
    if trimmed.is_empty() {
        return misuse("Refusing to remove the SSH home or root directory. Give a named path.");
    }
    let machine = mux::ssh::Machine::reach(&remote.host, remote.port, &cp::how_to_reach()).await?;
    let mut selection = Selection::new(rules);
    let inventory = machine.inventory_filtered(trimmed, &mut selection).await?;
    let Some(tree) = inventory.tree() else {
        bail!("Nothing is at {raw}.");
    };
    if !tree.is_file() && !recursive {
        return misuse(format!(
            "{raw} is a folder. Pass -r to remove it and its contents, or use `mux rmdir` for an empty folder."
        ));
    }
    let base = raw.trim_end_matches('/');
    for idx in removable(tree, &selection.excluded, true) {
        let entry = &tree.entries()[idx];
        let shown = if entry.path.is_empty() {
            base.to_owned()
        } else {
            format!("{base}/{}", entry.path)
        };
        report(
            json,
            &Line::Removed {
                path: &shown,
                dry_run,
            },
            format_args!("remove\t{shown}"),
        )?;
        if !dry_run {
            if idx == 0 {
                inventory.remove_root().await?;
            } else {
                inventory.remove(&entry.path).await?;
            }
        }
    }
    Ok(())
}

#[cfg(feature = "cloud")]
async fn remove_cloud(
    raw: &str,
    cloud: &mux::Cloud,
    recursive: bool,
    dry_run: bool,
    rules: &Rules,
    json: bool,
) -> anyhow::Result<()> {
    let trimmed = cloud.path.trim_matches('/');
    if trimmed.is_empty() {
        return misuse(format!(
            "Refusing to remove the root of {raw}. Give a specific path inside the store."
        ));
    }
    let store = mux::cloud::Store::reach(cloud).await?;
    let mut selection = Selection::new(rules);
    let name = trimmed.rsplit('/').next().unwrap_or("root");
    let inventory = store
        .inventory_filtered(trimmed, name, &mut selection)
        .await?;
    let Some(tree) = inventory.tree() else {
        bail!("Nothing is at {raw}.");
    };
    if !tree.is_file() && !recursive {
        return misuse(format!(
            "{raw} is a folder. Pass -r to remove it and its contents, or use `mux rmdir` for an empty folder."
        ));
    }
    let base = raw.trim_end_matches('/');
    for idx in removable(tree, &selection.excluded, true) {
        let entry = &tree.entries()[idx];
        if !inventory.directories() && idx > 0 && entry.kind == EntryKind::Directory {
            continue;
        }
        if !inventory.directories() && idx == 0 && !tree.is_file() {
            if !dry_run {
                inventory.remove_root(false).await?;
            }
            continue;
        }
        let shown = if entry.path.is_empty() {
            base.to_owned()
        } else {
            format!("{base}/{}", entry.path)
        };
        report(
            json,
            &Line::Removed {
                path: &shown,
                dry_run,
            },
            format_args!("remove\t{shown}"),
        )?;
        if !dry_run {
            if idx == 0 {
                inventory.remove_root(false).await?;
            } else {
                inventory
                    .remove(&entry.path, !entry.is_file(), false)
                    .await?;
            }
        }
    }
    Ok(())
}

pub(super) async fn mv(args: &MvArgs, json: bool) -> anyhow::Result<()> {
    let Some((to_raw, from_raws)) = args.places.split_last() else {
        return misuse("Say what to move, and then where to move it.");
    };
    if from_raws.is_empty() {
        return misuse("Say what to move, and then where to move it.");
    }
    let rules = args.filters.read()?;
    let to = mux::locate(to_raw)?;
    if !matches!(
        to,
        Location::Local(_) | Location::Remote(_) | Location::Cloud(_)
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
            Location::Local(_) | Location::Remote(_) | Location::Cloud(_)
        ) {
            return misuse(format!(
                "`mv` cannot move from {raw}. Choose a local, SSH or cloud source."
            ));
        }
    }
    for (from_raw, src) in from_raws.iter().zip(&sources) {
        if rules.is_empty()
            && try_same_place_move(from_raw, src, to_raw, &to, args.dry_run, json).await?
        {
            continue;
        }
        move_across(from_raw, src, to_raw, &to, args, &rules, json).await?;
    }
    Ok(())
}

async fn try_same_place_move(
    from_raw: &str,
    src: &Location,
    to_raw: &str,
    to: &Location,
    dry_run: bool,
    json: bool,
) -> anyhow::Result<bool> {
    let _ = to_raw;
    match (src, to) {
        (Location::Local(src_str), Location::Local(dst_str)) => {
            move_local_same(from_raw, src_str, dst_str, dry_run, json)
        }
        #[cfg(feature = "ssh")]
        (Location::Remote(a), Location::Remote(b)) if a.host == b.host && a.port == b.port => {
            move_ssh_same(from_raw, a, b, dry_run, json).await?;
            Ok(true)
        }
        #[cfg(feature = "cloud")]
        (Location::Cloud(a), Location::Cloud(b))
            if a.scheme == b.scheme && a.bucket == b.bucket =>
        {
            move_cloud_same(a, b, dry_run, json).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn resolve_local(path: &Path) -> std::io::Result<PathBuf> {
    let abs = std::path::absolute(path)?;
    let mut ancestor = abs.clone();
    while !ancestor.try_exists()? && ancestor.pop() {}
    let tail = abs.strip_prefix(&ancestor).unwrap_or(Path::new(""));
    Ok(ancestor.canonicalize()?.join(tail))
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

fn move_local_same(
    from_raw: &str,
    src_str: &str,
    dst_str: &str,
    dry_run: bool,
    json: bool,
) -> anyhow::Result<bool> {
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
    let dst_shown = dst_path.to_string_lossy().into_owned();
    if dry_run {
        report(
            json,
            &Line::Moved {
                source: from_raw,
                destination: &dst_shown,
                dry_run: true,
            },
            format_args!("move\t{from_raw}\t{dst_shown}"),
        )?;
        return Ok(true);
    }
    if !folder.exists() {
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("Cannot create folder {}", folder.display()))?;
    }
    match std::fs::rename(&src_path, &dst_path) {
        Ok(()) => {
            report(
                json,
                &Line::Moved {
                    source: from_raw,
                    destination: &dst_shown,
                    dry_run: false,
                },
                format_args!("move\t{from_raw}\t{dst_shown}"),
            )?;
            Ok(true)
        }
        Err(e) if is_cross_device(&e) => Ok(false),
        Err(e) => Err(e).with_context(|| format!("Cannot move {from_raw} to {dst_shown}")),
    }
}

#[cfg(feature = "ssh")]
async fn move_ssh_same(
    from_raw: &str,
    a: &mux::Remote,
    b: &mux::Remote,
    dry_run: bool,
    json: bool,
) -> anyhow::Result<()> {
    let machine = mux::ssh::Machine::reach(&a.host, a.port, &cp::how_to_reach()).await?;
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
    if !dry_run {
        if let Some((parent, _)) = dst_path.rsplit_once('/')
            && !parent.is_empty()
        {
            machine.mkdir(parent).await?;
        }
        machine.rename(src_path, &dst_path).await?;
    }
    report(
        json,
        &Line::Moved {
            source: from_raw,
            destination: &dst_shown,
            dry_run,
        },
        format_args!("move\t{from_raw}\t{dst_shown}"),
    )?;
    Ok(())
}

#[cfg(feature = "cloud")]
async fn move_cloud_same(
    a: &mux::Cloud,
    b: &mux::Cloud,
    dry_run: bool,
    json: bool,
) -> anyhow::Result<()> {
    let store = mux::cloud::Store::reach(a).await?;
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
    let pairs = store.move_path(src_path, &dst_path, dry_run).await?;
    for (src_shown, dst_shown) in pairs {
        report(
            json,
            &Line::Moved {
                source: &src_shown,
                destination: &dst_shown,
                dry_run,
            },
            format_args!("move\t{src_shown}\t{dst_shown}"),
        )?;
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
    from_raw: &str,
    src: &Location,
    to_raw: &str,
    to: &Location,
    args: &MvArgs,
    rules: &Rules,
    json: bool,
) -> anyhow::Result<()> {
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
    if args.dry_run {
        report(
            json,
            &Line::Moved {
                source: from_raw,
                destination: to_raw,
                dry_run: true,
            },
            format_args!("move\t{from_raw}\t{to_raw}"),
        )?;
        return Ok(());
    }
    let limits = engine::Options {
        requests_per_supplier: args.streams.max(1),
        stall_timeout: Duration::from_secs(args.stall_timeout),
        ..engine::Options::default()
    };
    let (dst_shown, skipped_links) =
        copy_for_move(from_raw, to_raw, to, sources, limits, json).await?;
    let mut protected = selection.excluded;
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
    report(
        json,
        &Line::Moved {
            source: from_raw,
            destination: &dst_shown,
            dry_run: false,
        },
        format_args!("move\t{from_raw}\t{dst_shown}"),
    )?;
    Ok(())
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
    from_raw: &str,
    to_raw: &str,
    to: &Location,
    sources: Vec<Arc<dyn mux::place::Source>>,
    limits: engine::Options,
    json: bool,
) -> anyhow::Result<(String, usize)> {
    match to {
        Location::Local(dst) => {
            let (folder, name) = cp::destination(dst);
            let showing = Shown::new(json, from_raw, to_raw, &folder);
            let (copied, _) = run_move_copy(showing, sources, name, limits, |t| {
                Folder::inside(t.clone(), &folder)
            })
            .await?;
            let saved = folder.join(copied.tree.name());
            Ok((saved.to_string_lossy().into_owned(), 0))
        }
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => {
            let machine =
                mux::ssh::Machine::reach(&remote.host, remote.port, &cp::how_to_reach()).await?;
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
            let store = mux::cloud::Store::reach(cloud).await?;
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
            let (copied, made) = run_move_copy(showing, sources, name, limits, |t| {
                mux::cloud::Stored::inside(&store, t.clone(), &dir, &staging)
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
            let machine =
                mux::ssh::Machine::reach(&remote.host, remote.port, &cp::how_to_reach()).await?;
            let inventory = machine
                .inventory_filtered(remote.path.trim_end_matches('/'), &mut Selection::default())
                .await?;
            for idx in removable(tree, protected, true) {
                if idx == 0 {
                    inventory.remove_root().await?;
                } else {
                    inventory.remove(&tree.entries()[idx].path).await?;
                }
            }
            Ok(())
        }
        #[cfg(feature = "cloud")]
        Location::Cloud(cloud) => {
            let store = mux::cloud::Store::reach(cloud).await?;
            let trimmed = cloud.path.trim_matches('/');
            let name = trimmed.rsplit('/').next().unwrap_or("root");
            let inventory = store
                .inventory_filtered(trimmed, name, &mut Selection::default())
                .await?;
            for idx in removable(tree, protected, true) {
                let entry = &tree.entries()[idx];
                if !inventory.directories() && idx > 0 && entry.kind == EntryKind::Directory {
                    continue;
                }
                if idx == 0 {
                    inventory.remove_root(false).await?;
                } else {
                    inventory
                        .remove(&entry.path, !entry.is_file(), false)
                        .await?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
