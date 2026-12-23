//! `mux cp`: copy from one place to another.
//!
//! This file only reads the command line and shows what happens. What is
//! copied, how, and how far it is checked are the library's to decide.

use super::exit::misuse;
use super::tell::{self, Line};
use super::vault::{self, Vault};
use super::{Reach, Sharing, seed, ui};
use anyhow::Context;
use mux::artifact::{DEFAULT_CHUNK_SIZE, FileDigest, Tree};
use mux::filter::{Rules, Selection};
use mux::origins::Origin;
use mux::place::{Event, Observer, Source, Verification};
use mux::store::Folder;
use mux::swarm::{DownloadOptions, Node, Report, Share, Ticket, announce};
use mux::{Location, engine};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

mod pipe;
#[cfg(feature = "web")]
mod upload;

#[derive(clap::Args)]
pub(super) struct Args {
    #[command(flatten)]
    filters: super::filters::Args,

    #[command(flatten)]
    compare: super::CompareFlags,

    /// What to copy, and last of all where to put it: `peer:` offers it to
    /// other machines. Use `-` for standard input or output
    // Not `num_args = 2..`: that counts the places between two flags, and
    // would refuse `cp FROM --dry-run TO`.
    #[arg(required = true, value_name = "PLACE")]
    places: Vec<String>,

    /// The digest the source must have, such as `sha256:` and 64 hex
    /// characters. The copy is then verified.
    #[arg(long, value_name = "DIGEST")]
    hash: Option<FileDigest>,

    /// Another address that holds the same file, to be read together with
    /// the source (repeatable). Needs a digest of the file: `--hash`, or
    /// one that a server gives.
    #[arg(long, value_name = "URL")]
    mirror: Vec<String>,

    /// The most parts of a file to fetch at once from each source
    #[arg(long, default_value_t = 8, value_name = "N")]
    streams: usize,

    /// Give up after this long without receiving any data
    #[arg(long, default_value_t = 60, value_name = "SECONDS")]
    stall_timeout: u64,

    /// Cap average transfer speed (e.g. 500K, 10M, 2MB/s)
    #[arg(long, value_name = "RATE", value_parser = mux::filter::parse_rate)]
    bwlimit: Option<u64>,

    #[command(flatten)]
    links: super::Links,

    /// Say what would be copied, and copy nothing
    #[arg(long)]
    dry_run: bool,

    /// Go on offering what was copied to other machines, until stopped.
    /// What a swarm's ticket named is offered on in that swarm. Anything
    /// else gets a ticket of its own, which names the web address too if
    /// it came from one
    #[arg(long)]
    seed: bool,

    #[command(flatten)]
    sharing: Sharing,

    /// The most machines to copy from at once, for what a ticket names
    #[arg(long, default_value_t = 8, value_name = "N")]
    max_peers: usize,

    #[command(flatten)]
    reach: Reach,

    /// A node that is there already, to be used and not made again: the
    /// one `mux get` asked what four words stand for.
    #[arg(skip)]
    node: Option<Arc<Node>>,
}

/// What `mux get` is told that `mux cp` is told too.
pub(super) struct Get {
    pub(super) preserve: Vec<super::Preserve>,
    pub(super) seed: bool,
    pub(super) max_peers: usize,
    pub(super) stall_timeout: u64,
    pub(super) bwlimit: Option<u64>,
    pub(super) reach: Reach,
    pub(super) sharing: Sharing,
}

impl Args {
    fn limits(&self) -> engine::Options {
        engine::Options {
            requests_per_supplier: self.streams.max(1),
            stall_timeout: Duration::from_secs(self.stall_timeout),
            bandwidth_limit: self.bwlimit,
            ..engine::Options::default()
        }
    }

    fn peer_limits(&self) -> engine::Options {
        engine::Options {
            max_suppliers: self.max_peers,
            ..self.limits()
        }
    }

    /// What `mux get` means: what each of `sources` names, copied into
    /// `folder`. `node` is the one to fetch with, if there is one already.
    pub(super) fn get(
        mut sources: Vec<String>,
        folder: String,
        told: Get,
        node: Option<Arc<Node>>,
    ) -> Self {
        sources.push(folder);
        Self {
            node,
            places: sources,
            filters: super::filters::Args::default(),
            compare: super::CompareFlags::default(),
            hash: None,
            mirror: Vec::new(),
            streams: 8,
            stall_timeout: told.stall_timeout,
            bwlimit: told.bwlimit,
            links: super::Links {
                preserve: told.preserve,
                ..super::Links::default()
            },
            dry_run: false,
            seed: told.seed,
            max_peers: told.max_peers,
            reach: told.reach,
            sharing: told.sharing,
        }
    }

    /// Where to put the copies, and what to copy.
    fn places(&self) -> anyhow::Result<(&String, &[String])> {
        match self.places.split_last() {
            Some((to, from)) if !from.is_empty() => Ok((to, from)),
            _ => misuse("say what to copy, and then where to put it"),
        }
    }
}

pub(super) async fn run(args: Args, json: bool, key: Option<&Path>) -> anyhow::Result<()> {
    let (to, from) = args.places()?;
    if from.len() > 1 && (args.hash.is_some() || !args.mirror.is_empty()) {
        return misuse(format!(
            "--hash and --mirror say something of one source, and there are {}",
            from.len()
        ));
    }
    let to = mux::locate(to)?;
    // Every place is read before anything is copied, so that a command
    // with one written wrong copies nothing.
    let sources = from
        .iter()
        .map(|place| mux::locate(place))
        .collect::<Result<Vec<_>, _>>()?;
    if to == Location::Pipe || sources.contains(&Location::Pipe) {
        pipe::validate(&args, &sources, &to)?;
        if to == Location::Pipe {
            return pipe::output(&args, &sources[0], json, key).await;
        }
    }
    #[cfg(feature = "web")]
    if let Location::Web(address) = &to {
        pipe::validate(&args, &sources, &to)?;
        return upload::run(&args, &sources, address, json, key).await;
    }
    if to == Location::Serve {
        return offer(args, json, key).await;
    }
    let rules = args.filters.read()?;
    if let Some(why) = options_refused(&args, &sources, &to, &rules) {
        return misuse(why);
    }
    copy_places(&args, sources, &to, &rules, json, key).await
}

