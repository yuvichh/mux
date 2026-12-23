//! The command-line interface. Everything here is presentation; the engine
//! lives in the library.

mod cp;
mod exit;
mod files;
mod filters;
mod get;
#[cfg(any(feature = "web", unix))]
mod keeper;
#[cfg(feature = "cloud")]
mod link;
#[cfg(feature = "cloud")]
mod login;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod looker;
mod manage;
mod mount;
#[cfg(test)]
mod page;
mod probe;
mod reached;
mod room;
mod seed;
mod send;
#[cfg(feature = "web")]
mod serve;
mod sync;
mod tell;
mod ui;
mod vault;

use anyhow::Context;
use clap::{ArgAction, Parser, Subcommand};
use mux::net::{Identity, NodeId, Options, Relays};
use mux::swarm::{Access, Guests, Node};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use tracing::Level;

#[derive(Parser)]
#[command(
    name = "mux",
    version,
    about = "Copies and syncs data between places: folders, the web and other machines",
    propagate_version = true
)]
struct Cli {
    /// Log more (-v for info, -vv for debug)
    #[arg(short, long, action = ArgAction::Count, global = true)]
    verbose: u8,

    /// Write what happens for a program to read: one JSON object on each
    /// line of standard output
    #[arg(long, global = true)]
    json: bool,

    /// Node key file [default: <config dir>/mux/node.key]
    #[arg(long, global = true, env = "MUX_KEY", value_name = "FILE")]
    key: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Preserve {
    /// Keep additional names for the same regular file
    HardLinks,
    /// Keep extended attributes in the user namespace
    Xattrs,
    /// Restore the owning user and group by name, falling back to numeric IDs
    Owner,
    /// Keep access control lists on a compatible filesystem
    Acls,
    /// Keep all supported metadata
    All,
}

#[derive(Clone, Default, clap::Args)]
struct Links {
    /// Follow symbolic links on local and SSH sources and copy their targets
    #[arg(short = 'L', long)]
    copy_links: bool,

    /// Keep extra metadata from a local source, including on peer offers
    #[arg(long, value_enum, value_delimiter = ',', value_name = "LIST")]
    preserve: Vec<Preserve>,
}

impl Links {
    fn keeps(&self, kind: Preserve) -> bool {
        self.preserve.contains(&kind) || self.preserve.contains(&Preserve::All)
    }

    fn selection(&self, rules: &mux::filter::Rules) -> anyhow::Result<mux::filter::Selection> {
        let mut selection = mux::filter::Selection::with_links(rules, self.copy_links);
        selection.hard_links = self.keeps(Preserve::HardLinks);
        selection.xattrs = self.keeps(Preserve::Xattrs);
        if self.keeps(Preserve::Acls) {
            selection.acls = mux::store::native_acl();
            if selection.acls.is_none() {
                return exit::misuse("Use Linux or macOS to record ACLs, or omit --preserve acls.");
            }
        }
        if self.keeps(Preserve::Owner) {
            selection.owner = mux::filter::Ownership::Record;
        }
        Ok(selection)
    }
}

/// How a connection to another machine decides how fast it may send.
#[derive(Clone, Copy, clap::ValueEnum)]
enum Congestion {
    /// Halve the rate at each lost packet
    Cubic,
    /// Hold the rate the link carries, whatever is lost: much faster where
    /// packets are lost
    Bbr,
}

impl From<Congestion> for mux::net::Congestion {
    fn from(chosen: Congestion) -> Self {
        match chosen {
            Congestion::Cubic => Self::Cubic,
            Congestion::Bbr => Self::Bbr,
        }
    }
}

/// How this machine and others reach each other.
#[derive(clap::Args, Clone)]
struct Reach {
    /// Address to listen on [default: every address, at a port the system picks]
    #[arg(long, value_name = "ADDR")]
    listen: Option<SocketAddr>,

    /// Reach machines behind routers through this relay, in place of the
    /// public ones
    #[arg(long, value_name = "URL", conflicts_with = "no_relay")]
    relay: Option<String>,

    /// Use no relay and no directory: a machine is reached at an address or
    /// not at all
    #[arg(long)]
    no_relay: bool,

