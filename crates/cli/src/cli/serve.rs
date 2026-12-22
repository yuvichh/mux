//! `mux serve`: a place shown to browsers, and to programs that speak HTTP
//! or WebDAV.

use super::{
    cp::Listing,
    exit::misuse,
    files::{self, Opened},
    filters,
    tell::{Line, output_error, write},
};
use anyhow::Context;
use mux::place::Failure;
use mux::web::serve::{Login, Server, Shown};
use std::io::Write;
use std::sync::Arc;

/// Where the name and the password are read from. An argument would show
/// them to every user of this machine.
const LOGIN: &str = "MUX_SERVE_LOGIN";

#[derive(clap::Args)]
pub(super) struct Args {
    /// The file or folder to show
    place: String,
    /// The port, address or both to answer at: `8080` for this machine alone, `:8080` for all
    #[arg(long, value_name = "ADDRESS", default_value = "8080")]
    address: String,
    /// Follow symbolic links on local and SSH sources
    #[arg(short = 'L', long)]
    copy_links: bool,
    #[command(flatten)]
    filters: filters::Args,
}

pub(super) async fn run(args: Args, json: bool) -> anyhow::Result<()> {
    let login = std::env::var(LOGIN).ok().filter(|login| !login.is_empty());
    let login = login.map(|login| Login::parse(&login));
    let Ok(login) = login.map(|login| login.ok_or(())).transpose() else {
        return misuse(format!(
            "Set {LOGIN} to a name and a password with a colon between them, as `ann:secret`."
        ));
    };
    let rules = Arc::new(args.filters.read()?);
    let place: Arc<str> = args.place.into();
    let named = place.clone();
    let list = move |again| {
        let (place, rules) = (named.clone(), rules.clone());
        async move {
            let mode = Listing::Serve { again };
            let Opened {
                source,
                tree,
                known,
            } = files::open(&place, mode, &rules, args.copy_links).await?;
            anyhow::Ok(Shown {
                tree,
                source,
                known,
            })
        }
    };
    // A place that cannot be read is said to be so before anything listens.
    let shown = list(false).await?;
    let server = Server::bind(&args.address, login).await?;
    let relist = Box::new(move || -> mux::place::Pending<'static, Shown> {
        let listed = list(true);
        Box::pin(async move {
            listed
                .await
                .map_err(|error| Failure::Unreachable(format!("{error:#}")))
        })
    });
    let serving = async {
        announce(&server, &place, json).map_err(|error| output_error(&error))?;
        Err(server.run(shown, relist).await.into())
    };
    tokio::select! {
        // Ctrl-C is listened for before anyone is told that it ends this.
        biased;
        interrupted = tokio::signal::ctrl_c() => interrupted.context("cannot wait for Ctrl-C"),
        ended = serving => ended,
    }
}

fn announce(server: &Server, place: &str, json: bool) -> std::io::Result<()> {
    let (url, login, open) = (server.url(), server.asks_for_login(), server.is_open());
    if json {
        return write(
            &mut std::io::stdout().lock(),
            &Line::Serving {
                place,
                url: &url,
                login,
                open,
            },
        );
    }
    let mut out = std::io::stderr().lock();
    writeln!(
        out,
        "Serving {place} at {url} read-only. Press Ctrl-C to stop."
    )?;
    match (open, login) {
        (true, false) => writeln!(
            out,
            "note: anyone who can reach this machine can read it. Set {LOGIN}=name:password to \
             let in only those who know them."
        ),
        (true, true) => writeln!(
            out,
            "note: the password and the files travel in the clear. Put a server with TLS in front \
             of this one, unless you trust the network."
        ),
        (false, _) => Ok(()),
    }
}