async fn copy_places(
    args: &Args,
    sources: Vec<Location>,
    to: &Location,
    rules: &Rules,
    json: bool,
    key: Option<&Path>,
) -> anyhow::Result<()> {
    // Made when the first ticket is met: a copy that has to do with no
    // other machine opens no socket.
    let mut node: Option<Arc<Node>> = args.node.clone();
    let mut fetched: Vec<Report> = Vec::new();
    let mut saved: Vec<Saved> = Vec::new();
    let mut outcome = Ok(());
    // Where the encrypted names go, if the copy is to an encrypted place.
    let written = to.to_string();
    let (to, vault) = &Vault::behind(to)?;
    // The other side is reached meanwhile: it can be far away.
    let fits = vault
        .clone()
        .map(|vault| tokio::spawn(async move { vault.fits().await }));
    // A machine to copy to is reached once, for every source.
    #[cfg(feature = "ssh")]
    let there = match to {
        Location::Remote(remote) => Some(There::reach(remote, args).await?),
        _ => None,
    };
    // And so is a store of objects.
    #[cfg(feature = "cloud")]
    let away = match to {
        Location::Cloud(place) => Some(Away::reach(place, args).await?),
        _ => None,
    };
    if let Some(fits) = fits {
        fits.await
            .context("looking at the encrypted folder was cut short")??;
    }
    for source in sources {
        let to: &str = match to {
            Location::Local(to) => to,
            #[cfg(feature = "ssh")]
            Location::Remote(_) => &written,
            #[cfg(feature = "cloud")]
            Location::Cloud(_) => &written,
            _ => {
                return misuse(format!(
                    "`cp` cannot copy from {} to {written}. It copies into a folder, to a \
                     machine reached by SSH, to cloud storage, to a web address, or to `peer:`, which offers a file \
                     or a folder to other machines.",
                    source.in_a_message()
                ));
            }
        };
        let from = source.to_string();
        let copy = Copy {
            rules,
            from: &from,
            to,
            written: &written,
            vault: vault.as_ref(),
            args,
            json,
            #[cfg(feature = "ssh")]
            there: there.as_ref(),
            #[cfg(feature = "cloud")]
            away: away.as_ref(),
        };
        let copied = if let Location::Ticket(ticket) = &source {
            // Resolve the destination before opening a new peer node or
            // creating its key. A four-word download already has a node.
            match copy.folder_for_a_ticket().await {
                Ok(folder) => {
                    let node = match &node {
                        Some(node) => node.clone(),
                        None => node.insert(super::node(key, &args.reach).await?).clone(),
                    };
                    let report = copy.fetch(ticket, &node, folder).await;
                    report.map(|report| fetched.extend(report))
                }
                Err(refused) => Err(refused),
            }
        } else {
            let path = copy.run(&source).await;
            path.map(|path| saved.extend(path.map(|path| Saved::of(path, &source))))
        };
        outcome = copied.with_context(|| format!("cannot copy from {}", source.in_a_message()));
        if outcome.is_err() {
            break;
        }
    }
    if args.seed && outcome.is_ok() && !args.dry_run {
        let node = match &node {
            Some(node) => node.clone(),
            None => node.insert(super::node(key, &args.reach).await?).clone(),
        };
        // What a ticket named, and no swarm passes on, is offered as
        // any other copy is.
        let (passed_on, own): (Vec<_>, Vec<_>) =
            fetched.into_iter().partition(|report| report.share.swarm());
        saved.extend(own.into_iter().map(|report| Saved {
            path: report.root,
            origin: None,
        }));
        outcome = keep_offering(&node, args, &passed_on, &saved, json, rules).await;
    }
    if let Some(node) = node {
        super::leave(&node).await;
    }
    outcome
}

/// What a copy from a folder or from the web left on this machine.
struct Saved {
    path: PathBuf,
    /// The web address it came from, if it came from one: a place the same
    /// bytes can be fetched from, for a ticket to name.
    origin: Option<String>,
}

impl Saved {
    fn of(path: PathBuf, source: &Location) -> Self {
        let origin = match source {
            Location::Web(address) => Some(address.clone()),
            _ => None,
        };
        Self { path, origin }
    }
}

/// Who gave the bytes of a copy, in words: so many machines, the web, or
/// both.
fn givers(machines: usize, web: usize) -> String {
    match (machines, web) {
        (machines, 0) => ui::plural(machines, "machine"),
        (0, _) => "the web".to_owned(),
        (machines, _) => format!("{} and the web", ui::plural(machines, "machine")),
    }
}

/// Says to a person where what a ticket names came from: the machines,
/// and those of the ticket's web addresses that gave something.
fn say_fetched(report: &Report, origins: &[Origin]) {
    if report.fetched_bytes > 0 {
        // Only those that gave something: a machine that was asked and
        // was beaten to every chunk gave nothing.
        let machines = report.sources.iter().filter(|(_, bytes)| *bytes > 0);
        let web = report.others.iter().filter(|(_, bytes)| *bytes > 0);
        let (machines, web): (Vec<_>, Vec<_>) = (machines.collect(), web.collect());
        eprintln!(
            "fetched  {} in {:.1}s ({}) from {}",
            ui::bytes(report.fetched_bytes),
            report.elapsed.as_secs_f64(),
            ui::rate(report.fetched_bytes, report.elapsed),
            givers(machines.len(), web.len()),
        );
        // With one place, the line above has said it.
        let several = machines.len() + web.len() > 1;
        for (node, bytes) in machines.into_iter().filter(|_| several) {
            eprintln!("         {}  {}", node.short(), ui::bytes(*bytes));
        }
        for (id, bytes) in web.into_iter().filter(|_| several) {
            let address = origins.iter().find(|origin| origin.id == *id);
            let address = address.map_or("elsewhere", |origin| origin.address.as_str());
            eprintln!("         {address}  {}", ui::bytes(*bytes));
        }
    }
    if report.resumed_bytes > 0 {
        eprintln!(
            "kept     {} that was already there",
            ui::bytes(report.resumed_bytes)
        );
    }
    if report.skipped_links > 0 {
        eprintln!(
            "skipped  {}, which this system cannot create",
            ui::plural(report.skipped_links, "link")
        );
    }
}

/// What cannot be asked of a copy to an encrypted place. The bytes there
/// are others than the source has, and others again for each copy.
fn refused_by_a_vault(args: &Args, sources: &[Location]) -> Option<&'static str> {
    if args.compare.checksum {
        return Some(
            "Remove --checksum. The encrypted files have other bytes than the source, so files are compared by size and time.",
        );
    }
    if args.hash.is_some() || !args.mirror.is_empty() {
        return Some(
            "Use --hash and --mirror to copy the file to this machine, and copy it to the encrypted place from there.",
        );
    }
    if args.seed {
        return Some("Remove --seed. What an encrypted place holds cannot be offered.");
    }
    sources
        .iter()
        .any(|source| matches!(source, Location::Ticket(_)))
        .then_some(
            "Copy what the ticket names to a folder on this machine, and copy that to the encrypted place.",
        )
}

/// Check source and sharing options before connecting to any destination.
fn options_refused(
    args: &Args,
    sources: &[Location],
    to: &Location,
    rules: &Rules,
) -> Option<&'static str> {
    if matches!(to, Location::Crypt(_))
        && let Some(why) = refused_by_a_vault(args, sources)
    {
        return Some(why);
    }
    if !args.links.preserve.is_empty()
        && (!matches!(to, Location::Local(_))
            || sources
                .iter()
                .any(|s| !matches!(s, Location::Local(_) | Location::Ticket(_))))
    {
        return Some(
            "Use --preserve with local folders or a peer offer. SFTP, cloud storage and encrypted places cannot report this metadata.",
        );
    }
    if !args.links.preserve.is_empty()
        && (args.compare.ignore_existing || args.compare.update || args.compare.size_only)
    {
        return Some(
            "Use --preserve with the default comparison or --checksum. Skipping individual paths can leave metadata out of date.",
        );
    }
    if !rules.is_empty()
        && sources
            .iter()
            .any(|s| matches!(s, Location::Ticket(_) | Location::Web(_)))
    {
        return Some(
            "Filters require folder sources. Remove the filters or apply them when offering a folder.",
        );
    }
    if (args.hash.is_some() || !args.mirror.is_empty()) && matches!(sources, [Location::Ticket(_)])
    {
        return Some("A ticket already gives the digests and sources. Remove --hash and --mirror.");
    }
    if !args.compare.is_default() && sources.iter().any(|s| matches!(s, Location::Ticket(_))) {
        return Some(
            "A ticket copy verifies every chunk against its manifest. Use `mux sync` for ticket comparison options, or remove the comparison flags.",
        );
    }
    if !args.sharing.is_said() {
        return None;
    }
    if !args.seed {
        return Some(
            "--to, --once and --swarm say who may fetch what is offered, and this copy \
             offers nothing. `peer:` as the destination offers a file or a folder, and \
             `--seed` offers what was copied.",
        );
    }
    let of_a_swarm = |source: &Location| matches!(source, Location::Ticket(ticket) if ticket.swarm);
    sources.iter().any(of_a_swarm).then_some(
        "what a swarm's ticket names is offered on in that swarm, to every holder of that \
         ticket: --to, --once and --swarm cannot change who that is",
    )
}

