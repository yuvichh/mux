//! `mux sync`: make a folder hold what a place holds.
//!
//! This file reads the command line and says what happened. What to do
//! about each path is decided by `mux::mirror`, and it is carried out by
//! `mux::sync`.

use super::cp::{self, Shown};
use super::exit::misuse;
use super::tell::{self, Line};
use super::ui;
use anyhow::{Context, bail};
use mux::Location;
use mux::artifact::Tree;
use mux::engine;
use mux::filter::{Rules, Selection};
use mux::mirror::Step;
use mux::mirror::pair::Policy;
use mux::mirror::reconcile::Conflict;
use mux::sync::{Input, Looked, Options};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// How `--two-way` handles a conflicting edit or delete-vs-edit.
#[derive(Clone, Copy, clap::ValueEnum)]
enum ConflictPolicy {
    /// Stop before changing either folder
    Stop,
    /// Keep the newer copy by modification time, or stop on a tie
    Newer,
    /// Keep the older copy by modification time, or stop on a tie
    Older,
    /// Keep the larger copy in bytes, or stop on a tie
    Larger,
    /// Keep the smaller copy in bytes, or stop on a tie
    Smaller,
    /// Let the first folder win
    Left,
    /// Let the second folder win
    Right,
    /// Keep both copies under deterministic conflict names on both sides
    KeepBoth,
}

impl From<ConflictPolicy> for Conflict {
    fn from(policy: ConflictPolicy) -> Self {
        match policy {
            ConflictPolicy::Stop => Self::Stop,
            ConflictPolicy::Newer => Self::Newer,
            ConflictPolicy::Older => Self::Older,
            ConflictPolicy::Larger => Self::Larger,
            ConflictPolicy::Smaller => Self::Smaller,
            ConflictPolicy::Left => Self::Left,
            ConflictPolicy::Right => Self::Right,
            ConflictPolicy::KeepBoth => Self::KeepBoth,
        }
    }
}

#[derive(clap::Args, Clone)]
pub(super) struct Args {
    #[command(flatten)]
    filters: super::filters::Args,

    #[command(flatten)]
    compare: super::CompareFlags,

    /// The place to match: a ticket, web address, file or folder
    #[arg(value_name = "SOURCE")]
    source: String,

    /// The folder, or the file, to make match it
    #[arg(value_name = "DESTINATION")]
    destination: String,

    /// Take away what the destination has and the source has not
    #[arg(long)]
    delete: bool,

    #[command(flatten)]
    pair: PairFlags,

    /// Keep syncing a local source after changes until Ctrl-C
    #[arg(long, conflicts_with_all = ["two_way", "dry_run"])]
    watch: bool,

    /// Scan again after this many seconds even without notifications
    #[arg(long, requires = "watch", value_name = "SECONDS", default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..))]
    rescan: u32,

    /// Say what would be done, and do none of it
    #[arg(long)]
    dry_run: bool,

    #[command(flatten)]
    care: Care,

    #[command(flatten)]
    reach: super::Reach,

    /// The most parts of a file to fetch at once from the source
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
}

#[derive(clap::Args, Clone)]
struct PairFlags {
    /// Merge additions and edits in both folders. Add --delete to propagate removals.
    #[arg(long, conflicts_with_all = ["copy_links", "preserve"])]
    two_way: bool,

    /// How --two-way handles conflicts [default: stop]
    #[arg(
        long,
        value_enum,
        default_value = "stop",
        requires = "two_way",
        value_name = "POLICY"
    )]
    conflict: ConflictPolicy,
}

/// The rules that keep a sync from losing what a person would want
/// back, and how to set each aside.
#[derive(clap::Args, Clone)]
struct Care {
    /// Also delete excluded entries at the destination (requires --delete)
    #[arg(long, requires = "delete", conflicts_with = "two_way")]
    delete_excluded: bool,

    /// Keep nothing of what is taken away or replaced. Without this it is
    /// moved to a folder named `.mux-trash` inside the destination.
    #[arg(long)]
    no_trash: bool,

    /// Move replaced or deleted files into this directory instead of `.mux-trash`
    #[arg(long, value_name = "DIR", conflicts_with_all = ["no_trash", "two_way"])]
    backup_dir: Option<String>,

    /// Append this suffix to each backed-up filename (e.g. `.bak`)
    #[arg(long, value_name = "EXT", conflicts_with_all = ["no_trash", "two_way"])]
    suffix: Option<String>,