    /// How to decide how fast to send to other machines
    #[arg(long, value_enum, default_value = "cubic", value_name = "cubic|bbr")]
    congestion: Congestion,
}

impl Reach {
    fn relays(&self) -> Relays {
        match &self.relay {
            Some(url) => Relays::At(url.clone()),
            None if self.no_relay => Relays::Off,
            None => Relays::Public,
        }
    }

    fn options(&self) -> Options {
        Options {
            listen: self.listen,
            relays: self.relays(),
            congestion: self.congestion.into(),
            ..Options::default()
        }
    }
}

/// Who may fetch what a command offers to other machines.
#[derive(clap::Args, Default)]
struct Sharing {
    /// Let only this machine fetch what is offered: its node id, which
    /// `mux id` prints there (repeatable)
    #[arg(long, value_name = "NODE")]
    to: Vec<NodeId>,

    /// Let only the first machine that asks fetch what is offered
    #[arg(long, conflicts_with = "to")]
    once: bool,

    /// Let the machines that fetch what is offered fetch it from each
    /// other too: each is told where the others are
    #[arg(long, conflicts_with_all = ["to", "once"])]
    swarm: bool,
}

impl Sharing {
    /// Whether the command line says anything of who may fetch.
    fn is_said(&self) -> bool {
        self.swarm || self.once || !self.to.is_empty()
    }

    /// Who may fetch one thing that is offered. Each has a secret of its
    /// own, and its own count of the machines that came.
    fn access(&self) -> Access {
        let guests = match self.to.as_slice() {
            [] if self.once => Guests::first(1),
            [] => Guests::anyone(),
            named => Guests::only(named.to_vec()),
        };
        Access {
            swarm: self.swarm,
            guests,
            ..Access::new()
        }
    }

    /// Who may fetch, in words, for the line under what is offered.
    fn in_words(&self) -> String {
        match self.to.len() {
            0 if self.swarm => "whoever has the ticket, and they fetch from each other".to_owned(),
            0 if self.once => "the first machine that asks with the ticket".to_owned(),
            0 => "whoever has the ticket".to_owned(),
            named => format!("{}, with the ticket", ui::plural(named, "named machine")),
        }
    }
}

/// How `cp` and `sync` decide whether an existing destination file already matches.
#[allow(clippy::struct_excessive_bools, reason = "clap CLI flags")]
#[derive(clap::Args, Clone, Copy, Default)]
pub(super) struct CompareFlags {
    /// Compare files by content digest instead of size and modification time
    #[arg(short = 'c', long, conflicts_with = "size_only")]
    pub(super) checksum: bool,

    /// Compare files by size alone, ignoring modification times
    #[arg(long, conflicts_with = "checksum")]
    pub(super) size_only: bool,

    /// Skip files where the destination is strictly newer than the source
    #[arg(short = 'u', long)]
    pub(super) update: bool,

    /// Skip files that already exist at the destination
    #[arg(long)]
    pub(super) ignore_existing: bool,
}

impl CompareFlags {
    pub(super) fn is_default(self) -> bool {
        !self.checksum && !self.size_only && !self.update && !self.ignore_existing
    }