/// Goes on offering what was copied until the command is stopped.
///
/// What a swarm's ticket named, `passed_on`, is offered under that ticket,
/// and this machine is kept listed with those it fetched from, so that
/// machines that come later are told of it. Everything else, `saved`, is
/// offered as `mux seed` offers it, and its ticket is written.
async fn keep_offering(
    node: &Arc<Node>,
    args: &Args,
    passed_on: &[Report],
    saved: &[Saved],
    json: bool,
    rules: &Rules,
) -> anyhow::Result<()> {
    let listed: Vec<_> = passed_on
        .iter()
        .map(|report| {
            let listing = announce(node.clone(), report.share.clone(), report.peers.clone());
            tokio::spawn(listing)
        })
        .collect();
    let mut shares: Vec<Arc<Share>> = passed_on.iter().map(|r| r.share.clone()).collect();
    if !saved.is_empty() {
        let advertised = seed::advertised(node, &args.reach, &[]).await;
        for copy in saved {
            let offered = seed::Offered {
                path: &copy.path,
                rules,
                // -L applies to the input only. Do not follow pre-existing
                // links in the destination when offering the result.
                links: super::Links {
                    copy_links: false,
                    ..args.links.clone()
                },
                json,
                chunk_size: DEFAULT_CHUNK_SIZE,
                origins: copy.origin.as_slice(),
            };
            let offering = seed::offer(node, &offered, &advertised, &args.sharing, json);
            shares.push(offering.await?);
        }
    }
    seed::serve_until_interrupted(&shares).await;
    for listing in listed {
        listing.abort();
    }
    Ok(())
}

/// `mux cp PATH... peer:`: offers the paths to other machines, as `mux
/// seed` does, until it is stopped.
async fn offer(args: Args, json: bool, key: Option<&Path>) -> anyhow::Result<()> {
    if args.bwlimit.is_some() {
        return misuse(
            "Set --bwlimit on the receiving command, or omit it when offering to `peer:`.",
        );
    }
    if args.dry_run {
        return misuse(
            "--dry-run has nothing to say of `peer:`: offering changes nothing on this machine",
        );
    }
    if args.hash.is_some() || !args.mirror.is_empty() {
        return misuse(
            "--hash and --mirror are for a source on the web, and `peer:` is offered files",
        );
    }
    if !args.compare.is_default() {
        return misuse(
            "Comparison flags apply when writing to a destination, not when offering to `peer:`.",
        );
    }
    let (_, from) = args.places()?;
    let mut paths = Vec::with_capacity(from.len());
    for source in from {
        match mux::locate(source)? {
            Location::Local(path) => paths.push(PathBuf::from(path)),
            other => {
                return misuse(format!(
                    "{other} cannot be offered to other machines with `cp`: a file or a \
                     folder on this machine can. To offer what a ticket names once it is \
                     fetched, there is `mux cp TICKET FOLDER/ --seed`."
                ));
            }
        }
    }
    seed::run(
        seed::Args::of(paths, args.reach, args.sharing, args.filters, args.links),
        key,
        json,
    )
    .await
}

/// What `location` holds, as sources to copy from. `to` is where the copy
/// is to go, if there is to be one.
pub(super) async fn sources(
    location: &Location,
    to: Option<&str>,
    hash: Option<FileDigest>,
    mirrors: &[String],
) -> anyhow::Result<Vec<Arc<dyn Source>>> {
    read_sources(
        location,
        to,
        hash,
        mirrors,
        Listing::Available,
        &mut Selection {
            hard_links: cfg!(unix),
            acls: mux::store::native_acl(),
            owner: if cfg!(any(target_os = "linux", target_os = "macos")) {
                mux::filter::Ownership::Compare
            } else {
                mux::filter::Ownership::Omit
            },
            xattrs: cfg!(any(target_os = "linux", target_os = "macos")),
            ..Selection::default()
        },
    )
    .await
}

/// What is left out of a folder.
const ODD_FILES: &str = "special files, links that leave the folder, unfinished copies";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Listing {
    Available,
    Complete,
    Resuming,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Mount,
    /// To be read as long as `mux serve` or `mux mount --write` runs. The
    /// place is then listed `again` and again, and what was said the first
    /// time is not repeated.
    #[cfg(any(feature = "web", unix))]
    Kept {
        again: bool,
    },
}

impl Listing {
    pub(super) fn refuses(self, skipped: usize, unfinished: usize) -> bool {
        match self {
            Self::Available => false,
            #[cfg(any(feature = "web", unix))]
            Self::Kept { .. } => false,
            Self::Complete => skipped > 0,
            _ => skipped > unfinished,
        }
    }

    /// Whether the place is looked at again and again.
    #[cfg(any(feature = "ssh", feature = "cloud"))]
    fn is_kept_up(self) -> bool {
        #[cfg(any(feature = "web", unix))]
        if let Self::Kept { .. } = self {
            return true;
        }
        false
    }

    /// Says how many things were left out, and `why`.
    pub(super) fn note(self, left_out: usize, why: &str) {
        #[cfg(any(feature = "web", unix))]
        if self == (Self::Kept { again: true }) {
            return;
        }
        eprintln!(
            "note: left out {} that cannot be copied ({why})",
            ui::plural(left_out, "thing")
        );
    }
}

/// Sync never copies a previous sync's trash. With --delete an incomplete
/// source cannot safely establish that a destination file is extra.
pub(super) async fn sync_filtered(
    location: &Location,
    to: Option<&str>,
    mode: Listing,
    selection: &mut Selection,
    json: bool,
) -> anyhow::Result<Vec<Arc<dyn Source>>> {
    let sources = read_sources(location, to, None, &[], mode, selection).await?;
    super::filters::report(json, &location.to_string(), &selection.excluded);
    let mut visible = Vec::new();
    for source in sources {
        let described = source.describe().await?;
        let picked: Vec<_> = described
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, (entry, _))| (!mux::mirror::in_trash(&entry.path)).then_some(i))
            .collect();
        visible.push(if picked.len() == described.entries.len() {
            source
        } else {
            engine::part(source, picked)
        });
    }
    Ok(visible)
}

pub(super) async fn read_sources(
    location: &Location,
    to: Option<&str>,
    hash: Option<FileDigest>,
    mirrors: &[String],
    mode: Listing,
    selection: &mut Selection,
) -> anyhow::Result<Vec<Arc<dyn Source>>> {
    match location {
        #[cfg(feature = "web")]
        Location::Web(url) => on_the_web(url, hash, mirrors).await,
        #[cfg(feature = "web")]
        Location::Hub(hub) => {
            if !mirrors.is_empty() {
                return misuse(
                    "Remove --mirror when reading a Hugging Face snapshot. Use a web address for HTTP mirrors.",
                );
            }
            let snapshot = mux::web::Snapshot::find(hub, hash, selection).await?;
            Ok(vec![Arc::new(snapshot)])
        }
        #[cfg(feature = "web")]
        Location::Image(image) => {
            if !mirrors.is_empty() {
                return misuse(
                    "Remove --mirror when reading a container registry. Use a web address for HTTP mirrors.",
                );
            }
            let pulled = mux::web::Pulled::find(image, hash, selection).await?;
            Ok(vec![Arc::new(pulled)])
        }
        Location::Local(_) | Location::Remote(_) if hash.is_some() || !mirrors.is_empty() => {
            misuse(format!(
                "--hash and --mirror are for a source on the web, and {location} is not"
            ))
        }
        Location::Local(path) => in_a_folder(path, to, mode, selection).await,
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => on_another_machine(remote, mode, selection).await,
        #[cfg(feature = "cloud")]
        Location::Cloud(place) => in_a_store(place, hash, mirrors, mode, selection).await,
        Location::Crypt(_) => vault::read(location, to, hash, mirrors, mode, selection).await,
        Location::Ticket(_) => {
            misuse("a ticket cannot be read here yet. `mux cp TICKET FOLDER` copies what it names.")
        }
        Location::Pipe => {
            misuse("Use `mux cp - FILE` to read standard input. For a file named `-`, write `./-`.")
        }
        other => misuse(format!(
            "{other} is a place to copy to, and cannot be copied from"
        )),
    }
}

