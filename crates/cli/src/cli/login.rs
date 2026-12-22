//! `mux login` and `mux logout`: letting mux into a drive, and taking that
//! back. Everything but the talking to a person is the library's.

use super::tell::{self, Line};
use mux::cloud::{SignIn, SignedOut};
use std::process::{Command, Stdio};

#[derive(clap::Args)]
pub(super) struct Args {
    /// The drive to sign in to
    #[arg(value_parser = mux::cloud::DRIVES, value_name = "DRIVE")]
    drive: String,

    /// Ask for no more than to read what is in the drive
    #[arg(long)]
    read_only: bool,
}

pub(super) async fn run(args: Args, json: bool) -> anyhow::Result<()> {
    let signing = SignIn::begin(&args.drive, args.read_only).await?;
    let (page, name) = (signing.page().to_owned(), signing.name());
    if json {
        tell::say(&Line::SignIn {
            drive: &args.drive,
            page: &page,
        });
    } else {
        eprintln!("Allow mux to use {name} in your browser:\n\n  {page}\n");
        eprintln!(
            "On a machine with no browser, open that anywhere, and paste here the address it \
             ends at. The page there will not load, which is as it should be."
        );
    }
    // From another machine there is no browser here to open.
    if std::env::var_os("SSH_CONNECTION").is_none() {
        open(&page);
    }
    let (typed, pasted) = tokio::sync::oneshot::channel();
    // Not one of the runtime's threads, which would be waited for at the
    // end, and nobody may ever type anything.
    std::thread::spawn(move || {
        let mut line = String::new();
        if std::io::stdin()
            .read_line(&mut line)
            .is_ok_and(|read| read > 1)
        {
            let _ = typed.send(line);
        }
    });
    signing.finish(async { pasted.await.ok() }).await?;
    if json {
        tell::say(&Line::SignedIn { drive: &args.drive });
    } else {
        eprintln!(
            "Signed in to {name}. Try `mux ls {drive}://`, and `mux logout {drive}` to undo it.",
            drive = args.drive
        );
    }
    Ok(())
}

pub(super) async fn out(drive: &str, json: bool) -> anyhow::Result<()> {
    let done = mux::cloud::logout(drive).await?;
    if json {
        tell::say(&Line::SignedOut {
            drive,
            everywhere: done == SignedOut::Everywhere,
        });
        return Ok(());
    }
    match done {
        SignedOut::WasNot => eprintln!("mux was not signed in to {drive}."),
        SignedOut::Everywhere => eprintln!("Signed out of {drive}."),
        SignedOut::OnlyHere => eprintln!(
            "Forgotten here. The drive did not confirm that it took the permission back: look at \
             the programs you have allowed in the settings of your account there."
        ),
    }
    Ok(())
}

/// Opens `page` in the browser of this system, if it has one. The address
/// is on the screen for when it has not.
fn open(page: &str) {
    let (program, before): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    let _ = Command::new(program)
        .args(before)
        .arg(page)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}