    pub(super) fn to_compare(self) -> mux::mirror::Compare {
        let method = if self.checksum {
            mux::mirror::Match::Checksum
        } else if self.size_only {
            mux::mirror::Match::SizeOnly
        } else {
            mux::mirror::Match::SizeAndTime
        };
        mux::mirror::Compare {
            method,
            update: self.update,
            ignore_existing: self.ignore_existing,
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Send files or folders to another machine: gives four words to fetch
    /// them with, and ends when they have arrived
    Send(send::Args),
    /// Fetch what four words, a ticket, a web address or `host:path` names
    Get(get::Args),
    /// Copy from one place to another
    #[command(override_usage = "mux cp [OPTIONS] <SOURCE>... <DESTINATION>")]
    Cp(cp::Args),
    /// Make a folder hold what a place holds
    Sync(sync::Args),
    /// Move or rename files and folders between places
    #[command(override_usage = "mux mv [OPTIONS] <SOURCE>... <DESTINATION>")]
    Mv(manage::MvArgs),
    /// Remove files or folders from a local, SSH or cloud place
    Rm(manage::RmArgs),
    /// Create directories at one or more local, SSH or cloud places
    Mkdir {
        #[arg(required = true, value_name = "PLACE")]
        places: Vec<String>,
    },
    /// Remove empty directories at one or more local, SSH or cloud places
    Rmdir {
        #[arg(required = true, value_name = "PLACE")]
        places: Vec<String>,
    },
    /// Create an empty file or update its modification time
    Touch {
        #[arg(required = true, value_name = "PLACE")]
        places: Vec<String>,
    },
    /// List paths and sizes recursively
    Ls {
        place: String,
        /// Maximum directory depth to list (1 lists immediate children)
        #[arg(long, value_name = "N")]
        max_depth: Option<usize>,
        /// Follow symbolic links on local and SSH sources
        #[arg(short = 'L', long)]
        copy_links: bool,
        #[command(flatten)]
        filters: filters::Args,
    },
    /// Count files, folders and total bytes recursively
    Du {
        place: String,
        /// Follow symbolic links on local and SSH sources
        #[arg(short = 'L', long)]
        copy_links: bool,
        #[command(flatten)]
        filters: filters::Args,
    },
    /// Say how much room a place has, and how much of it is free
    Df {
        /// Folders, machines reached by SSH, or drives
        #[arg(required = true, value_name = "PLACE")]
        places: Vec<String>,
    },
    /// Display a folder as an indented tree
    Tree {
        place: String,
        /// Maximum directory depth to display (1 shows immediate children)
        #[arg(long, value_name = "N")]
        max_depth: Option<usize>,
        /// Follow symbolic links on local and SSH sources
        #[arg(short = 'L', long)]
        copy_links: bool,
        #[command(flatten)]
        filters: filters::Args,
    },
    /// Stream one file to standard output
    Cat { place: String },
    /// Compute the SHA-256 of each file
    Hash {
        place: String,
        /// Follow symbolic links on local and SSH sources
        #[arg(short = 'L', long)]
        copy_links: bool,
        #[command(flatten)]
        filters: filters::Args,
    },
    /// Compare two files or trees by content
    Check {
        left: String,
        right: String,
        /// Compare paths, entry kinds and file sizes without reading file contents
        #[arg(long)]
        size_only: bool,
        /// Follow symbolic links on local and SSH sources
        #[arg(short = 'L', long)]
        copy_links: bool,
        #[command(flatten)]
        filters: filters::Args,
    },
    /// Give out one thing of a bucket or a drive: prints an address at which
    /// anyone can fetch it
    #[cfg(feature = "cloud")]
    Link(link::Args),
    /// Mount a folder on Linux or macOS until interrupted
    Mount(mount::Args),
    /// Show a place to browsers, and to programs that speak HTTP or WebDAV
    #[cfg(feature = "web")]
    Serve(serve::Args),
    /// Say what is at a place, without copying it
    Probe(probe::Args),
    /// Offer files or folders under a ticket: `send --ticket` under its
    /// first name
    #[command(hide = true)]
    Seed(seed::Args),
    /// Print this machine's node id
    Id,
    /// List the kinds of place this build can read and write
    Protocols,
    /// Let mux into a drive: opens the page of the drive that asks you
    #[cfg(feature = "cloud")]
    Login(login::Args),
    /// Take back what `mux login` was given, and forget it
    #[cfg(feature = "cloud")]
    Logout {
        /// The drive to sign out of
        #[arg(value_parser = mux::cloud::DRIVES, value_name = "DRIVE")]
        drive: String,
    },
}

pub(crate) fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(cli.verbose);
    let json = cli.json;

    let outcome = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")
        .and_then(|runtime| runtime.block_on(run(cli)));

    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let exit = exit::Exit::of(&error);
            let message = format!("{error:#}");
            eprintln!("error: {message}");
            if let Some(hint) = exit.hint() {
                eprintln!("hint: {hint}");
            }
            if json {
                // A closed output pipe may itself be the error being reported.
                let _ = tell::write(
                    &mut std::io::stdout().lock(),
                    &tell::Line::Error {
                        code: exit as u8,
                        kind: exit.kind(),
                        message: &message,
                        hint: exit.hint(),
                    },
                );
            }
            exit.into()
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Mv(args) => manage::mv(&args, cli.json).await,
        Command::Rm(args) => manage::rm(&args, cli.json).await,
        Command::Mkdir { places } => manage::mkdir(&places, cli.json).await,
        Command::Rmdir { places } => manage::rmdir(&places, cli.json).await,
        Command::Touch { places } => manage::touch(&places, cli.json).await,
        Command::Df { places } => room::df(&places, cli.json).await,
        #[cfg(feature = "cloud")]
        Command::Link(args) => link::run(&args, cli.json).await,
        Command::Ls {
            place,
            max_depth,
            copy_links,
            filters,
        } => files::list(&place, max_depth, copy_links, &filters, cli.json).await,
        Command::Du {
            place,
            copy_links,
            filters,
        } => files::du(&place, copy_links, &filters, cli.json).await,
        Command::Tree {
            place,
            max_depth,
            copy_links,
            filters,
        } => files::tree(&place, max_depth, copy_links, &filters, cli.json).await,
        Command::Cat { place } => files::cat(&place, cli.json).await,
        Command::Hash {
            place,
            copy_links,
            filters,
        } => files::hash(&place, copy_links, &filters, cli.json).await,
        Command::Check {
            left,
            right,
            size_only,
            copy_links,
            filters,
        } => files::check(&left, &right, size_only, copy_links, &filters, cli.json).await,
        Command::Mount(args) => mount::run(args, cli.json).await,
        #[cfg(feature = "web")]
        Command::Serve(args) => serve::run(args, cli.json).await,
        Command::Cp(args) => cp::run(args, cli.json, cli.key.as_deref()).await,
        Command::Probe(args) => probe::run(&args, cli.json, cli.key.as_deref()).await,
        Command::Sync(args) => sync::run(&args, cli.json, cli.key.as_deref()).await,
        Command::Seed(args) => seed::run(args, cli.key.as_deref(), cli.json).await,
        Command::Send(args) => send::run(args, cli.key.as_deref(), cli.json).await,
        Command::Get(args) => get::run(args, cli.json, cli.key.as_deref()).await,
        #[cfg(feature = "cloud")]
        Command::Login(args) => login::run(args, cli.json).await,
        #[cfg(feature = "cloud")]
        Command::Logout { drive } => login::out(&drive, cli.json).await,
        Command::Id => {
            let node = identity(cli.key.as_deref())?.node_id().to_string();
            tell::report(
                cli.json,
                &tell::Line::Id { node: &node },
                format_args!("{node}"),
            )?;
            Ok(())
        }
        Command::Protocols => {
            let protocols = mux::protocols();
            let mut out = std::io::stdout().lock();
            if cli.json {
                protocols.iter().try_for_each(|protocol| {
                    tell::write(
                        &mut out,
                        &tell::Line::Protocol {
                            scheme: protocol.scheme,
                            reads: protocol.reads,
                            writes: protocol.writes,
                            about: protocol.about,
                        },
                    )
                })
            } else {
                out.write_all(ui::protocols(&protocols).as_bytes())
            }
            .map_err(|e| tell::output_error(&e))?;
            Ok(())
        }
    }
}

/// A node of this machine, to reach other machines with: made only when a
/// command has to do with another machine, so that no other command gives
/// this one a key or opens a socket.
async fn node(key: Option<&Path>, reach: &Reach) -> anyhow::Result<Arc<Node>> {
    Node::bind(&identity(key)?, &reach.options())
        .await
        .context("cannot open a socket to listen on")
}

/// How long a command that is over waits for the other machines to hear
/// that it is going. They are told at once, and a node that shuts down
/// goes on listening for what they say back, for as long as three round
/// trips: a second when the other machine is reached through a relay. A
/// command that has what it came for does not wait that out.
const LEAVE: std::time::Duration = std::time::Duration::from_millis(250);

/// Closes the node's connections and stops serving.
async fn leave(node: &Arc<Node>) {
    if tokio::time::timeout(LEAVE, node.shutdown()).await.is_err() {
        // The other machines were told at once. What is cut short is the
        // wait to hear them say so back. The library takes a node that is
        // let go of in the middle of that for one that was never closed,
        // and says so as an error. So this node is not let go of at all:
        // the program is ending, and takes it along.
        std::mem::forget(Arc::clone(node));
    }
}

/// This machine's key, created on first use.
fn identity(key: Option<&Path>) -> anyhow::Result<Identity> {
    match key {
        Some(path) => Identity::load_or_create(path)
            .with_context(|| format!("cannot load the node key at {}", path.display())),
        // The usual place, adopting a key left by the tool's former name.
        None => Identity::load_or_create_default().with_context(|| {
            format!(
                "cannot load the node key at {}",
                Identity::default_path().display()
            )
        }),
    }
}

/// The crates that are mux. What one of them logs, mux says. The command
/// line's own is `mux`.
const OWN: [&str; 9] = [
    "cloud", "crypt", "engine", "fs", "model", "mux", "peer", "ssh", "web",
];

/// The most that is shown at a verbosity, from any crate.
fn most_shown(verbosity: u8) -> Level {
    match verbosity {
        0 => Level::WARN,
        1 => Level::INFO,
        _ => Level::DEBUG,
    }
}

/// Whether what is logged at `level` under `target` is shown.
///
/// Without `-v`, a warning is shown only if mux wrote it. A library warns
/// in its own words of what mux deals with, or says in a sentence of its
/// own that tells what to do: that a cloud gave no key, that a relay was
/// slow to answer. An error is shown whoever logs it.
fn is_shown(level: Level, target: &str, verbosity: u8) -> bool {
    let own = OWN.iter().any(|name| {
        let rest = target.strip_prefix(name);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    });
    level <= most_shown(verbosity) && (verbosity > 0 || own || level == Level::ERROR)
}

fn init_logging(verbosity: u8) {
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let shown = tracing_subscriber::filter::filter_fn(move |logged| {
        is_shown(*logged.level(), logged.target(), verbosity)
    })
    // Said beforehand, so that what is never shown costs nothing where it
    // is logged.
    .with_max_level_hint(most_shown(verbosity));
    let written = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false)
        .without_time();
    tracing_subscriber::registry()
        .with(written.with_filter(shown))
        .init();
}