/// The file or the folder on a machine reached by SSH, as it is now. Every
/// folder of it is listed, and none of it is read yet.
#[cfg(feature = "ssh")]
async fn on_another_machine(
    remote: &mux::Remote,
    mode: Listing,
    selection: &mut Selection,
) -> anyhow::Result<Vec<Arc<dyn Source>>> {
    let found = if mode.is_kept_up() {
        let machine = super::reached::machine(remote).await?;
        machine.find(&remote.path, selection).await?
    } else {
        let (host, port, how) = (&remote.host, remote.port, how_to_reach());
        mux::ssh::Remote::find_filtered(host, port, &remote.path, &how, selection).await?
    };
    if found.skipped() > 0 {
        if mode.refuses(found.skipped(), found.unfinished()) {
            return misuse(
                "Some source entries could not be copied. Resolve them before comparing folders, mounting or using --delete.",
            );
        }
        mode.note(found.skipped(), ODD_FILES);
    }
    Ok(vec![Arc::new(found)])
}

/// The object or the folder in a store, as it is now. The folder is
/// listed, and none of it is read yet.
#[cfg(feature = "cloud")]
async fn in_a_store(
    place: &mux::Cloud,
    digest: Option<FileDigest>,
    mirrors: &[String],
    mode: Listing,
    selection: &mut Selection,
) -> anyhow::Result<Vec<Arc<dyn Source>>> {
    if !mirrors.is_empty() {
        return misuse(format!(
            "--mirror is for a source on the web, and {place} is not"
        ));
    }
    let reached = super::reached::already(place).await;
    let found = match reached.filter(|_| mode.is_kept_up()) {
        Some(store) => store.find(place, selection).await?,
        None => mux::cloud::Objects::find_filtered(place, digest, selection).await?,
    };
    if found.left_out() > 0 {
        if mode.refuses(found.left_out(), 0) {
            return misuse(
                "Some source entries could not be copied. Resolve them before comparing folders, mounting or using --delete.",
            );
        }
        mode.note(
            found.left_out(),
            "names no folder can hold, two things of one name, documents with no bytes of their own",
        );
    }
    Ok(vec![Arc::new(found)])
}

/// The file at a web address, and at each mirror of it.
#[cfg(feature = "web")]
async fn on_the_web(
    url: &str,
    digest: Option<FileDigest>,
    mirrors: &[String],
) -> anyhow::Result<Vec<Arc<dyn Source>>> {
    let asking = mux::web::Options {
        digest,
        ..mux::web::Options::default()
    };
    let mut sources: Vec<Arc<dyn Source>> = Vec::new();
    for address in std::iter::once(url).chain(mirrors.iter().map(String::as_str)) {
        let origin = mux::web::Origin::find(address, &asking)
            .await
            .with_context(|| format!("{address} cannot be used"))?;
        sources.push(Arc::new(origin));
    }
    Ok(sources)
}

/// The file or the folder at `path`, as it is now. It is looked at, and
/// none of it is read yet.
async fn in_a_folder(
    path: &str,
    to: Option<&str>,
    mode: Listing,
    selection: &mut Selection,
) -> anyhow::Result<Vec<Arc<dyn Source>>> {
    let from = PathBuf::from(path);
    let mut walk = std::mem::take(selection);
    let (scanned, checked) = tokio::task::spawn_blocking(move || {
        (
            mux::store::scan_filtered(&from, DEFAULT_CHUNK_SIZE, &mut walk),
            walk,
        )
    })
    .await
    .context("looking at the source was cut short")?;
    *selection = checked;
    let scanned = scanned?;
    // A copy into the folder that is being copied would be copied too.
    let into = to.map(|to| destination(to).0);
    let inside = into.and_then(|into| into.canonicalize().ok());
    if inside.is_some_and(|into| into.starts_with(&scanned.root)) {
        return misuse(format!(
            "the destination is inside {path}: a folder cannot be copied into itself"
        ));
    }
    if scanned.skipped > 0 {
        if mode.refuses(scanned.skipped, scanned.unfinished) {
            return misuse(
                "Some source entries could not be copied. Resolve them before comparing folders, mounting or using --delete.",
            );
        }
        mode.note(scanned.skipped, ODD_FILES);
    }
    let tree = Arc::new(scanned.tree);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if mode == Listing::Mount {
        return Ok(vec![Arc::new(Folder::for_mount(tree, scanned.root)?)]);
    }
    #[cfg(any(feature = "web", unix))]
    if let Listing::Kept { .. } = mode {
        let folder = Folder::for_serving(tree, scanned.root, selection.follow_links)?;
        return Ok(vec![Arc::new(folder)]);
    }
    let folder = Folder::whole(tree, scanned.root);
    Ok(vec![Arc::new(folder)])
}

/// How far a copy was or would be checked, in the words a result uses.
pub(super) fn checked(verification: Option<Verification>) -> &'static str {
    match verification {
        Some(Verification::Verified) => "verified",
        Some(Verification::Consistent) => "consistent",
        None => "already there",
    }
}

/// One copy: from one source, as it was written, to the destination.
struct Copy<'a> {
    rules: &'a Rules,
    from: &'a str,
    /// Where the copy goes.
    to: &'a str,
    /// What the command line calls that.
    written: &'a str,
    /// What encrypts the copy, if that is an encrypted place.
    vault: Option<&'a Vault>,
    args: &'a Args,
    json: bool,
    /// The machine the copy goes to, if it is not this one.
    #[cfg(feature = "ssh")]
    there: Option<&'a There>,
    /// The store of objects the copy goes to, if it goes to one.
    #[cfg(feature = "cloud")]
    away: Option<&'a Away>,
}

/// A store of objects to copy to, and where in it.
#[cfg(feature = "cloud")]
struct Away {
    store: mux::cloud::Store,
    place: mux::Cloud,
    /// The folder of this machine where files are made whole on their way,
    /// if they are, and beside which it is noted what was sent.
    staging: PathBuf,
}

#[cfg(feature = "cloud")]
impl Away {
    /// Reach the destination store for all sources.
    async fn reach(place: &mux::Cloud, args: &Args) -> anyhow::Result<Self> {
        if args.seed {
            return misuse(
                "--seed offers what was copied to this machine, and this copy goes to cloud storage",
            );
        }
        let store = super::reached::store(place).await?;
        Ok(Self {
            store,
            staging: staging_for(place),
            place: place.clone(),
        })
    }

    /// Where the copy goes there, as [`destination`] has it for this
    /// machine: into the path if it is written as a folder or something is
    /// below it, under the name the source has. And otherwise at the path
    /// itself, whose last part is then the name the copy is given.
    async fn destination(&self) -> anyhow::Result<(String, Option<String>)> {
        let path = self.place.path.as_str();
        if self.place.folder || self.store.is_folder(path).await? {
            return Ok((path.to_owned(), None));
        }
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        Ok((folder.to_owned(), Some(name.to_owned())))
    }

    /// The folder `dir` there, as it is written before the name of what is
    /// put in it.
    fn before(&self, dir: &str) -> String {
        let folder = mux::Cloud {
            path: dir.to_owned(),
            folder: true,
            ..self.place.clone()
        };
        let written = folder.to_string();
        if written.ends_with('/') {
            written
        } else {
            format!("{written}/")
        }
    }

