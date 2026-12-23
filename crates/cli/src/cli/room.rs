//! `mux df`: how much room a place has.

#[cfg(any(feature = "ssh", feature = "cloud"))]
use super::reached;
use super::{
    exit::misuse,
    tell::{Line, report},
    ui,
    vault::Vault,
};
use anyhow::Context;
use mux::Location;
use mux::place::{Failure, Room};

pub(super) async fn df(places: &[String], json: bool) -> anyhow::Result<()> {
    let located: Vec<Location> = places
        .iter()
        .map(|place| mux::locate(place))
        .collect::<Result<_, _>>()?;
    for (place, location) in places.iter().zip(&located) {
        // What is encrypted takes room where it is.
        let (behind, _) = Vault::behind(location)?;
        let Some(Room { total, used, free }) = of(place, &behind).await? else {
            return misuse(format!(
                "A bucket has no end, and does not say how much is in it. `mux du {place}` counts \
                 it."
            ));
        };
        let line = Line::Room {
            place,
            total,
            used,
            free,
        };
        let number = |said: Option<u64>| said.map_or("-".to_owned(), |bytes| bytes.to_string());
        report(
            json,
            &line,
            format_args!(
                "{}\t{}\t{}\t{place}",
                number(total),
                number(used),
                number(free)
            ),
        )?;
        if !json {
            eprintln!("room     {}", in_words(total, used, free));
        }
    }
    Ok(())
}

/// How much room there is at `place`, called `raw` in messages. `None` for a
/// bucket, which has no end.
pub(super) async fn of(raw: &str, place: &Location) -> anyhow::Result<Option<Room>> {
    match place {
        Location::Local(path) => match mux::store::room(path.as_ref()) {
            Err(mux::store::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(Failure::Absent(format!("Nothing is at {raw}.")).into())
            }
            room => room
                .map(Some)
                .with_context(|| format!("cannot find the disk of {raw}")),
        },
        #[cfg(feature = "ssh")]
        Location::Remote(remote) => {
            let machine = reached::machine(remote).await?;
            Ok(Some(machine.room(&remote.path).await?))
        }
        #[cfg(feature = "cloud")]
        Location::Cloud(cloud) => Ok(reached::store(cloud).await?.room(&cloud.path).await?),
        _ => misuse(format!(
            "`df` cannot say how much room {raw} has. Choose a folder, a machine reached by SSH \
             or a drive."
        )),
    }
}

fn in_words(total: Option<u64>, used: Option<u64>, free: Option<u64>) -> String {
    match (total, used, free) {
        (Some(total), _, Some(free)) => {
            format!("{} free of {}", ui::bytes(free), ui::bytes(total))
        }
        (_, _, Some(free)) => format!("{} free", ui::bytes(free)),
        (None, Some(used), None) => format!("{} used, and no limit is said", ui::bytes(used)),
        (Some(total), ..) => format!("{} in all", ui::bytes(total)),
        (None, None, None) => "nothing is said".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_is_said_in_words() {
        let (gib, some) = (1 << 30, Some(1 << 30));
        assert_eq!(
            in_words(Some(4 * gib), Some(3 * gib), some),
            "1.00 GiB free of 4.00 GiB"
        );
        assert_eq!(in_words(None, None, some), "1.00 GiB free");
        assert_eq!(
            in_words(None, some, None),
            "1.00 GiB used, and no limit is said"
        );
        assert_eq!(in_words(some, None, None), "1.00 GiB in all");
    }
}
