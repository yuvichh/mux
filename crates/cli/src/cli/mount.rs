//! `mux mount`: a place as a folder of this machine.

use super::exit::misuse;
use std::path::PathBuf;

#[derive(clap::Args)]
pub(super) struct Args {
    /// The folder to mount
    place: String,
    /// The empty folder of this machine to mount it at
    folder: PathBuf,
    /// Let programs save, move and remove files and folders in it too
    #[arg(long)]
    write: bool,
    /// Allow other local users to use the mount, required by macFUSE on macOS before 27
    #[arg(long)]
    allow_other: bool,
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) async fn run(args: Args, _: bool) -> anyhow::Result<()> {
    let _ = (args.place, args.folder, args.write, args.allow_other);
    misuse("Mounting requires Linux or macOS. Use mux cp to fetch a folder here.")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) async fn run(args: Args, json: bool) -> anyhow::Result<()> {
    use super::{
        cp::Listing,
        files::{self, Opened},
        keeper, looker,
        vault::Vault,
    };
    use mux::store::mount::{self, Mounted};
    use mux::{Location, filter::Selection, keeper::Shown};
    use std::path::Path;

    let at = mount::mount_point(&args.folder)?;
    let place = mux::locate(&args.place)?;
    let (behind, _) = Vault::behind(&place)?;
    if let Location::Local(source) = &behind
        && at.starts_with(Path::new(source).canonicalize()?)
    {
        return misuse("Choose an empty mount point outside the source folder.");
    }
    let keeper = args.write.then(|| keeper::of(&place)).transpose()?;
    let looker = looker::of(&place)?;
    // The rest is looked into when somebody wants to see it.
    let selection = Selection {
        depth: looker.is_some().then_some(1),
        ..Selection::default()
    };
    let mode = Listing::Kept { again: false };
    let Opened {
        source,
        tree,
        known,
    } = files::open_place(&place, mode, selection).await?;
    let mounted = Mounted {
        shown: Shown {
            tree,
            source,
            known,
        },
        looker,
        keeper,
    };
    let ready = || announce(&args, json);
    mount::serve(mounted, &at, args.allow_other, ready).await?;
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn announce(args: &Args, json: bool) -> std::io::Result<()> {
    use super::tell::{self, Line, output_error};
    use std::io::Write;

    let path = args.folder.to_string_lossy();
    if json {
        let line = Line::Mounted {
            place: &args.place,
            path: &path,
            read_only: !args.write,
            allow_other: args.allow_other,
        };
        let written = tell::write(&mut std::io::stdout().lock(), &line);
        return written.map_err(|error| std::io::Error::other(output_error(&error)));
    }
    let how = if args.write {
        "for reading and writing"
    } else {
        "read-only"
    };
    let whose = if args.allow_other {
        " for all local users"
    } else {
        ""
    };
    writeln!(
        std::io::stderr().lock(),
        "Mounted {} at {path} {how}{whose}. Press Ctrl-C to unmount.",
        args.place
    )
}