    /// The place for `tree` in the folder `dir` there.
    fn place_for(&self, tree: &Arc<Tree>, dir: &str) -> mux::cloud::Stored {
        mux::cloud::Stored::inside(&self.store, tree.clone(), dir, &self.staging)
    }
}

/// The folder of this machine for files on their way elsewhere: the one
/// that `MUX_STAGING` names, or else one in the cache of this user.
#[cfg(any(feature = "cloud", feature = "web", unix))]
pub(super) fn staging() -> PathBuf {
    let named = std::env::var_os("MUX_STAGING").filter(|folder| !folder.is_empty());
    named.map_or_else(
        || {
            let cache = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
            cache.join("mux").join("staging")
        },
        PathBuf::from,
    )
}

/// The folder of this machine where the files that go to `place` are made
/// whole on their way: one for each place, so that a copy that was cut off
/// finds what it left.
#[cfg(feature = "cloud")]
pub(super) fn staging_for(place: &mux::Cloud) -> PathBuf {
    let of_the_place = mux::artifact::Hash::of(place.to_string().as_bytes()).to_string();
    staging().join(&of_the_place[..16])
}

/// A machine reached by SSH to copy to, and where on it.
#[cfg(feature = "ssh")]
struct There {
    machine: mux::ssh::Machine,
    remote: mux::Remote,
}

#[cfg(feature = "ssh")]
impl There {
    /// Reach the destination machine for all sources.
    async fn reach(remote: &mux::Remote, args: &Args) -> anyhow::Result<Self> {
        if args.seed {
            return misuse(
                "--seed offers what was copied to this machine, and this copy goes to another",
            );
        }
        let machine = super::reached::machine(remote).await?;
        Ok(Self {
            machine,
            remote: remote.clone(),
        })
    }

    /// Where the copy goes there, as [`destination`] has it for this
    /// machine: into the path if that is a folder or is written as one,
    /// under the name the source has. And otherwise at the path itself,
    /// whose last part is then the name the copy is given.
    async fn destination(&self) -> anyhow::Result<(String, Option<String>)> {
        let path = self.remote.path.as_str();
        let written_as_folder = path.is_empty() || path.ends_with('/');
        if written_as_folder || self.machine.is_folder(path).await? == Some(true) {
            return Ok((path.to_owned(), None));
        }
        let (folder, name) = match path.rsplit_once('/') {
            Some(("", name)) => ("/", name),
            Some((folder, name)) => (folder, name),
            None => ("", path),
        };
        Ok((folder.to_owned(), Some(name.to_owned())))
    }

    /// The folder `dir` there, as it is written before the name of what is
    /// put in it.
    fn before(&self, dir: &str) -> String {
        let folder = mux::Remote {
            path: dir.to_owned(),
            ..self.remote.clone()
        };
        let written = folder.to_string();
        if dir.is_empty() && written.starts_with("ssh://") {
            // A path relative to the login directory needs the URL home marker.
            format!("{written}/~/")
        } else if dir.is_empty() || dir.ends_with('/') {
            written
        } else {
            format!("{written}/")
        }
    }
}

/// The chunks that are on their way to a machine reached by SSH at one
/// time, from a source that gives them one request at a time. Each small
/// file takes three exchanges with the other machine, and it is by having
/// many of them in the air together that a tree of small files is quick.
/// The place itself keeps large chunks from all being in memory at once.
#[cfg(feature = "ssh")]
const AT_ONCE_THERE: usize = 128;

/// How `ssh` is run: as it is, or as `MUX_SSH` says, which is to mux what
/// `GIT_SSH` is to git.
#[cfg(feature = "ssh")]
pub(super) fn how_to_reach() -> mux::ssh::Options {
    let mut how = mux::ssh::Options::default();
    if let Some(program) = std::env::var_os("MUX_SSH").filter(|program| !program.is_empty()) {
        how.program = program;
    }
    how
}

