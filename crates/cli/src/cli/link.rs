//! `mux link`: an address at which anyone fetches one thing of a bucket or a
//! drive.

use super::{
    exit::misuse,
    reached,
    tell::{Line, report},
    vault::Vault,
};
use mux::Location;
use mux::cloud::Shared;
use std::time::Duration;

#[derive(clap::Args)]
pub(super) struct Args {
    /// An object of a bucket, or a file or a folder of a drive
    place: String,

    /// How long the link works (for example 2h or 7d) [default: a day for a
    /// bucket, and until it is taken back for a drive]
    #[arg(long, value_name = "DURATION", value_parser = mux::filter::parse_duration)]
    expires: Option<u64>,

    /// Take back the links there are, which only a drive can
    #[arg(long, conflicts_with = "expires")]
    remove: bool,
}

pub(super) async fn run(args: &Args, json: bool) -> anyhow::Result<()> {
    let place = &args.place;
    let (behind, vault) = Vault::behind(&mux::locate(place)?)?;
    let Location::Cloud(cloud) = &behind else {
        return misuse(format!(
            "`link` gives out what is in a bucket or a drive. For {place}, `mux send` gives four \
             words to fetch it with, and `mux serve` shows it to browsers."
        ));
    };
    if vault.is_some() {
        return misuse(format!(
            "What is at {place} is encrypted, and whoever opened the link could not read it. \
             `mux send` gives it to someone who has mux."
        ));
    }
    let store = reached::store(cloud).await?;
    if args.remove {
        store.unshare(&cloud.path).await?;
        report(json, &Line::Unlinked { place }, format_args!("{place}"))?;
        return Ok(());
    }
    let lasts = args.expires.map(Duration::from_secs);
    let Shared { url, until } = store.share(&cloud.path, lasts).await?;
    let until = until.as_deref();
    let line = Line::Link {
        place,
        url: &url,
        until,
    };
    report(json, &line, format_args!("{url}"))?;
    if !json {
        match until {
            Some(until) => eprintln!("until    {until}"),
            None => eprintln!("until    `mux link --remove {place}`"),
        }
    }
    Ok(())
}
