//! What a folder is shown as: a page for a person, and a list for a program
//! that speaks WebDAV.

use super::ask::Property;
use super::file::{Version, kind};
use super::locks::{Lock, Locks};
use super::reply::Reply;
use super::shelf::{Found, Item, Listing};
use hyper::StatusCode;
use hyper::header::{CONTENT_SECURITY_POLICY, HeaderValue};
use model::artifact::Entry;
use model::place::Room;
use std::fmt::Write;

const STYLE: &str = "\
:root{color-scheme:light dark}\
body{font:16px/1.5 system-ui,sans-serif;max-width:60rem;margin:2rem auto;padding:0 1rem}\
h1{font-size:1.1rem;overflow-wrap:anywhere}\
table{border-collapse:collapse;width:100%}\
th,td{text-align:left;padding:.25rem 0;border-bottom:1px solid #8884}\
td:first-child{overflow-wrap:anywhere}\
th+th,td+td{text-align:right;white-space:nowrap;padding-left:1.5rem;font-variant-numeric:tabular-nums}\
@media(max-width:40rem){th:last-child,td:last-child{display:none}}";

/// The page of a folder: what is in it, the folders first.
pub(super) fn page(listing: &Listing, folder: usize, path: &str) -> Reply {
    let name = listing.nested.tree().name();
    let mut page = format!(
        "<!doctype html>\n<html lang=\"en\">\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width\">\n\
         <title>{}</title>\n<style>{STYLE}</style>\n<h1>",
        escaped(if path.is_empty() { name } else { path })
    );
    // The way here, each folder on it a link.
    let above = if path.is_empty() {
        0
    } else {
        path.split('/').count()
    };
    let steps = std::iter::once(name).chain(path.split('/').filter(|step| !step.is_empty()));
    for (depth, step) in steps.enumerate() {
        let up = "../".repeat(above - depth);
        let up = if up.is_empty() { "./" } else { &up };
        let _ = write!(page, "<a href=\"{up}\">{}</a>/", escaped(step));
    }
    page.push_str("</h1>\n<table>\n<tr><th>Name<th>Size<th>Changed (UTC)\n");
    let (folders, files): (Vec<Item<'_>>, Vec<_>) = listing
        .items(folder)
        .into_iter()
        .partition(|item| matches!(item.found, Found::Folder(_)));
    for item in folders.iter().chain(&files) {
        let (entry, slash) = match item.found {
            Found::Folder(entry) => (entry, "/"),
            Found::File(entry) => (entry, ""),
        };
        let size = match item.found {
            Found::Folder(_) => String::new(),
            Found::File(_) => size(listing.entry(entry).map_or(0, Entry::size)),
        };
        let changed = Version::of(listing, entry).modified;
        // `Tue, 17 Nov 2026 10:00:00 GMT` without the day and the seconds.
        let changed = changed.as_ref().and_then(|time| time.written.get(5..22));
        let _ = writeln!(
            page,
            "<tr><td><a href=\"{}{slash}\">{}{slash}</a><td>{size}<td>{}",
            encoded(item.name),
            escaped(item.name),
            changed.unwrap_or_default()
        );
    }
    page.push_str("</table>\n");
    // The names on the page were given by others. Should one slip through as
    // more than a name, nothing it says is run.
    let only_style = HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'");
    Reply::written(StatusCode::OK, "text/html; charset=utf-8", page)
        .with(CONTENT_SECURITY_POLICY, only_style)
}

/// What is known of one thing, and if `deep` also of what is in it, as
/// `PROPFIND` is answered.
///
/// All that is known is sent whatever was asked for. Clients take from it
/// what they want.
pub(super) fn properties(
    listing: &Listing,
    found: Found,
    path: &str,
    deep: bool,
    locks: Option<&Locks>,
    room: Room,
) -> Reply {
    let mut list = String::from(BEGUN);
    let name = path.rsplit('/').next().filter(|name| !name.is_empty());
    let name = name.unwrap_or_else(|| listing.nested.tree().name());
    let address = address_of(path);
    describe(&mut list, listing, found, &address, name, locks, room);
    if let Found::Folder(folder) = found
        && deep
    {
        for item in listing.items(folder) {
            // A program that goes through all folders would go round for
            // ever where a link leads to a folder it is in.
            if item.is_link && matches!(item.found, Found::Folder(_)) {
                continue;
            }
            let address = format!("{address}/{}", encoded(item.name));
            describe(
                &mut list, listing, item.found, &address, item.name, locks, room,
            );
        }
    }
    ended(list)
}

/// How a list of what is known of things begins.
const BEGUN: &str =
    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n";

fn ended(mut list: String) -> Reply {
    list.push_str("</D:multistatus>\n");
    Reply::written(StatusCode::MULTI_STATUS, XML, list)
}

const XML: &str = "application/xml; charset=utf-8";

/// The address of `path`, without the host and without a `/` at its end.
fn address_of(path: &str) -> String {
    let mut address = String::new();
    for step in path.split('/').filter(|step| !step.is_empty()) {
        let _ = write!(address, "/{}", encoded(step));
    }
    address
}

/// Says of each property that it cannot be set.
pub(super) fn unset(path: &str, properties: &[Property]) -> Reply {
    let address = address_of(path);
    let address = if address.is_empty() { "/" } else { &address };
    let mut list = format!("{BEGUN}<D:response><D:href>{address}</D:href><D:propstat><D:prop>");
    for Property { space, name } in properties {
        let (space, name) = (escaped(space), escaped(name));
        let _ = write!(list, "<P:{name} xmlns:P=\"{space}\"/>");
    }
    list.push_str(
        "</D:prop><D:status>HTTP/1.1 403 Forbidden</D:status></D:propstat></D:response>\n",
    );
    ended(list)
}

/// Says which lock a client holds from now on.
pub(super) fn lock_given(status: StatusCode, lock: &Lock) -> Reply {
    let mut text =
        String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:prop xmlns:D=\"DAV:\">");
    held(&mut text, Some(lock));
    text.push_str("</D:prop>\n");
    Reply::written(status, XML, text)
}