/// A ticket keeps its name in any destination folder.
enum TicketFolder<'a> {
    Local(&'a Path),
    #[cfg(feature = "cloud")]
    Cloud(&'a Away, String),
    #[cfg(feature = "ssh")]
    Remote(&'a There, String),
}

/// Only a directory is a valid destination for a ticket.
fn keep_name<T>((folder, name): (T, Option<String>)) -> anyhow::Result<T> {
    if let Some(name) = name {
        return misuse(format!(
            "what a ticket names keeps its own name, and cannot be copied as {name:?}. \
             Name the folder to put it in, with a `/` at its end if it is not there yet."
        ));
    }
    Ok(folder)
}

impl Copy<'_> {
    /// Copies what is at `source`, or says what a copy would do. Gives
    /// the path that was written, if anything was.
    async fn run(&self, source: &Location) -> anyhow::Result<Option<PathBuf>> {
        let args = self.args;
        if source == &Location::Pipe {
            let (_stage, source) = pipe::input().await?;
            let sources = self.sealed(vec![source]).await?;
            return self.copy(sources, engine::CopyMode::Replacing).await;
        }
        let mut selection = args.links.selection(self.rules)?;
        let sources = read_sources(
            source,
            Some(self.to),
            args.hash,
            &args.mirror,
            Listing::Available,
            &mut selection,
        )
        .await?;
        super::filters::report(self.json, self.from, &selection.excluded);
        let sources = self.sealed(sources).await?;
        if args.dry_run {
            self.plan(&sources).await?;
            Ok(None)
        } else {
            self.copy(
                sources,
                engine::CopyMode::Compare(args.compare.to_compare()),
            )
            .await
        }
    }

    /// `sources`, encrypted if the copy is to an encrypted place.
    async fn sealed(&self, sources: Vec<Arc<dyn Source>>) -> anyhow::Result<Vec<Arc<dyn Source>>> {
        match self.vault {
            Some(vault) => vault.seal(sources, false).await,
            None => Ok(sources),
        }
    }

    /// The place `real`, as the command line would name it.
    fn shown(&self, real: &str) -> String {
        self.vault
            .map_or_else(|| real.to_owned(), |vault| vault.shown(real))
    }

    /// The folder to put what a ticket names in, if the command line allows
    /// the copy.
    async fn folder_for_a_ticket(&self) -> anyhow::Result<TicketFolder<'_>> {
        #[cfg(feature = "cloud")]
        if let Some(away) = self.away {
            let dir = keep_name(away.destination().await?)?;
            return Ok(TicketFolder::Cloud(away, dir));
        }
        #[cfg(feature = "ssh")]
        if let Some(there) = self.there {
            let dir = keep_name(there.destination().await?)?;
            return Ok(TicketFolder::Remote(there, dir));
        }
        keep_name(destination(self.to))?;
        Ok(TicketFolder::Local(Path::new(self.to)))
    }

    fn check_metadata(&self, tree: &Tree, folder: &TicketFolder<'_>) -> anyhow::Result<()> {
        let local = matches!(folder, TicketFolder::Local(_));
        if self.args.links.keeps(super::Preserve::Acls) && tree.acls().is_none() {
            return misuse(
                "This ticket has no ACL records. Ask the sender to use --preserve acls or omit the option.",
            );
        }
        if !local && let Some(acls) = tree.acls() {
            return misuse(format!(
                "This ticket records {} ACLs. Choose a local destination.",
                acls.count()
            ));
        }
        if self.args.links.keeps(super::Preserve::Owner) && tree.owners().is_none() {
            return misuse(
                "This ticket has no ownership records. Ask the sender to use --preserve owner or omit the option.",
            );
        }
        if let Some(owners) = tree.owners()
            && (!cfg!(any(target_os = "linux", target_os = "macos")) || !local)
        {
            return misuse(format!(
                "This ticket records ownership for {} entries. Choose a local Linux or macOS destination.",
                owners.count()
            ));
        }
        if let Some(attrs) = tree.attributes()
            && (!cfg!(any(target_os = "linux", target_os = "macos")) || !local)
        {
            return misuse(format!(
                "This ticket records {} extended attributes. Choose a local Linux or macOS destination.",
                attrs.len()
            ));
        }
        if !tree.hard_links().is_empty() && (!cfg!(unix) || !local) {
            return misuse(format!(
                "This ticket has {} hard links. Choose a local Unix destination to keep them.",
                tree.hard_links().len()
            ));
        }
        Ok(())
    }

    /// Copies what a ticket names from the machines that hold it into
    /// `folder`. Every chunk is checked against the ticket's manifest, so
    /// the copy is verified.
    async fn fetch(
        &self,
        ticket: &Ticket,
        node: &Arc<Node>,
        folder: TicketFolder<'_>,
    ) -> anyhow::Result<Option<Report>> {
        let args = self.args;
        let finding = (!self.json).then(|| ui::spinner("finding the machines that hold it"));
        let found = mux::swarm::find(node, ticket).await;
        if let Some(finding) = finding {
            finding.finish_and_clear();
        }
        let mut found = found?;
        let artifact = found.artifact.clone();
        self.check_metadata(&artifact, &folder)?;
        let bytes = artifact.total_size();
        let checked = checked(Some(Verification::Verified));
        if args.dry_run {
            let name = artifact.name();
            let saved = match folder {
                TicketFolder::Local(dir) => dir.join(name),
                #[cfg(feature = "cloud")]
                TicketFolder::Cloud(away, dir) => {
                    PathBuf::from(format!("{}{name}", away.before(&dir)))
                }
                #[cfg(feature = "ssh")]
                TicketFolder::Remote(there, dir) => {
                    PathBuf::from(format!("{}{name}", there.before(&dir)))
                }
            };
            let files = artifact.entries().iter().filter(|e| e.is_file()).count() as u64;
            self.say_plan(&saved, bytes, files, checked);
            return Ok(None);
        }
        // The web addresses the ticket names are fetched from as well.
        let origins = mux::origins::add(&mut found, ticket).await;
        for (origin, why) in origins.iter().filter_map(|o| Some((o, o.unused.as_ref()?))) {
            eprintln!("note: nothing is fetched from {}: {why}", origin.address);
        }

        let folder = match folder {
            TicketFolder::Local(path) => path,
            #[cfg(feature = "cloud")]
            TicketFolder::Cloud(away, dir) => {
                self.forward(
                    node,
                    &found,
                    &away.before(&dir),
                    away.place_for(artifact.tree(), &dir),
                    mux::cloud::Stored::left_out,
                )
                .await?;
                return Ok(None);
            }
            #[cfg(feature = "ssh")]
            TicketFolder::Remote(there, dir) => {
                self.forward(
                    node,
                    &found,
                    &there.before(&dir),
                    mux::ssh::RemoteFolder::inside(&there.machine, artifact.tree().clone(), &dir),
                    mux::ssh::RemoteFolder::skipped_links,
                )
                .await?;
                return Ok(None);
            }
        };
        let saved = folder.join(artifact.name());
        let limits = DownloadOptions {
            preserve_acls: args.links.keeps(super::Preserve::Acls),
            preserve_owner: args.links.keeps(super::Preserve::Owner),
            max_peers: args.max_peers,
            stall_timeout: Duration::from_secs(args.stall_timeout),
            bandwidth_limit: args.bwlimit,
        };
        let showing = Shown::new(self.json, self.from, self.to, folder);
        showing.copying(artifact.tree());
        let progress = Arc::new(mux::swarm::Progress::default());
        let fetching = mux::swarm::fetch(node, found, folder, limits, progress, showing.observer());
        let fetched = fetching.await;
        showing.done();
        let report = fetched?;

        if self.json {
            tell::say(&Line::Done {
                path: &saved.to_string_lossy(),
                bytes,
                checked,
                fetched: report.fetched_bytes,
                kept: report.resumed_bytes,
                skipped_links: (report.skipped_links > 0).then_some(report.skipped_links),
                skipped_owners: (report.skipped_owners > 0).then_some(report.skipped_owners),
                skipped_acls: (report.skipped_acls > 0).then_some(report.skipped_acls),
            });
        } else {
            println!("{}\t{bytes}\t{checked}", saved.display());
            eprintln!(
                "saved    {}  ({}, {checked})",
                saved.display(),
                ui::bytes(bytes)
            );
            say_fetched(&report, &origins);
            super::ui::skipped_owners(report.skipped_owners);
            ui::skipped_acls(report.skipped_acls);
        }
        Ok(Some(report))
    }

    /// Fetch a verified snapshot directly into a remote sink. No local
    /// share is registered for a remote destination.
    #[cfg(any(feature = "cloud", feature = "ssh"))]
    async fn forward<P: mux::place::Sink + Source + 'static>(
        &self,
        node: &Arc<Node>,
        found: &mux::swarm::Found,
        before: &str,
        place: P,
        skipped: fn(&P) -> usize,
    ) -> anyhow::Result<()> {
        let place = Arc::new(place);
        let saved = format!("{before}{}", found.artifact.name());
        let started = Instant::now();
        let showing = Shown::there(self.json, self.from, self.to, before);
        showing.copying(found.artifact.tree());
        let result = found
            .fetch_into(
                node,
                place.clone(),
                self.args.peer_limits(),
                showing.observer(),
            )
            .await;
        showing.done();
        self.say_done(&saved, &result?, started, skipped(&place));
        Ok(())
    }

    /// Says what a copy would bring to `path`, as a dry run says it.
    fn say_plan(&self, path: &Path, bytes: u64, files: u64, checked: &str) {
        let path = self.shown(&path.to_string_lossy());
        if self.json {
            tell::say(&Line::Plan {
                source: self.from,
                destination: self.written,
                path: &path,
                bytes,
                files,
                checked,
            });
        } else {
            println!("{path}\t{bytes}\t{checked}");
            eprintln!(
                "would copy  {path}  ({}, {}, {checked})",
                ui::bytes(bytes),
                ui::plural(files, "file"),
            );
        }
    }

    /// Says what the copy would do, and does none of it.
    async fn plan(&self, sources: &[Arc<dyn Source>]) -> anyhow::Result<()> {
        let compare = self.args.compare.to_compare();
        #[cfg(feature = "ssh")]
        if let Some(there) = self.there {
            let (dir, name) = there.destination().await?;
            let planned = engine::plan(sources, name, DEFAULT_CHUNK_SIZE).await?;
            let tree = &planned.tree;
            let place = Arc::new(mux::ssh::RemoteFolder::inside(
                &there.machine,
                tree.clone(),
                &dir,
            ));
            let is_there = planned.is_in_with(sources, &place, compare).await?;
            let checked = checked((!is_there).then(|| planned.verification()));
            let path = format!("{}{}", there.before(&dir), tree.name());
            self.say_plan(
                Path::new(&path),
                tree.total_size(),
                planned.files(),
                checked,
            );
            return Ok(());
        }
        #[cfg(feature = "cloud")]
        if let Some(away) = self.away {
            let (dir, name) = away.destination().await?;
            let planned = engine::plan(sources, name, DEFAULT_CHUNK_SIZE).await?;
            let tree = &planned.tree;
            let place = Arc::new(away.place_for(tree, &dir));
            let is_there = planned.is_in_with(sources, &place, compare).await?;
            let checked = checked((!is_there).then(|| planned.verification()));
            let path = format!("{}{}", away.before(&dir), tree.name());
            self.say_plan(
                Path::new(&path),
                tree.total_size(),
                planned.files(),
                checked,
            );
            return Ok(());
        }
        let (folder, name) = destination(self.to);
        let planned = engine::plan(sources, name, DEFAULT_CHUNK_SIZE).await?;
        let tree = &planned.tree;
        let place = self.local_folder(tree, &folder);
        let there = planned.is_in_with(sources, &place, compare).await?;
        let checked = checked((!there).then(|| planned.verification()));
        let path = folder.join(tree.name());
        self.say_plan(&path, tree.total_size(), planned.files(), checked);
        Ok(())
    }

    fn local_folder(&self, tree: &Arc<Tree>, folder: &Path) -> Arc<Folder> {
        let folder = if self.args.links.keeps(super::Preserve::HardLinks) {
            Folder::preserving(tree.clone(), folder)
        } else {
            Folder::inside(tree.clone(), folder)
        };
        Arc::new(
            folder
                .ownership(self.args.links.keeps(super::Preserve::Owner))
                .access_lists(self.args.links.keeps(super::Preserve::Acls)),
        )
    }

    /// Copies what `sources` hold, says what was done, and gives the path
    /// that was written, if it is on this machine.
    async fn copy(
        &self,
        sources: Vec<Arc<dyn Source>>,
        compare_mode: engine::CopyMode<'_>,
    ) -> anyhow::Result<Option<PathBuf>> {
        let limits = self.args.limits();
        let started = Instant::now();
        #[cfg(feature = "ssh")]
        if let Some(there) = self.there {
            // Every request to the other machine is a packet of one
            // connection, and many can be on their way at once: for small
            // files that is what the time goes on, not the bytes.
            let limits = engine::Options {
                requests_per_supplier: limits.requests_per_supplier.max(AT_ONCE_THERE),
                ..limits
            };
            let (dir, name) = there.destination().await?;
            let before = there.before(&dir);
            let showing = Shown::there(self.json, self.from, self.written, &before);
            showing.through(self.vault);
            let made = OnceLock::new();
            let copied = engine::copy_with(
                sources,
                name,
                DEFAULT_CHUNK_SIZE,
                |tree| {
                    showing.copying(tree);
                    let place = mux::ssh::RemoteFolder::inside(&there.machine, tree.clone(), &dir);
                    made.get_or_init(|| Arc::new(place)).clone()
                },
                limits,
                showing.observer(),
                compare_mode,
            )
            .await;
            showing.done();
            let copied = copied?;
            let left_out = made.get().map_or(0, |place| place.skipped_links());
            self.say_done(
                &format!("{before}{}", copied.tree.name()),
                &copied,
                started,
                left_out,
            );
            return Ok(None);
        }
        #[cfg(feature = "cloud")]
        if let Some(away) = self.away {
            let (dir, name) = away.destination().await?;
            let before = away.before(&dir);
            let showing = Shown::there(self.json, self.from, self.written, &before);
            showing.through(self.vault);
            let made = OnceLock::new();
            let copied = engine::copy_with(
                sources,
                name,
                DEFAULT_CHUNK_SIZE,
                |tree| {
                    showing.copying(tree);
                    made.get_or_init(|| Arc::new(away.place_for(tree, &dir).directly()))
                        .clone()
                },
                limits,
                showing.observer(),
                compare_mode,
            )
            .await;
            showing.done();
            let copied = copied?;
            let left_out = made.get().map_or(0, |place| place.left_out());
            self.say_done(
                &format!("{before}{}", copied.tree.name()),
                &copied,
                started,
                left_out,
            );
            return Ok(None);
        }
        let (folder, name) = destination(self.to);
        let showing = Shown::new(self.json, self.from, self.written, &folder);
        showing.through(self.vault);
        let copied = engine::copy_with(
            sources,
            name,
            DEFAULT_CHUNK_SIZE,
            |tree| {
                showing.copying(tree);
                self.local_folder(tree, &folder)
            },
            limits,
            showing.observer(),
            compare_mode,
        )
        .await;
        showing.done();
        let copied = copied?;
        let saved = folder.join(copied.tree.name());
        self.say_done(&saved.to_string_lossy(), &copied, started, 0);
        Ok(Some(saved))
    }

    /// Says what a copy that is finished did. `saved` is where it is.
    fn say_done(
        &self,
        saved: &str,
        copied: &engine::Copied,
        started: Instant,
        skipped_links: usize,
    ) {
        if skipped_links > 0 {
            eprintln!(
                "note: left out {} that the destination cannot represent",
                ui::plural(skipped_links, "link")
            );
        }
        let saved = &self.shown(saved);
        let checked = checked(copied.verification);
        let bytes = copied.tree.total_size();
        if self.json {
            tell::say(&Line::Done {
                path: saved,
                bytes,
                checked,
                fetched: copied.fetched,
                kept: copied.resumed,
                skipped_links: (skipped_links > 0).then_some(skipped_links),
                skipped_owners: (copied.skipped_owners > 0).then_some(copied.skipped_owners),
                skipped_acls: (copied.skipped_acls > 0).then_some(copied.skipped_acls),
            });
            return;
        }
        super::ui::skipped_owners(copied.skipped_owners);
        ui::skipped_acls(copied.skipped_acls);
        // What was written is the only thing on standard output.
        println!("{saved}\t{bytes}\t{checked}");
        eprintln!("saved    {saved}  ({}, {checked})", ui::bytes(bytes));
        if copied.fetched > 0 {
            let elapsed = started.elapsed();
            eprintln!(
                "fetched  {} in {:.1}s ({})",
                ui::bytes(copied.fetched),
                elapsed.as_secs_f64(),
                ui::rate(copied.fetched, elapsed),
            );
        }
        if copied.resumed > 0 {
            eprintln!(
                "kept     {} that was already there",
                ui::bytes(copied.resumed)
            );
        }
    }
}