    /// Go on though more than half of what the destination has would be
    /// removed
    #[arg(long)]
    force: bool,
}

/// Whether a sync was carried out, or only looked at.
#[derive(Clone, Copy)]
enum Told<'a> {
    /// It was only looked at.
    Planned,
    /// It was carried out, and what it took away is in `trash`, if it took
    /// anything away and kept it.
    Done {
        trash: Option<&'a str>,
        fetched: u64,
        kept: u64,
        skipped_owners: usize,
        skipped_acls: usize,
    },
}

pub(super) async fn run(args: &Args, json: bool, key: Option<&Path>) -> anyhow::Result<()> {
    if !args.watch {
        return once(args, json, key).await;
    }
    let Location::Local(path) = mux::locate(&args.source)? else {
        return misuse(
            "--watch needs a local source file or folder. Omit --watch for a remote source.",
        );
    };
    let root = Path::new(&path)
        .canonicalize()
        .with_context(|| format!("Cannot watch {path}. Check the source path and permissions."))?;
    let destination = mux::locate(&args.destination)?;
    let mut watched = args.clone();
    // Edits in the same second can have the same length and timestamp.
    if !watched.compare.size_only {
        watched.compare.checksum = true;
    }
    let pass = async || {
        if Path::new(&path).canonicalize().ok().as_ref() != Some(&root) {
            bail!(
                "Watched source {path} disappeared or changed location. Check it and restart sync."
            );
        }
        if let Location::Local(to) = &destination {
            let target = mux::store::resolve_local(Path::new(to))?;
            if root.starts_with(&target) || target.starts_with(&root) {
                return misuse(
                    "Choose separate source and destination paths for --watch. Neither may contain the other.",
                );
            }
        }
        once(&watched, json, key).await
    };
    mux::sync::watch(&root, Duration::from_secs(args.rescan.into()), pass).await
}

async fn once(args: &Args, json: bool, key: Option<&Path>) -> anyhow::Result<()> {
    let source = mux::locate(&args.source)?;
    if matches!(source, Location::Hub(_) | Location::Image(_)) {
        if args.pair.two_way {
            return misuse(format!(
                "{source} is read-only. Remove --two-way to sync from it."
            ));
        }
        // Neither Git nor a registry records when a file was changed.
        let mut snapshot = args.clone();
        snapshot.compare.checksum = !args.compare.size_only;
        return from_source(&snapshot, source, json, key).await;
    }
    from_source(args, source, json, key).await
}

async fn from_source(
    args: &Args,
    source: Location,
    json: bool,
    key: Option<&Path>,
) -> anyhow::Result<()> {
    let rules = args.filters.read()?;
    if let Some(suffix) = args.care.suffix.as_deref()
        && (suffix.is_empty() || !mux::artifact::is_safe_component(&format!("file{suffix}")))
    {
        return misuse("Give a non-empty --suffix without path separators (for example `.bak`).");
    }
    if !rules.is_empty() && matches!(source, Location::Ticket(_) | Location::Web(_)) {
        return misuse(
            "Filters require folder sources. Remove the filters or apply them when offering a folder.",
        );
    }
    let destination = mux::locate(&args.destination)?;
    if !args.links.preserve.is_empty()
        && (!matches!(destination, Location::Local(_))
            || !matches!(source, Location::Local(_) | Location::Ticket(_)))
    {
        return misuse("Use --preserve with a local folder or ticket and a local destination.");
    }
    if let Some(raw) = &args.care.backup_dir {
        mux::sync::check_backup(&source, &destination, raw)?;
    }
    if let (Location::Cloud(from), Location::Cloud(to)) = (&source, &destination)
        && from.scheme == to.scheme
        && from.bucket == to.bucket
        && mux::mirror::overlap(&from.path, &to.path)
    {
        return misuse(
            "Cloud sync requires separate source and destination paths. Choose a non-overlapping folder.",
        );
    }
    if let (Location::Remote(from), Location::Remote(to)) = (&source, &destination)
        && from.host == to.host
        && from.port == to.port
    {
        return misuse("For sync on a single SSH host, run mux there with two local paths.");
    }
    if args.pair.two_way {
        if args.compare.size_only || args.compare.update || args.compare.ignore_existing {
            return misuse(
                "--size-only, --update and --ignore-existing are for one-way sync. Two-way sync \
                 always compares content digests; use --checksum to re-hash cloud files without \
                 using cached validators.",
            );
        }
        return two_way(args, json, &source, &destination, &rules).await;
    }
    if !matches!(
        destination,
        Location::Local(_) | Location::Remote(_) | Location::Cloud(_)
    ) {
        return misuse(format!(
            "{} is not a folder on this machine or a writable remote",
            args.destination
        ));
    }
    if let Location::Ticket(ticket) = &source {
        let node = super::node(key, &args.reach).await?;
        let result = async {
            let input = Input::ticket(&node, ticket).await?;
            direction(args, json, &destination, input, &rules).await?;
            Ok(())
        }
        .await;
        super::leave(&node).await;
        return result;
    }
    let inside = match &destination {
        Location::Local(path) => Some(format!("{path}/")),
        _ => None,
    };
    let listing = if args.delete {
        cp::Listing::Complete
    } else {
        cp::Listing::Available
    };
    let mut selection = args.links.selection(&rules)?;
    let sources = cp::sync_filtered(&source, inside.as_deref(), listing, &mut selection, json)
        .await
        .with_context(|| format!("cannot look at {source}"))?;
    let protected = if args.care.delete_excluded {
        Rules::default()
    } else {
        selection.destination_rules()
    };
    direction(
        args,
        json,
        &destination,
        Input::places(&sources),
        &protected,
    )
    .await?;
    Ok(())
}