/// Says what lock there is on something.
fn held(list: &mut String, lock: Option<&Lock>) {
    list.push_str("<D:lockdiscovery>");
    if let Some(lock) = lock {
        let _ = write!(
            list,
            "<D:activelock><D:locktype><D:write/></D:locktype>\
             <D:lockscope><D:exclusive/></D:lockscope><D:depth>{}</D:depth>\
             <D:owner>{}</D:owner><D:timeout>Second-{}</D:timeout>\
             <D:locktoken><D:href>{}</D:href></D:locktoken></D:activelock>",
            if lock.deep { "infinity" } else { "0" },
            escaped(&lock.owner),
            lock.lasts.as_secs(),
            escaped(&lock.token),
        );
    }
    list.push_str("</D:lockdiscovery>");
}

fn describe(
    list: &mut String,
    listing: &Listing,
    found: Found,
    address: &str,
    name: &str,
    locks: Option<&Locks>,
    room: Room,
) {
    let (entry, slash) = match found {
        Found::Folder(entry) => (entry, "/"),
        Found::File(entry) => (entry, ""),
    };
    let _ = write!(
        list,
        "<D:response><D:href>{address}{slash}</D:href><D:propstat><D:prop>\
         <D:displayname>{}</D:displayname>",
        escaped(name)
    );
    let version = Version::of(listing, entry);
    if let Found::File(_) = found {
        let size = listing.entry(entry).map_or(0, Entry::size);
        let _ = write!(
            list,
            "<D:resourcetype/><D:getcontentlength>{size}</D:getcontentlength>\
             <D:getcontenttype>{}</D:getcontenttype>",
            kind(name)
        );
        if let Some(tag) = version.tag {
            let _ = write!(list, "<D:getetag>{}</D:getetag>", escaped(&tag));
        }
    } else {
        list.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
        let Room { used, free, .. } = room.complete();
        for (name, bytes) in [("available", free), ("used", used)] {
            if let Some(bytes) = bytes {
                let _ = write!(list, "<D:quota-{name}-bytes>{bytes}</D:quota-{name}-bytes>");
            }
        }
    }
    if let Some(time) = version.modified {
        let _ = write!(
            list,
            "<D:getlastmodified>{}</D:getlastmodified>",
            time.written
        );
    }
    if let Some(locks) = locks {
        list.push_str(
            "<D:supportedlock><D:lockentry><D:lockscope><D:exclusive/></D:lockscope>\
             <D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock>",
        );
        let path = listing.entry(entry).map_or("", |entry| &entry.path);
        held(list, locks.on(path).as_ref());
    }
    list.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\n");
}

/// A place is listed a folder at a time. Everything below a folder at once
/// is an answer without end for a large place.
pub(super) fn too_deep() -> Reply {
    Reply::written(
        StatusCode::FORBIDDEN,
        XML,
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>\n"
            .to_owned(),
    )
}

/// `text` as it is written in HTML and in XML. A character that XML has no
/// way to write is replaced.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\u{fffe}' | '\u{ffff}' => out.push('\u{fffd}'),
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// A name as it is written in an address. All but letters, digits and four
/// signs is escaped, so that no name is taken for a scheme, a query or a
/// folder.
fn encoded(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A size for a person.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1023.95 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_written_so_that_it_is_only_a_name() {
        assert_eq!(encoded("a b#?%/é:"), "a%20b%23%3F%25%2F%C3%A9%3A");
        assert_eq!(encoded("plain-._~9"), "plain-._~9");
        assert_eq!(
            escaped("<a href=\"x\" id='y'>&\u{1}"),
            "&lt;a href=&quot;x&quot; id=&#39;y&#39;&gt;&amp;\u{fffd}"
        );
    }

    #[test]
    fn a_size_is_written_with_one_decimal() {
        for (bytes, written) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (1_048_575, "1.0 MiB"),
            (1_610_612_736, "1.5 GiB"),
            (u64::MAX, "16.0 EiB"),
        ] {
            assert_eq!(size(bytes), written);
        }
    }
}