/// Says that a file of `bytes` was sent to the web address `to`.
#[cfg(feature = "web")]
fn say_sent(json: bool, to: &str, bytes: u64, checked: &str, started: Instant) {
    if json {
        tell::say(&Line::Done {
            path: to,
            bytes,
            checked,
            fetched: bytes,
            kept: 0,
            skipped_links: None,
            skipped_owners: None,
            skipped_acls: None,
        });
        return;
    }
    let elapsed = started.elapsed();
    println!("{to}\t{bytes}\t{checked}");
    eprintln!(
        "sent     {to}  ({} in {:.1}s, {}, {checked})",
        ui::bytes(bytes),
        elapsed.as_secs_f64(),
        ui::rate(bytes, elapsed),
    );
}

/// Where a copy goes, as `cp` has it: into `to` if that is a folder or is
/// written as one, under the name the source has. And otherwise at `to`
/// itself, which is then the name the copy is given.
pub(super) fn destination(to: &str) -> (PathBuf, Option<String>) {
    let path = Path::new(to);
    let written_as_folder = to.ends_with(['/', MAIN_SEPARATOR]) || to == "." || to == "..";
    if written_as_folder || path.is_dir() {
        return (path.to_owned(), None);
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let folder = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
        _ => PathBuf::from("."),
    };
    (folder, name)
}

/// How often a program is told how far a copy has got.
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

/// The progress of one copy: a bar on standard error for a person, or
/// lines on standard output for a program.
#[derive(Clone)]
pub(super) enum Shown {
    Bar(indicatif::ProgressBar),
    Lines(Arc<Lines>),
}

/// What the lines of one copy are made from.
pub(super) struct Lines {
    source: String,
    destination: String,
    /// The folder the copy goes into.
    folder: PathBuf,
    /// For a copy to another machine: that folder there, as it is written
    /// before the name of what is put in it.
    there: Option<String>,
    /// The tree being copied, once it is known.
    tree: OnceLock<Arc<Tree>>,
    /// What encrypts the copy, if something does.
    vault: OnceLock<Vault>,
    progress: Mutex<Progress>,
}

