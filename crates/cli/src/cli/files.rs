//! Commands that read a place without copying it to another place.

use super::{
    cp::{self, Listing},
    exit::misuse,
    tell::{self, Line},
};
use anyhow::{Context, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use mux::artifact::{DEFAULT_CHUNK_SIZE, EntryKind, Tree};
use mux::engine::{self, inspect};
use mux::place::{Failure, Source};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

struct Opened {
    source: Arc<dyn Source>,
    tree: Arc<Tree>,
}

async fn open(text: &str, listing: Listing) -> anyhow::Result<Opened> {
    let place = mux::locate(text)?;
    let sources = if listing == Listing::Complete {
        cp::sync_sources(&place, None, cp::Listing::Complete).await?
    } else {
        cp::read_sources(&place, None, None, &[], listing).await?
    };
    let tree = engine::plan(&sources, None, DEFAULT_CHUNK_SIZE).await?.tree;
    let source = sources
        .into_iter()
        .next()
        .context("Choose a readable place.")?;
    Ok(Opened { source, tree })
}

fn output_error(error: &std::io::Error) -> Failure {
    Failure::Fatal(format!(
        "Cannot write to standard output. Check the pipe or output file. {error}"
    ))
}

fn report(json: bool, line: &Line<'_>, text: std::fmt::Arguments<'_>) -> Result<(), Failure> {
    let mut out = std::io::stdout().lock();
    if json {
        tell::write(&mut out, line)
    } else {
        writeln!(out, "{text}")
    }
    .map_err(|e| output_error(&e))
}

fn name<'a>(tree: &'a Tree, path: &'a str) -> &'a str {
    if path.is_empty() { tree.name() } else { path }
}

pub(super) async fn list(place: &str, json: bool) -> anyhow::Result<()> {
    let Opened { tree, .. } = open(place, Listing::Available).await?;
    for entry in tree.entries().iter().skip(usize::from(!tree.is_file())) {
        let path = name(&tree, &entry.path);
        let kind = match entry.kind {
            EntryKind::File { .. } => "file",
            EntryKind::Directory => "folder",
            EntryKind::Symlink { .. } => "link",
        };
        let bytes = entry.size();
        report(
            json,
            &Line::Entry { path, kind, bytes },
            format_args!("{kind}\t{bytes}\t{path}"),
        )?;
    }
    Ok(())
}

pub(super) async fn cat(place: &str, json: bool) -> anyhow::Result<()> {
    let Opened { source, tree } = open(place, Listing::Available).await?;
    if !tree.is_file() {
        return misuse("cat reads one file. Use mux ls to find its path.");
    }
    let mut output = std::io::stdout().lock();
    let write = |bytes: &[u8]| {
        if json {
            tell::write(
                &mut output,
                &Line::Data {
                    base64: &STANDARD.encode(bytes),
                },
            )
        } else {
            output.write_all(bytes)
        }
        .map_err(|e| output_error(&e))
    };
    inspect::stream(source.as_ref(), &tree, 0, write).await?;
    output.flush().map_err(|e| output_error(&e))?;
    Ok(())
}

pub(super) async fn hash(place: &str, json: bool) -> anyhow::Result<()> {
    let Opened { source, tree } = open(place, Listing::Available).await?;
    for (file, entry) in tree
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_file())
    {
        let path = name(&tree, &entry.path);
        let digest = inspect::stream(source.as_ref(), &tree, file, |_| Ok(()))
            .await?
            .to_string();
        report(
            json,
            &Line::Hash {
                path,
                digest: &digest,
            },
            format_args!("{digest}\t{path}"),
        )?;
    }
    Ok(())
}

pub(super) async fn check(left: &str, right: &str, json: bool) -> anyhow::Result<()> {
    let a = open(left, Listing::Complete).await?;
    let b = open(right, Listing::Complete).await?;
    let equal = inspect::compare(
        (a.source.as_ref(), &a.tree),
        (b.source.as_ref(), &b.tree),
        |path, equal| {
            let path = if path.is_empty() { "." } else { path };
            let result = if equal { "match" } else { "different" };
            report(
                json,
                &Line::Comparison { path, equal },
                format_args!("{result}\t{path}"),
            )
        },
    )
    .await?;
    if !equal {
        bail!("The two places differ. Review the paths above before syncing.")
    }
    Ok(())
}

pub(super) async fn mount(
    place: &str,
    folder: &Path,
    allow_other: bool,
    json: bool,
) -> anyhow::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let target = mux::store::mount::mount_point(folder)?;
        let location = mux::locate(place)?;
        if let mux::Location::Local(source) = &location
            && target.starts_with(Path::new(source).canonicalize()?)
        {
            return misuse("Choose an empty mount point outside the source folder.");
        }
        let Opened { source, tree } = open(place, Listing::Mount).await?;
        let ready = || {
            let path = folder.to_string_lossy();
            if json {
                tell::write(
                    &mut std::io::stdout().lock(),
                    &Line::Mounted {
                        place,
                        path: &path,
                        read_only: true,
                        allow_other,
                    },
                )
                .map_err(|e| std::io::Error::other(output_error(&e)))
            } else {
                let access = if allow_other {
                    " for all local users"
                } else {
                    ""
                };
                writeln!(
                    std::io::stderr().lock(),
                    "Mounted {place} at {path} read-only{access}. Press Ctrl-C to unmount."
                )
            }
        };
        mux::store::mount::serve(tree, source, &target, allow_other, ready).await?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (place, folder, allow_other, json);
        misuse("Mounting requires Linux or macOS. Use mux cp to fetch a folder here.")
    }
}
