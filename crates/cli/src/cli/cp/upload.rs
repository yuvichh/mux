//! A file sent to a web address. It goes as it is read, and one with a
//! digest is checked before the first byte does.
use super::{Args, Shown, misuse, pipe};
use anyhow::Context;
use mux::Location;
use mux::place::Event;
use mux::web::Upload;
use std::path::Path;
use std::time::Instant;

pub(super) async fn run(
    args: &Args,
    sources: &[Location],
    address: &str,
    json: bool,
    key: Option<&Path>,
) -> anyhow::Result<()> {
    let into = address.split(['?', '#']).next().unwrap_or(address);
    if sources.len() > 1 && !into.ends_with('/') {
        return misuse("End the web address with `/` to send several files below it.");
    }
    if sources.contains(&Location::Pipe) && into.ends_with('/') {
        return misuse("Give the whole web address for standard input, which has no name.");
    }
    for source in sources {
        pipe::one_file(
            args,
            source,
            key,
            "A web address",
            async |file, tree, checked| {
                let upload = Upload::to(address, tree.name())?;
                let (to, from) = (upload.to_string(), source.in_a_message());
                let started = Instant::now();
                let showing = Shown::exact(json, &from, &to);
                showing.copying(tree);
                let observer = showing.observer();
                let (bytes, seen) = (tree.total_size(), observer.clone());
                observer(Event::Planned { bytes, files: 1 });
                let sent = upload.send(file, bytes, move |bytes| {
                    let supplier = [0; 32];
                    seen(Event::Stored { supplier, bytes });
                });
                let sent = sent.await;
                if sent.is_ok() {
                    observer(Event::Committed { file: 0 });
                }
                showing.done();
                sent?;
                super::say_sent(json, &to, bytes, checked, started);
                Ok(())
            },
        )
        .await
        .with_context(|| format!("cannot copy from {}", source.in_a_message()))?;
    }
    Ok(())
}