/// How far a copy has got, and when that was last said.
struct Progress {
    bytes: u64,
    of: u64,
    said: Instant,
}

impl Shown {
    /// The progress of a copy from `from` to `to`, as they were typed,
    /// which goes into `folder`: as lines if `json`, and as a bar if not.
    pub(super) fn new(json: bool, from: &str, to: &str, folder: &Path) -> Self {
        if !json {
            return Self::Bar(ui::bytes_bar(0, "copying"));
        }
        Self::Lines(Arc::new(Lines {
            source: from.to_owned(),
            destination: to.to_owned(),
            folder: folder.to_owned(),
            there: None,
            tree: OnceLock::new(),
            vault: OnceLock::new(),
            progress: Mutex::new(Progress {
                bytes: 0,
                of: 0,
                said: Instant::now(),
            }),
        }))
    }

    /// The same for a copy to another machine or to a store, where `before`
    /// is what the folder it goes into is written as, before the name of
    /// what is put in it.
    #[cfg(any(feature = "ssh", feature = "cloud", feature = "web"))]
    pub(super) fn there(json: bool, from: &str, to: &str, before: &str) -> Self {
        let shown = Self::new(json, from, to, Path::new(""));
        match shown {
            Self::Lines(lines) => Self::Lines(Arc::new(Lines {
                source: lines.source.clone(),
                destination: lines.destination.clone(),
                folder: PathBuf::new(),
                there: Some(before.to_owned()),
                tree: OnceLock::new(),
                vault: OnceLock::new(),
                progress: Mutex::new(Progress {
                    bytes: 0,
                    of: 0,
                    said: Instant::now(),
                }),
            })),
            bar @ Self::Bar(_) => bar,
        }
    }

    #[cfg(any(feature = "cloud", feature = "ssh", feature = "web"))]
    pub(super) fn exact(json: bool, from: &str, to: &str) -> Self {
        Self::there(json, from, to, "")
    }

    /// Notes what encrypts the copy, to name its files as they were.
    pub(super) fn through(&self, vault: Option<&Vault>) {
        if let (Self::Lines(lines), Some(vault)) = (self, vault) {
            let _ = lines.vault.set(vault.clone());
        }
    }

    /// Notes the tree that is being copied, to name its files by.
    pub(super) fn copying(&self, tree: &Arc<Tree>) {
        if let Self::Lines(lines) = self {
            let _ = lines.tree.set(tree.clone());
        }
    }

    /// What shows each thing the copy reports.
    pub(super) fn observer(&self) -> Observer {
        let shown = self.clone();
        Arc::new(move |event| match &shown {
            Self::Bar(bar) => match event {
                Event::Planned { bytes, .. } => bar.set_length(bytes),
                Event::Kept { bytes } => bar.set_position(bytes),
                Event::Stored { bytes, .. } => bar.inc(bytes),
                _ => {}
            },
            Self::Lines(lines) => lines.say(event),
        })
    }

    pub(super) fn done(self) {
        if let Self::Bar(bar) = self {
            bar.finish_and_clear();
        }
    }
}

impl Lines {
    fn say(&self, event: Event) {
        match event {
            Event::Planned { bytes, files } => {
                self.progress().of = bytes;
                tell::say(&Line::Start {
                    source: &self.source,
                    destination: &self.destination,
                    bytes,
                    files,
                });
            }
            Event::Kept { bytes } | Event::Stored { bytes, .. } => self.arrived(bytes),
            Event::Committed { file } => {
                let Some(tree) = self.tree.get() else { return };
                let Some(entry) = tree.entries().get(file) else {
                    return;
                };
                let vault = self.vault.get();
                let say = |path: &str| {
                    let shown = vault.map(|vault| vault.shown(path));
                    tell::say(&Line::File {
                        path: shown.as_deref().unwrap_or(path),
                    });
                };
                // On another machine a path is written with `/`, whatever
                // this one writes its own with.
                if let Some(before) = &self.there {
                    if before.is_empty()
                        && let Some(vault) = vault
                    {
                        tell::say(&Line::File {
                            path: &vault.below(&entry.path),
                        });
                        return;
                    }
                    if before.is_empty() {
                        let slash = if self.destination.ends_with('/') || entry.path.is_empty() {
                            ""
                        } else {
                            "/"
                        };
                        tell::say(&Line::File {
                            path: &format!("{}{slash}{}", self.destination, entry.path),
                        });
                        return;
                    }
                    let parts = [tree.name(), entry.path.as_str()];
                    let parts: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
                    say(&format!("{before}{}", parts.join("/")));
                    return;
                }
                let mut path = self.folder.join(tree.name());
                path.extend(entry.path.split('/').filter(|part| !part.is_empty()));
                say(&path.to_string_lossy());
            }
            _ => {}
        }
    }

    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        // A lock is poisoned only if a holder panicked, and what it holds
        // is numbers that are right either way.
        self.progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Counts bytes that are now at the destination, and says how far the
    /// copy has got if it has not said so lately, or if that is all of it.
    fn arrived(&self, bytes: u64) {
        let mut progress = self.progress();
        progress.bytes += bytes;
        let whole = progress.bytes >= progress.of;
        if bytes > 0 && (whole || progress.said.elapsed() >= PROGRESS_EVERY) {
            progress.said = Instant::now();
            tell::say(&Line::Progress {
                bytes: progress.bytes,
                of: progress.of,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::page::{self, Page};
    use super::*;

    /// The command reference gives the words for how far a copy was
    /// checked: in a table of them, and where it says what `checked` is
    /// in a line for a program.
    #[test]
    fn the_reference_has_the_words_for_how_far_a_copy_was_checked() {
        let page = Page::read(page::COMMANDS);
        let said = [
            checked(Some(Verification::Verified)),
            checked(Some(Verification::Consistent)),
            checked(None),
        ];
        let rows = page.table("Checked");
        let listed: Vec<&str> = rows
            .iter()
            .flat_map(|row| page::ticked(&row.cells[0]))
            .collect();
        assert_eq!(
            listed,
            said,
            "{}: the table has rows for the first, and a copy says one of the second",
            page.at(rows[0].line)
        );
        let [verified, consistent, there] = said;
        let sentence = format!("`checked` is `{verified}`, `{consistent}` or `{there}`,");
        assert!(
            page.says(&sentence),
            "{} does not say what the code has: {sentence}",
            page.path
        );
    }

    #[test]
    fn a_summary_names_who_gave_something_and_nobody_else() {
        assert_eq!(givers(1, 0), "1 machine");
        assert_eq!(givers(3, 0), "3 machines");
        assert_eq!(givers(2, 1), "2 machines and the web");
        // A machine that was beaten to every chunk is not named.
        assert_eq!(givers(0, 1), "the web");
        assert_eq!(givers(0, 2), "the web");
    }

    #[test]
    fn a_copy_goes_into_a_folder_or_takes_the_name_it_is_given() {
        let tmp = tempfile::tempdir().unwrap();
        let here = tmp.path().to_str().unwrap();
        let into = |to: &str| destination(to);

        // A folder that is there, however it is written.
        assert_eq!(into(here), (PathBuf::from(here), None));
        assert_eq!(into("."), (PathBuf::from("."), None));
        // One that is not there yet, written as a folder.
        let new = format!("{here}/new/");
        assert_eq!(into(&new), (PathBuf::from(&new), None));
        // Anything else is the name of the copy, in the folder before it.
        let named = format!("{here}/model.bin");
        assert_eq!(
            into(&named),
            (PathBuf::from(here), Some("model.bin".to_owned()))
        );
        assert_eq!(
            into("model.bin"),
            (PathBuf::from("."), Some("model.bin".to_owned()))
        );
    }
}