/// The command line as the documents write it, held to the one that is
/// read here.
#[cfg(test)]
mod tests {
    use super::*;

    /// Without `-v` a library's warning is not shown, and mux's own is.
    /// The first target is the one that showed this: the signer of
    /// requests to a store, on a machine in a cloud that gave it no key.
    #[test]
    fn without_v_a_warning_is_shown_only_if_mux_wrote_it() {
        for library in [
            "reqsign_core::signer",
            "iroh::magicsock",
            "webpki",
            "fs_extra",
            "muxer",
        ] {
            assert!(!is_shown(Level::WARN, library, 0), "{library}");
            assert!(is_shown(Level::ERROR, library, 0), "{library}");
            assert!(is_shown(Level::WARN, library, 1), "{library}");
        }
        for own in [
            "peer::swarm::server",
            "engine::transfer",
            "mux",
            "web",
            "fs::folder",
        ] {
            assert!(is_shown(Level::WARN, own, 0), "{own}");
            assert!(!is_shown(Level::INFO, own, 0), "{own}");
        }
        assert!(is_shown(Level::INFO, "anything", 1));
        assert!(!is_shown(Level::DEBUG, "anything", 1));
        assert!(is_shown(Level::DEBUG, "anything", 2));
        assert!(!is_shown(Level::TRACE, "anything", 9));
    }

