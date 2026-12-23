//! Commands that read a place without copying it to another place.

use super::{
    cp::{self, Listing},
    exit::misuse,
    filters,
    tell::{self, Line, output_error, report},
    ui,
    vault::Vault,
};
use anyhow::{Context, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use mux::artifact::{DEFAULT_CHUNK_SIZE, EntryKind, Tree};
use mux::engine::{self, inspect};
use mux::filter::{Rules, Selection};
use mux::listing::{depth, summarize, tree_lines};
use mux::place::{Foreknown, Source};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

pub(super) struct Opened {
    pub(super) source: Arc<dyn Source>,
    pub(super) tree: Arc<Tree>,
    pub(super) known: Vec<Foreknown>,
}

pub(super) async fn open(
    text: &str,
    listing: Listing,
    rules: &Rules,
    copy_links: bool,
) -> anyhow::Result<Opened> {
    open_place(&mux::locate(text)?, listing, rules, copy_links).await
}

pub(super) async fn open_place(
    place: &mux::Location,
    listing: Listing,
    rules: &Rules,
    copy_links: bool,
) -> anyhow::Result<Opened> {
    if !rules.is_empty() && matches!(place, mux::Location::Ticket(_) | mux::Location::Web(_)) {
        return misuse(
            "Filters require folder places. Remove the filter flags or inspect a folder.",
        );
    }
    let mut selection = Selection::with_links(rules, copy_links);
    let sources = if listing == Listing::Complete {
        cp::sync_filtered(place, None, cp::Listing::Complete, &mut selection, false).await?
    } else {
        cp::read_sources(place, None, None, &[], listing, &mut selection).await?
    };
    let plan = engine::plan(&sources, None, DEFAULT_CHUNK_SIZE).await?;
    let known = plan.known().to_vec();
    let tree = plan.tree;
    let source = sources
        .into_iter()
        .next()
        .context("Choose a readable place.")?;
    Ok(Opened {
        source,
        tree,
        known,
    })
}

fn name<'a>(tree: &'a Tree, path: &'a str) -> &'a str {
    if path.is_empty() { tree.name() } else { path }
}

fn kind_word(kind: &EntryKind) -> &'static str {
    match kind {
        EntryKind::File { .. } => "file",
        EntryKind::Directory => "folder",
        EntryKind::Symlink { .. } => "link",
    }
}

pub(super) async fn list(
    place: &str,
    max_depth: Option<usize>,
    copy_links: bool,
    filters: &filters::Args,
    json: bool,
) -> anyhow::Result<()> {
    let rules = filters.read()?;
    let Opened { tree, .. } = open(place, Listing::Available, &rules, copy_links).await?;
    for entry in tree.entries().iter().skip(usize::from(!tree.is_file())) {
        if !tree.is_file() && max_depth.is_some_and(|limit| depth(&entry.path) > limit) {
            continue;
        }
        let path = name(&tree, &entry.path);
        let kind = kind_word(&entry.kind);
        let bytes = entry.size();
        report(
            json,
            &Line::Entry { path, kind, bytes },
            format_args!("{kind}\t{bytes}\t{path}"),
        )?;
    }
    Ok(())
}

pub(super) async fn du(
    place: &str,
    copy_links: bool,
    filters: &filters::Args,
    json: bool,
) -> anyhow::Result<()> {
    let rules = filters.read()?;
    let Opened { tree, .. } = open(place, Listing::Available, &rules, copy_links).await?;
    let summary = summarize(&tree);
    report(
        json,
        &Line::Size {
            place,
            bytes: summary.bytes,
            files: summary.files,
            folders: summary.folders,
            links: summary.links,
        },
        format_args!("{}\t{}\t{place}", summary.bytes, summary.files),
    )?;
    if !json {
        let links = (summary.links > 0).then(|| {
            format!(
                ", {}",
                ui::plural(usize::try_from(summary.links).unwrap_or(usize::MAX), "link")
            )
        });
        eprintln!(
            "total    {}  ({}, {}{})",
            ui::bytes(summary.bytes),
            ui::plural(usize::try_from(summary.files).unwrap_or(usize::MAX), "file"),
            ui::plural(
                usize::try_from(summary.folders).unwrap_or(usize::MAX),
                "folder"
            ),
            links.as_deref().unwrap_or("")
        );
    }
    Ok(())
}