async fn direction(
    args: &Args,
    json: bool,
    to: &Location,
    input: Input<'_>,
    protected: &Rules,
) -> anyhow::Result<BTreeMap<String, Vec<u8>>> {
    match to {
        Location::Local(path) => {
            run_from(
                args,
                json,
                Path::new(path),
                input
                    .protect(protected)
                    .preserve_acls(args.links.keeps(super::Preserve::Acls))
                    .preserve_owner(args.links.keeps(super::Preserve::Owner))
                    .preserve_links(args.links.keeps(super::Preserve::HardLinks)),
            )
            .await
        }
        #[cfg(feature = "cloud")]
        Location::Cloud(path) => {
            let target =
                mux::sync::Destination::cloud_filtered(path, cp::staging_for(path), protected)
                    .await?;
            to_remote(args, json, &target, input).await
        }
        #[cfg(feature = "ssh")]
        Location::Remote(path) => {
            let target =
                mux::sync::Destination::ssh_filtered(path, &cp::how_to_reach(), protected).await?;
            to_remote(args, json, &target, input).await
        }
        _ => misuse("Choose a local, SSH or cloud destination."),
    }
}

async fn two_way(
    args: &Args,
    json: bool,
    left: &Location,
    right: &Location,
    rules: &Rules,
) -> anyhow::Result<()> {
    let state = mux::sync::Pair::state(left, right).await?;
    let (mut a, mut b) = (Selection::new(rules), Selection::new(rules));
    let first = cp::sync_filtered(left, None, cp::Listing::Resuming, &mut a, json).await?;
    let second = cp::sync_filtered(right, None, cp::Listing::Resuming, &mut b, json).await?;
    let policy = Policy {
        delete: args.delete,
        conflict: args.pair.conflict.into(),
    };
    let mut pair = mux::sync::Pair::compare_with(
        state,
        (&first, &a),
        (&second, &b),
        policy,
        args.compare.checksum,
    )
    .await?;
    if !args.dry_run {
        pair.check_deletions(args.care.force)?;
    }
    let mut forward = args.clone();
    forward.compare = super::CompareFlags::default();
    let mut reverse = forward.clone();
    std::mem::swap(&mut reverse.source, &mut reverse.destination);
    let mut recorded = Vec::new();
    for (from_left, batch) in pair.conflict_batches()? {
        let origin = if from_left {
            args.source.as_str()
        } else {
            args.destination.as_str()
        };
        for (target_name, to, is_right) in [
            (args.source.as_str(), left, false),
            (args.destination.as_str(), right, true),
        ] {
            let mut copy_args = forward.clone();
            copy_args.source = origin.to_owned();
            copy_args.destination = target_name.to_owned();
            copy_args.delete = false;
            let validators = direction(&copy_args, json, to, batch.input(), rules).await?;
            recorded.push((is_right, validators));
        }
    }
    for (dir_args, to, is_right, input) in [
        (&forward, right, true, pair.to_right()),
        (&reverse, left, false, pair.to_left()),
    ] {
        if !json {
            eprintln!("{} → {}", dir_args.source, dir_args.destination);
        }
        let validators = direction(dir_args, json, to, input, rules).await?;
        recorded.push((is_right, validators));
    }
    for (is_right, validators) in recorded {
        pair.record_validators(is_right, validators);
    }
    if !args.dry_run {
        pair.save().context("Could not record the common file hashes. Check the space and permissions in MUX_STAGING.")?;
    }
    Ok(())
}

