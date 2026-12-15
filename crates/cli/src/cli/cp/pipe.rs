//! Pipe endpoints for one-file copies. Keep diagnostic and progress lines
//! off stdout. A digest must be checked before releasing the first byte.
use super::{Args, Listing, misuse, read_sources};
use crate::cli::{files, leave, node, tell};
use anyhow::Context;
use mux::artifact::{DEFAULT_CHUNK_SIZE, EntryMetadata, Tree};
use mux::filter::Selection;
use mux::place::Source;
use mux::store::Folder;
use mux::swarm::{Node, Ticket};
use mux::{Location, engine};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;

pub(super) fn validate(args: &Args, from: &[Location], to: &Location) -> anyhow::Result<()> {
    if from.len() != 1 {
        return misuse(
            "A pipe takes one file. Give one source, or write ./- for a file named '-'.",
        );
    }
    if !matches!(
        to,
        Location::Local(_) | Location::Remote(_) | Location::Cloud(_) | Location::Pipe
    ) {
        return misuse("Copy standard input to a file, SSH path or cloud object first.");
    }
    if args.dry_run
        || args.seed
        || args.sharing.is_said()
        || !args.compare.is_default()
        || !args.links.preserve.is_empty()
        || args.links.copy_links
        || !args.filters.read()?.is_empty()
    {
        return misuse(
            "A pipe carries one file. Remove dry-run, sharing, comparison, metadata and filter options.",
        );
    }
    if from[0] == Location::Pipe && (args.hash.is_some() || !args.mirror.is_empty()) {
        return misuse("Remove --hash and --mirror when reading standard input.");
    }
    Ok(())
}

fn temporary() -> anyhow::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("mux-pipe-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder
        .tempdir()
        .context("Cannot stage pipe data. Check the temporary directory and available space.")
}

/// An unknown length cannot describe a tree. Read to EOF in a private
/// folder, then use the ordinary random-access source and destination.
pub(super) async fn input() -> anyhow::Result<(tempfile::TempDir, Arc<dyn Source>)> {
    let (stage, scanned) = tokio::task::spawn_blocking(|| {
        let stage = temporary()?;
        let path = stage.path().join("stdin");
        let mut file = std::fs::File::create_new(&path)?;
        io::copy(&mut io::stdin().lock(), &mut file).context(
            "Cannot stage standard input. Check the input pipe and temporary disk space.",
        )?;
        drop(file);
        let scanned = mux::store::scan(&path, DEFAULT_CHUNK_SIZE)?;
        anyhow::Ok((stage, scanned))
    })
    .await
    .context("Reading standard input was interrupted.")??;
    Ok((
        stage,
        Arc::new(Folder::whole(Arc::new(scanned.tree), scanned.root)),
    ))
}

fn passthrough(json: bool) -> anyhow::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = match input.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result.context("Cannot read standard input. Check the input pipe.")?,
        };
        if n == 0 {
            return Ok(());
        }
        files::data(&mut output, &buf[..n], json)?;
        output.flush().map_err(|e| tell::output_error(&e))?;
    }
}

// Stage only the bytes, never the original name, ACLs or permissions. The
// single-file layout has exactly the same chunk numbers as the original.
fn sink(tree: &Tree, dir: &Path) -> anyhow::Result<Arc<Folder>> {
    if !tree.is_file() {
        return misuse("Standard output takes one file. Choose a file or copy the folder to disk.");
    }
    let mode = EntryMetadata {
        mode: 0o600,
        modified: None,
    };
    let tree = Tree::new(
        "payload",
        tree.chunk_size(),
        vec![(tree.entries()[0].clone(), mode)],
    )?;
    Ok(Arc::new(Folder::inside(Arc::new(tree), dir)))
}

pub(super) async fn output(
    args: &Args,
    source: &Location,
    json: bool,
    key: Option<&Path>,
) -> anyhow::Result<()> {
    if let Location::Ticket(ticket) = source {
        if args.hash.is_some() || !args.mirror.is_empty() {
            return misuse("The ticket already gives the digests. Remove --hash and --mirror.");
        }
        let peer = match &args.node {
            Some(n) => n.clone(),
            None => node(key, &args.reach).await?,
        };
        let result = ticket_output(args, &peer, ticket, json).await;
        leave(&peer).await;
        return result;
    }
    let _stage;
    let sources = if source == &Location::Pipe {
        if args.bwlimit.is_none() {
            return passthrough(json);
        }
        let (stage, stdin) = input().await?;
        _stage = stage;
        vec![stdin]
    } else {
        read_sources(
            source,
            None,
            args.hash,
            &args.mirror,
            Listing::Available,
            &mut Selection::default(),
        )
        .await?
    };
    let plan = engine::plan(&sources, None, DEFAULT_CHUNK_SIZE).await?;
    let tree = &plan.tree;
    if !tree.is_file() {
        return misuse("Standard output takes one file. Choose a file or copy the folder to disk.");
    }
    if args.bwlimit.is_none()
        && args.stall_timeout == engine::Options::default().stall_timeout.as_secs()
        && args.streams == engine::Options::default().requests_per_supplier
        && sources.len() == 1
        && plan.digests().next().is_none()
    {
        return files::stream(sources[0].as_ref(), tree, json).await;
    }
    let stage = temporary()?;
    let folder = sink(tree, stage.path())?;
    engine::copy_with(
        sources,
        None,
        DEFAULT_CHUNK_SIZE,
        |_| folder.clone(),
        args.limits(),
        Arc::new(|_| {}),
        engine::CopyMode::Replacing,
    )
    .await?;
    files::stream(folder.as_ref(), tree, json).await
}

async fn ticket_output(
    args: &Args,
    peer: &Arc<Node>,
    ticket: &Ticket,
    json: bool,
) -> anyhow::Result<()> {
    let mut found = mux::swarm::find(peer, ticket).await?;
    let stage = temporary()?;
    let folder = sink(&found.artifact, stage.path())?;
    mux::origins::add(&mut found, ticket).await;
    found
        .fetch_entries(
            peer,
            &[0],
            found.artifact.name(),
            |_| folder.clone(),
            args.peer_limits(),
            Arc::new(|_| {}),
        )
        .await?;
    files::stream(folder.as_ref(), &found.artifact, json).await?;
    found.confirm(peer).await;
    Ok(())
}