    /// Every crate of mux is one whose warnings are shown: a new one is
    /// added to the list, or what it warns of is never seen.
    #[test]
    fn every_crate_of_mux_is_one_whose_warnings_are_shown() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        for found in std::fs::read_dir(crates).unwrap() {
            let name = found.unwrap().file_name().into_string().unwrap();
            // This crate is the one that is called `mux`.
            let name = if name == "cli" { "mux" } else { name.as_str() };
            assert!(OWN.contains(&name), "{name} is not in OWN");
        }
    }

    use super::page::{self, Page};
    use super::{Cli, ui};
    use clap::CommandFactory;
    use mux::artifact::{DEFAULT_CHUNK_SIZE, MAX_CHUNK_SIZE, MIN_CHUNK_SIZE};
    use std::collections::BTreeSet;

    /// One flag of a command.
    struct Flag {
        long: String,
        short: Option<char>,
        hidden: bool,
        /// What `--help` calls its value, if it takes one.
        value: Option<String>,
        /// The value it has when it is not given, if it takes one.
        default: Option<String>,
    }

    /// One command, with every flag it takes: its own, and those every
    /// command takes.
    struct Known {
        name: String,
        hidden: bool,
        flags: Vec<Flag>,
    }

    impl Known {
        fn of(command: &clap::Command) -> Self {
            let flag = |arg: &clap::Arg| {
                let takes = arg.get_action().takes_values();
                let first = |values: &[clap::builder::OsStr]| {
                    Some(values.first()?.to_string_lossy().into_owned())
                };
                Some(Flag {
                    long: arg.get_long()?.to_owned(),
                    short: arg.get_short(),
                    hidden: arg.is_hide_set(),
                    value: arg
                        .get_value_names()
                        .filter(|_| takes)
                        .and_then(|names| Some(names.first()?.to_string())),
                    default: first(arg.get_default_values()).filter(|_| takes),
                })
            };
            Self {
                name: command.get_name().to_owned(),
                hidden: command.is_hide_set(),
                flags: command.get_arguments().filter_map(flag).collect(),
            }
        }

        fn flag(&self, long: &str) -> Option<&Flag> {
            self.flags.iter().find(|flag| flag.long == long)
        }
    }

    /// Every command, as clap has it once it is built: `help` and the
    /// flags `--help` and `--version` are commands and flags too.
    fn commands() -> Vec<Known> {
        let mut cli = Cli::command();
        cli.build();
        cli.get_subcommands().map(Known::of).collect()
    }

    /// The commands that take `--long`.
    fn takers<'a>(commands: &'a [Known], long: &str) -> Vec<&'a Known> {
        let takes = |command: &&Known| command.flag(long).is_some();
        commands.iter().filter(takes).collect()
    }

    /// Flags a document names that are another program's: here, one of
    /// `rsync`.
    const OF_OTHERS: [(&str, &str); 1] = [("docs/how-it-works.md", "fsync")];

    /// A command as a document writes it: the line, the command's name,
    /// and what follows the name. What `mux` is followed by is taken for
    /// the name of a command if it is a word in small letters.
    fn written(page: &Page) -> Vec<(usize, String, String)> {
        // In a block that shows a terminal, a command is a line that
        // begins with the `$` of a shell, and the other lines are what
        // was printed. In a block of commands every line is one. A block
        // of anything else is a picture, or bytes. What follows a `#` is
        // a note.
        let blocks = page.block_lines().into_iter().filter_map(|mut code| {
            let line = code.text.trim();
            let line = match code.kind.as_str() {
                "console" => line.strip_prefix("$ ")?,
                "sh" => line,
                _ => return None,
            };
            code.text = line.split("  # ").next().unwrap_or(line).to_owned();
            Some(code)
        });
        let codes = page.spans().into_iter().chain(blocks);
        codes
            .filter_map(|code| {
                let rest = code.text.trim().strip_prefix("mux ")?.trim_start();
                let (name, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                let word = !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase());
                word.then(|| (code.line, name.to_owned(), rest.to_owned()))
            })
            .collect()
    }

    /// A flag that was renamed or taken away is not left behind in a
    /// document, and no document runs a command there is not, or gives a
    /// command a flag it does not take.
    #[test]
    fn every_command_and_flag_a_document_writes_is_one_there_is() {
        let commands = commands();
        let mut wrong = Vec::new();
        for path in page::ALL {
            let page = Page::read(path);
            for (line, text) in page.lines() {
                for flag in page::flags(text) {
                    let foreign = OF_OTHERS.contains(&(path, flag));
                    if !foreign && takers(&commands, flag).is_empty() {
                        wrong.push(format!(
                            "{}: writes --{flag}, and no command takes a flag of that name",
                            page.at(line)
                        ));
                    }
                }
            }
            for (line, name, rest) in written(&page) {
                let Some(command) = commands.iter().find(|command| command.name == name) else {
                    wrong.push(format!(
                        "{}: runs `mux {name}`, and there is no such command",
                        page.at(line)
                    ));
                    continue;
                };
                for flag in page::flags(&rest) {
                    if command.flag(flag).is_none() {
                        wrong.push(format!(
                            "{}: gives `mux {name}` the flag --{flag}, which it does not take",
                            page.at(line)
                        ));
                    }
                }
            }
            // A short flag, where it is written by itself as code.
            for code in page.spans() {
                let short = code.text.strip_prefix('-').unwrap_or("");
                let mut letters = short.chars();
                let (Some(letter), None) = (letters.next(), letters.next()) else {
                    continue;
                };
                let taken = |command: &Known| command.flags.iter().any(|f| f.short == Some(letter));
                if letter.is_ascii_alphabetic() && !commands.iter().any(taken) {
                    wrong.push(format!(
                        "{}: writes -{letter}, and no command takes a flag of that letter",
                        page.at(code.line)
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    /// What `--help` lists, the command reference has: a command or a
    /// flag that is added is written there too. What `--help` hides need
    /// not be.
    #[test]
    fn the_reference_has_every_command_and_every_flag() {
        let page = Page::read(page::COMMANDS);
        let ran: BTreeSet<String> = written(&page)
            .into_iter()
            .map(|(_, name, _)| name)
            .collect();
        let flags: BTreeSet<&str> = page
            .lines()
            .flat_map(|(_, text)| page::flags(text))
            .collect();
        let spans = page.spans();
        let mut missing = BTreeSet::new();
        for command in commands().iter().filter(|command| !command.hidden) {
            if !ran.contains(&command.name) {
                missing.insert(format!(
                    "the command `mux {}` is nowhere in {}",
                    command.name, page.path
                ));
            }
            for flag in command.flags.iter().filter(|flag| !flag.hidden) {
                if !flags.contains(flag.long.as_str()) {
                    missing.insert(format!(
                        "the flag --{}, which `mux {}` takes, is nowhere in {}",
                        flag.long, command.name, page.path
                    ));
                }
                let Some(short) = flag.short else { continue };
                let short = format!("-{short}");
                if !spans.iter().any(|code| code.text == short) {
                    missing.insert(format!(
                        "`{short}`, which is short for --{}, is nowhere in {}",
                        flag.long, page.path
                    ));
                }
            }
        }
        let missing: Vec<String> = missing.into_iter().collect();
        assert!(missing.is_empty(), "\n{}", missing.join("\n"));
    }

    /// Where the reference writes a flag with the name of its value, as
    /// in `--streams <N>`, the name is the one `--help` gives it.
    #[test]
    fn a_value_is_named_in_the_reference_as_help_names_it() {
        let page = Page::read(page::COMMANDS);
        let commands = commands();
        let mut checked = 0;
        for code in page.spans() {
            for (at, _) in code.text.match_indices("--") {
                let Some(&long) = page::flags(&code.text[at..]).first() else {
                    continue;
                };
                // What follows the flag, if it is a name between angles.
                let after = &code.text[at + 2 + long.len()..];
                let Some(named) = after
                    .strip_prefix(" <")
                    .and_then(|rest| rest.split('>').next())
                else {
                    continue;
                };
                // After a flag that takes no value, it is the next thing
                // on the command line that is named, and not a value.
                let help: BTreeSet<&str> = takers(&commands, long)
                    .iter()
                    .filter_map(|command| command.flag(long)?.value.as_deref())
                    .collect();
                if help.is_empty() {
                    continue;
                }
                checked += 1;
                assert!(
                    help.contains(named),
                    "{}: writes `--{long} <{named}>`, and `--help` writes its value as {help:?}",
                    page.at(code.line)
                );
            }
        }
        assert!(checked > 10, "only {checked} flags were found with a value");
    }

    /// A flag that is left out has the value the reference says it has.
    /// The value is looked for where the reference says what the flag
    /// is: in a row of a table that begins with the flag, or in a
    /// sentence that has it, together with the word `default`.
    #[test]
    fn the_reference_gives_the_default_of_every_flag_that_has_one() {
        let page = Page::read(page::COMMANDS);
        let (rows, sentences) = (page.rows(), page.sentences());
        let mut defaults = BTreeSet::new();
        for command in commands() {
            for flag in command.flags {
                defaults.extend(flag.default.map(|default| (flag.long, default)));
            }
        }
        assert!(defaults.len() >= 5, "{defaults:?}");
        for (long, default) in defaults {
            let named = |text: &str| page::flags(text).contains(&long.as_str());
            let gives = |text: &str| {
                let says = |one: &str| {
                    page::has_word(&one.to_lowercase(), "default") && page::has_word(one, &default)
                };
                text.split(". ").any(says)
            };
            // Where the flag is said, and whether its default is there.
            let in_rows = rows
                .iter()
                .filter(|row| named(&row.cells[0]))
                .map(|row| (row.line, gives(&row.cells[1..].join(". "))));
            let in_prose = sentences
                .iter()
                .filter(|sentence| named(&sentence.text))
                .map(|sentence| (sentence.line, gives(&sentence.text)));
            let places: Vec<(usize, bool)> = in_rows.chain(in_prose).collect();
            let lines: Vec<usize> = places.iter().map(|(line, _)| *line).collect();
            assert!(
                places.iter().any(|(_, given)| *given),
                "{} says what --{long} is on lines {lines:?}, and none of them says that \
                 its default is {default}, which is what the code has",
                page.path
            );
        }
    }

    /// The sizes a chunk may have, as the reference gives them for
    /// `seed --chunk-size`: the smallest, the largest and the usual one.
    #[test]
    fn the_reference_gives_the_chunk_sizes_that_are_taken() {
        let page = Page::read(page::COMMANDS);
        let rows = page.rows();
        let row = rows
            .iter()
            .find(|row| page::flags(&row.cells[0]) == ["chunk-size"])
            .expect("the reference has a row for --chunk-size");
        let sizes: Vec<u32> = row.cells[1]
            .split([' ', '.'])
            .filter(|word| word.ends_with(|c: char| c.is_ascii_uppercase()))
            .filter_map(|word| ui::parse_size(word).ok())
            .collect();
        assert_eq!(
            sizes,
            [MIN_CHUNK_SIZE, MAX_CHUNK_SIZE, DEFAULT_CHUNK_SIZE],
            "{}: says a chunk is `{}`, and the code takes {MIN_CHUNK_SIZE} to \
             {MAX_CHUNK_SIZE} bytes and {DEFAULT_CHUNK_SIZE} when it is told nothing",
            page.at(row.line),
            row.cells[1]
        );
    }

    /// The flags of how machines reach each other are said to be the
    /// same for certain commands: those are the commands that take them.
    #[test]
    fn the_reference_names_the_commands_that_take_the_flags_of_reach() {
        let page = Page::read(page::COMMANDS);
        let begins = "They are the same for ";
        let sentences = page.sentences();
        let sentence = sentences
            .iter()
            .find(|sentence| sentence.text.starts_with(begins))
            .expect("the reference says which commands the flags of reach are for");
        let said: BTreeSet<&str> = page::ticked(&sentence.text).into_iter().collect();
        let commands = commands();
        let taking: BTreeSet<&str> = takers(&commands, "listen")
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(
            said,
            taking,
            "{}: names these commands, and --listen is taken by {taking:?}",
            page.at(sentence.line)
        );
    }

    /// The reference shows what `mux protocols` prints, for a build with
    /// every kind of place in it.
    #[cfg(all(feature = "web", feature = "ssh"))]
    #[test]
    fn the_reference_shows_what_protocols_prints() {
        let page = Page::read(page::COMMANDS);
        let blocks = page.block_lines();
        let ran = blocks
            .iter()
            .position(|code| code.text == "$ mux protocols")
            .expect("the reference runs `mux protocols`");
        let printed = ui::protocols(&mux::protocols());
        for (shown, line) in blocks[ran + 1..].iter().zip(printed.lines()) {
            assert_eq!(
                shown.text,
                line,
                "{}: is not what `mux protocols` prints there",
                page.at(shown.line)
            );
        }
        assert!(
            blocks.len() > ran + printed.lines().count(),
            "{}: `mux protocols` prints {} lines, and the reference shows fewer",
            page.at(blocks[ran].line),
            printed.lines().count()
        );
    }

    /// The reference says which release it describes.
    #[test]
    fn the_reference_is_of_this_release() {
        let page = Page::read(page::COMMANDS);
        let release = format!(
            "This describes the commands of release {}.{}.",
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR")
        );
        assert!(
            page.says(&release),
            "{} does not say `{release}`, and this is version {}",
            page.path,
            env!("CARGO_PKG_VERSION")
        );
    }
}