async fn run_from(
    args: &Args,
    json: bool,
    to: &Path,
    input: Input<'_>,
) -> anyhow::Result<BTreeMap<String, Vec<u8>>> {
    if args.dry_run {
        let looked = input
            .look_with(to, args.delete, args.compare.to_compare())
            .await?;
        say(args, json, &looked, Told::Planned);
        if let Some(why) = looked.stopped(args.care.force) {
            eprintln!("note: a sync would stop here: {why}");
        }
        return Ok(BTreeMap::new());
    }

    let options = options(args);
    let folder = to.parent().unwrap_or(Path::new("."));
    let showing = Shown::new(json, &args.source, &args.destination, folder);
    let synced = input
        .sync(to, &options, showing.observer(), |tree| {
            showing.copying(tree);
        })
        .await;
    showing.done();
    let synced = synced?;
    report(args, json, &synced)?;
    Ok(synced.validators)
}

fn options(args: &Args) -> Options {
    Options {
        remove: args.delete,
        trash: !args.care.no_trash,
        backup_dir: args.care.backup_dir.clone(),
        suffix: args.care.suffix.clone().unwrap_or_default(),
        force: args.care.force,
        compare: args.compare.to_compare(),
        limits: engine::Options {
            requests_per_supplier: args.streams.max(1),
            stall_timeout: Duration::from_secs(args.stall_timeout),
            bandwidth_limit: args.bwlimit,
            ..engine::Options::default()
        },
    }
}

#[cfg(any(feature = "cloud", feature = "ssh"))]
async fn to_remote(
    args: &Args,
    json: bool,
    to: &mux::sync::Destination,
    input: Input<'_>,
) -> anyhow::Result<BTreeMap<String, Vec<u8>>> {
    let showing = Shown::exact(json, &args.source, &args.destination);
    let result = input
        .to_remote(
            to,
            &options(args),
            args.dry_run,
            showing.observer(),
            |tree| showing.copying(tree),
        )
        .await;
    showing.done();
    let synced = result?;
    if args.dry_run {
        say(args, json, &synced.looked, Told::Planned);
        if let Some(why) = synced.looked.stopped(args.care.force) {
            eprintln!("note: a sync would stop here: {why}");
        }
        return Ok(BTreeMap::new());
    }
    report(args, json, &synced)?;
    Ok(synced.validators)
}

fn report(args: &Args, json: bool, synced: &mux::sync::Synced) -> anyhow::Result<()> {
    let trash = synced.trash.as_deref().map(Path::to_string_lossy);
    let trash = trash.as_deref();
    let (fetched, kept) = synced
        .copied
        .as_ref()
        .map_or((0, 0), |copied| (copied.fetched, copied.resumed));
    say(
        args,
        json,
        &synced.looked,
        Told::Done {
            trash,
            fetched,
            kept,
            skipped_owners: synced.copied.as_ref().map_or(0, |c| c.skipped_owners),
            skipped_acls: synced
                .looked
                .skipped_acls
                .max(synced.copied.as_ref().map_or(0, |c| c.skipped_acls)),
        },
    );
    let blocked = synced.looked.plan.count(Step::Blocked);
    if blocked > 0 {
        bail!(
            "{} left as it was: a folder is where the source has something else. With \
             --delete the folder is replaced.",
            ui::plural(blocked, "path")
        );
    }
    Ok(())
}

/// The word for a step.
fn word(step: Step) -> &'static str {
    match step {
        Step::Keep => "keep",
        Step::Add => "add",
        Step::Replace => "replace",
        Step::Touch => "touch",
        Step::Remove => "remove",
        Step::Blocked => "blocked",
    }
}

/// The path of an entry of a tree, if there is such a tree and entry.
fn path_of(tree: Option<&Tree>, entry: Option<usize>) -> Option<&str> {
    Some(tree?.entries().get(entry?)?.path.as_str())
}