pub(super) async fn tree(
    place: &str,
    max_depth: Option<usize>,
    copy_links: bool,
    filters: &filters::Args,
    json: bool,
) -> anyhow::Result<()> {
    let rules = filters.read()?;
    let Opened { tree, .. } = open(place, Listing::Available, &rules, copy_links).await?;
    if tree.is_file() {
        let entry = &tree.entries()[0];
        let path = name(&tree, &entry.path);
        report(
            json,
            &Line::Entry {
                path,
                kind: kind_word(&entry.kind),
                bytes: entry.size(),
            },
            format_args!("{path}"),
        )?;
        return Ok(());
    }
    let rows = tree_lines(&tree, max_depth);
    if json {
        for row in &rows {
            let entry = &tree.entries()[row.entry];
            report(
                true,
                &Line::Entry {
                    path: &entry.path,
                    kind: kind_word(&entry.kind),
                    bytes: entry.size(),
                },
                format_args!(""),
            )?;
        }
        return Ok(());
    }
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}/", tree.name()).map_err(|e| output_error(&e))?;
    let (mut files, mut folders) = (0usize, 0usize);
    for row in &rows {
        let entry = &tree.entries()[row.entry];
        match &entry.kind {
            EntryKind::Directory => {
                folders += 1;
                writeln!(out, "{}{}/", row.prefix, row.name)
            }
            EntryKind::File { .. } => {
                files += 1;
                writeln!(out, "{}{}", row.prefix, row.name)
            }
            EntryKind::Symlink { target } => {
                writeln!(out, "{}{} -> {target}", row.prefix, row.name)
            }
        }
        .map_err(|e| output_error(&e))?;
    }
    eprintln!(
        "{}, {}",
        ui::plural(folders, "folder"),
        ui::plural(files, "file")
    );
    Ok(())
}

pub(super) async fn cat(place: &str, json: bool) -> anyhow::Result<()> {
    let Opened { source, tree, .. } =
        open(place, Listing::Available, &Rules::default(), false).await?;
    if !tree.is_file() {
        return misuse("cat reads one file. Use mux ls to find its path.");
    }
    stream(source.as_ref(), &tree, json).await
}

pub(super) fn data(
    output: &mut impl Write,
    bytes: &[u8],
    json: bool,
) -> Result<(), mux::place::Failure> {
    if json {
        tell::write(
            output,
            &Line::Data {
                base64: &STANDARD.encode(bytes),
            },
        )
    } else {
        output.write_all(bytes)
    }
    .map_err(|e| output_error(&e))
}

pub(super) async fn stream(source: &dyn Source, tree: &Tree, json: bool) -> anyhow::Result<()> {
    let mut output = std::io::stdout().lock();
    inspect::stream(source, tree, 0, |bytes| data(&mut output, bytes, json)).await?;
    output.flush().map_err(|e| output_error(&e))?;
    Ok(())
}

pub(super) async fn hash(
    place: &str,
    copy_links: bool,
    filters: &filters::Args,
    json: bool,
) -> anyhow::Result<()> {
    let rules = filters.read()?;
    let Opened {
        source,
        tree,
        known,
    } = open(place, Listing::Available, &rules, copy_links).await?;
    for (file, entry) in tree
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_file())
    {
        let path = name(&tree, &entry.path);
        let digest = inspect::digest(source.as_ref(), &tree, &known, file)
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

pub(super) async fn check(
    left: &str,
    right: &str,
    size_only: bool,
    copy_links: bool,
    filters: &filters::Args,
    json: bool,
) -> anyhow::Result<()> {
    let rules = filters.read()?;
    let a = open(left, Listing::Complete, &rules, copy_links).await?;
    let b = open(right, Listing::Complete, &rules, copy_links).await?;
    let equal = inspect::compare_with(
        (a.source.as_ref(), &a.tree, &a.known),
        (b.source.as_ref(), &b.tree, &b.known),
        size_only,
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
        let (location, _) = Vault::behind(&mux::locate(place)?)?;
        if let mux::Location::Local(source) = &location
            && target.starts_with(Path::new(source).canonicalize()?)
        {
            return misuse("Choose an empty mount point outside the source folder.");
        }
        let Opened { source, tree, .. } =
            open(place, Listing::Mount, &Rules::default(), false).await?;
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