fn say_steps(json: bool, looked: &Looked) {
    let (plan, wanted, was) = (&looked.plan, &looked.wanted, looked.was.as_ref());
    for planned in &plan.steps {
        if planned.step == Step::Keep {
            continue;
        }
        let path =
            path_of(Some(wanted), planned.source).or_else(|| path_of(was, planned.destination));
        // The root has no path of its own.
        let path = match path {
            None | Some("") => ".",
            Some(path) => path,
        };
        let step = word(planned.step);
        if json {
            tell::say(&Line::Step { step, path });
        } else {
            println!("{step}\t{path}");
        }
    }
}

/// Says what there was to do: a line for each path where there was
/// something, and then how much of each.
fn say(args: &Args, json: bool, looked: &Looked, told: Told<'_>) {
    if !args.pair.two_way {
        super::filters::report(json, &args.destination, &looked.excluded);
    }
    say_steps(json, looked);
    let (plan, wanted) = (&looked.plan, &looked.wanted);
    let count = |step| plan.count(step);
    let bytes = plan.bytes(wanted);
    if json {
        let (source, destination) = (args.source.as_str(), args.destination.as_str());
        let (add, replace, touch) = (count(Step::Add), count(Step::Replace), count(Step::Touch));
        let (remove, keep) = (count(Step::Remove), count(Step::Keep));
        let blocked = count(Step::Blocked);
        tell::say(&match told {
            Told::Done {
                trash,
                fetched,
                kept,
                skipped_owners,
                skipped_acls,
            } => Line::Synced {
                source,
                destination,
                add,
                replace,
                touch,
                remove,
                keep,
                blocked,
                bytes,
                fetched,
                kept,
                trash,
                skipped_owners: (skipped_owners > 0).then_some(skipped_owners),
                skipped_acls: (skipped_acls > 0).then_some(skipped_acls),
            },
            Told::Planned => Line::SyncPlan {
                source,
                destination,
                add,
                replace,
                touch,
                remove,
                keep,
                blocked,
                bytes,
                stopped: looked.stopped(args.care.force),
            },
        });
        return;
    }
    if let Told::Done {
        skipped_owners,
        skipped_acls,
        ..
    } = told
    {
        ui::skipped_owners(skipped_owners);
        ui::skipped_acls(skipped_acls);
    }
    if plan.is_done() {
        eprintln!("nothing to do: {} already matches", args.destination);
        return;
    }
    // The same counts, as what was done or as what would be.
    let words = match told {
        Told::Done { .. } => ["added", "replaced", "touched", "removed"],
        Told::Planned => ["would add", "replace", "touch", "remove"],
    };
    let transfer = match told {
        Told::Done { fetched, kept, .. } => {
            format!("{} fetched, {} reused", ui::bytes(fetched), ui::bytes(kept))
        }
        Told::Planned => format!("{} to bring", ui::bytes(bytes)),
    };
    eprintln!(
        "{} {}, {} {}, {} {} and {} {}, and kept {}  ({transfer})",
        words[0],
        count(Step::Add),
        words[1],
        count(Step::Replace),
        words[2],
        count(Step::Touch),
        words[3],
        count(Step::Remove),
        count(Step::Keep),
    );
    match told {
        Told::Done {
            trash: Some(trash), ..
        } => {
            eprintln!("what was replaced or removed is in {trash}");
        }
        Told::Planned if count(Step::Blocked) > 0 => eprintln!(
            "note: {} blocked: a folder is where the source has something else, and nothing \
             is removed without --delete",
            ui::plural(count(Step::Blocked), "path")
        ),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::page::{self, Page};
    use super::{Step, word};

    /// The command reference has a row for each step a sync says on
    /// standard output, under the word it is said with. A path that is
    /// kept is not said.
    #[test]
    fn the_reference_has_the_word_for_every_step_that_is_said() {
        let page = Page::read(page::COMMANDS);
        let rows = page.table("Step");
        let listed: Vec<&str> = rows
            .iter()
            .flat_map(|row| page::ticked(&row.cells[0]))
            .collect();
        let every = [
            Step::Keep,
            Step::Add,
            Step::Replace,
            Step::Touch,
            Step::Remove,
            Step::Blocked,
        ];
        let said: Vec<&str> = every
            .into_iter()
            .filter(|step| *step != Step::Keep)
            .map(word)
            .collect();
        assert_eq!(
            listed,
            said,
            "{}: the table has rows for the first, and a sync says the second",
            page.at(rows[0].line)
        );
    }
}
