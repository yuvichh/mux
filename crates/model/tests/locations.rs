//! Properties of tickets and locations, checked on generated inputs.

use model::Error;
use model::access::Secret;
use model::artifact::Hash;
use model::location::{Cloud, Crypt, Location, Protocol, Remote};
use model::ticket::{NodeId, Ticket, TicketPeer, Whereabouts};
use proptest::collection::vec;
use proptest::prelude::*;
use std::fmt::Write;
use std::net::IpAddr;

/// A build with every protocol the model has a rule for.
const EVERY: [Protocol; 16] = [
    protocol("hf", true, false),
    protocol("oci", true, false),
    protocol("file", true, true),
    protocol("http", true, false),
    protocol("https", true, false),
    protocol("mux", true, false),
    protocol("peer", false, true),
    protocol("ssh", true, false),
    protocol("s3", true, false),
    protocol("gs", true, false),
    protocol("az", true, false),
    protocol("gdrive", true, true),
    protocol("dropbox", true, true),
    protocol("onedrive", true, true),
    protocol("webdav", true, true),
    protocol("crypt", true, true),
];

const fn protocol(scheme: &'static str, reads: bool, writes: bool) -> Protocol {
    Protocol {
        scheme,
        reads,
        writes,
        about: "",
    }
}

fn parse(text: &str) -> Result<Location, Error> {
    Location::parse(text, &EVERY)
}

fn hash() -> impl Strategy<Value = Hash> {
    any::<[u8; 32]>().prop_map(Hash::from_bytes)
}

fn node() -> impl Strategy<Value = NodeId> {
    any::<[u8; 32]>().prop_map(NodeId::from_bytes)
}

/// A host as it may be written in a ticket or a web address: an IP address
/// or a DNS name.
fn host() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<[u8; 4]>().prop_map(|b| IpAddr::from(b).to_string()),
        any::<[u8; 16]>().prop_map(|b| format!("[{}]", IpAddr::from(b))),
        "[a-z][a-z0-9-]{0,12}(\\.[a-z][a-z0-9-]{0,8}){0,2}",
    ]
}

/// Where a ticket may say a peer is: at an address, by way of a relay, or
/// nothing at all.
fn whereabouts() -> impl Strategy<Value = Option<Whereabouts>> {
    let address = (host(), any::<u16>())
        .prop_map(|(host, port)| Whereabouts::Address(format!("{host}:{port}")));
    let relay = (any::<bool>(), host(), proptest::option::of(any::<u16>())).prop_map(
        |(secure, host, port)| {
            let scheme = if secure { "https" } else { "http" };
            let port = port.map_or(String::new(), |port| format!(":{port}"));
            Whereabouts::Relay(format!("{scheme}://{host}{port}/"))
        },
    );
    proptest::option::of(prop_oneof![address, relay])
}

fn ticket() -> impl Strategy<Value = Ticket> {
    let peer = (node(), whereabouts()).prop_map(|(node, at)| TicketPeer { node, at });
    let origins = vec(web_address().prop_map(|(_, kept)| kept), 0..3);
    let access = (
        any::<[u8; 16]>().prop_map(Secret::from_bytes),
        any::<bool>(),
    );
    (hash(), access, vec(peer, 0..5), origins).prop_map(
        |(artifact, (secret, swarm), peers, origins)| Ticket {
            artifact,
            secret,
            swarm,
            peers,
            origins,
        },
    )
}

/// A path as a person types it, with no scheme: relative, absolute, or on a
/// Windows drive.
fn path() -> impl Strategy<Value = String> {
    let start = prop_oneof![
        Just(""),
        Just("/"),
        Just("./"),
        Just("../"),
        Just("C:\\"),
        Just("c:/"),
        Just("\\\\server\\"),
    ];
    let separator = prop_oneof![Just("/"), Just("\\")];
    (start, vec("[^/\\\\:\\x00]{1,8}", 1..4), separator)
        .prop_map(|(start, names, separator)| format!("{start}{}", names.join(separator)))
        .prop_filter("a lone dash is a pipe", |path| path != "-")
}

/// A place in cloud storage as it is written, with what it is read as.
fn in_a_store() -> impl Strategy<Value = (String, Location)> {
    let scheme = prop_oneof![
        Just("s3"),
        Just("gs"),
        Just("az"),
        Just("gdrive"),
        Just("dropbox"),
        Just("onedrive"),
        Just("webdav")
    ];
    // Names that are not `.` or `..`, and hold no slash.
    let name = "[a-zA-Z0-9 _+=,-][a-zA-Z0-9 ._+=,-]{0,8}";
    let written = (
        scheme,
        "[a-z0-9][a-z0-9._-]{0,12}",
        vec(name, 0..4),
        any::<bool>(),
    );
    written.prop_map(|(scheme, bucket, names, as_folder)| {
        let path = names.join("/");
        let bucket = if matches!(scheme, "s3" | "gs" | "az") {
            bucket
        } else {
            String::new()
        };
        let place = Cloud {
            scheme: scheme.to_owned(),
            bucket,
            // All of a bucket is a folder, however it is written.
            folder: as_folder || path.is_empty(),
            path,
        };
        (place.to_string(), Location::Cloud(place))
    })
}

/// An encrypted folder of each kind there can be, with and without
/// something in it.
fn encrypted() -> impl Strategy<Value = (String, Location)> {
    let folder = prop_oneof![
        remote().prop_map(|(_, place)| place),
        path().prop_map(Location::Local),
        in_a_store().prop_map(|(_, place)| place),
    ];
    let folder = folder.prop_filter("a `//` ends the folder", |place| {
        let text = place.to_string();
        let start = text.find("://").map_or(0, |at| at + "://".len());
        !text[start..].contains("//") && !text.ends_with('/') && !text.starts_with("~/")
    });
    let name = "[a-zA-Z0-9 _+=,-][a-zA-Z0-9 ._+=,-]{0,8}";
    (folder, vec(name, 0..4), any::<bool>()).prop_map(|(root, names, as_folder)| {
        let place = Location::Crypt(Crypt {
            root: Box::new(root),
            path: names.join("/"),
            folder: as_folder || names.is_empty(),
        });
        (place.to_string(), place)
    })
}

/// A `file:` URL, with the path it holds.
fn file_url() -> impl Strategy<Value = (String, String)> {
    let authority = prop_oneof![Just("//"), Just("//localhost"), Just("")];
    (authority, vec("[^/:\\x00]{1,6}", 1..4)).prop_map(|(authority, names)| {
        let path = format!("/{}", names.join("/"));
        let mut url = format!("file:{authority}");
        for byte in path.bytes() {
            if byte.is_ascii_alphanumeric() || b"/._~-".contains(&byte) {
                url.push(char::from(byte));
            } else {
                write!(url, "%{byte:02X}").unwrap();
            }
        }
        (url, path)
    })
}

/// A web address, with the text it is kept as.
fn web_address() -> impl Strategy<Value = (String, String)> {
    let scheme = prop_oneof![Just("http"), Just("https"), Just("HTTP"), Just("Https")];
    let port = prop_oneof![
        Just(String::new()),
        any::<u16>().prop_map(|p| format!(":{p}"))
    ];
    let rest = prop_oneof![Just(String::new()), "[/?#][!-~]{0,24}"];
    (scheme, host(), port, rest).prop_map(|(scheme, host, port, rest)| {
        let after = format!("://{host}{port}{rest}");
        (
            format!("{scheme}{after}"),
            format!("{}{after}", scheme.to_ascii_lowercase()),
        )
    })
}

/// A place on a machine reached by SSH, in both forms it is written in:
/// `host:path`, and `ssh://host:port/path`.
fn remote() -> impl Strategy<Value = (String, Location)> {
    let user = proptest::option::of("[a-z][a-z0-9_.-]{0,6}");
    // No name mux reads as a scheme, and more than the one letter of a
    // Windows drive.
    let named = "[a-z][a-z0-9-]{1,10}(\\.[a-z]{2,4})?".prop_filter(
        "a scheme mux has a meaning for",
        |host| {
            Location::parse(&format!("{host}://x"), &[])
                .unwrap_err()
                .to_string()
                .contains("not a kind of place")
        },
    );
    // A name, or an address in brackets, which has colons of its own.
    let host = prop_oneof![
        3 => named,
        1 => "\\[[0-9a-f]{1,4}(:[0-9a-f]{0,4}){1,4}\\]",
    ];
    let host = (user, host).prop_map(|(user, host)| match user {
        Some(user) => format!("{user}@{host}"),
        None => host,
    });
    // Include literal tilde components under both the root and home.
    let path = prop_oneof![
        Just(String::new()),
        Just("/~".to_owned()),
        "/~/[^\\x00]{0,16}",
        "/[^\\x00/][^\\x00]{0,16}",
        "[^\\x00/~][^\\x00]{0,16}",
        "~[^\\x00]{0,8}",
    ];
    let port = proptest::option::of(any::<u16>());
    (host, path, port, any::<bool>()).prop_map(|(host, path, port, url)| {
        let place = Remote {
            host: host.clone(),
            port,
            path: path.clone(),
        };
        let text = match (port, url) {
            // What begins with the sign for the home folder is written
            // after it, or the sign would be taken for the folder.
            (None, false) if path.starts_with('~') => format!("{host}:~/{path}"),
            (None, false) => format!("{host}:{path}"),
            (port, _) => {
                let port = port.map_or(String::new(), |port| format!(":{port}"));
                // Only an unmarked absolute path can follow the host as is.
                let marker = path == "/~" || path.starts_with("/~/");
                let path = if marker || (!path.is_empty() && !path.starts_with('/')) {
                    format!("/~/{path}")
                } else {
                    path
                };
                format!("ssh://{host}{port}{path}")
            }
        };
        (text, Location::Remote(place))
    })
}

/// Every written form a location has, with the place it names.
fn written() -> impl Strategy<Value = (String, Location)> {
    prop_oneof![
        remote(),
        path().prop_map(|path| (path.clone(), Location::Local(path))),
        file_url().prop_map(|(url, path)| (url, Location::Local(path))),
        web_address().prop_map(|(url, kept)| (url, Location::Web(kept))),
        ticket().prop_map(|ticket| (ticket.to_string(), Location::Ticket(ticket))),
        in_a_store(),
        encrypted(),
        "hf://(datasets/|spaces/)?owner/repo(@[a-z0-9]{1,6})?/[a-z]{1,7}".prop_map(|s| {
            let hub = parse(&s).unwrap();
            (s, hub)
        }),
        "oci://([a-z]{1,5}\\.io/|localhost:[1-9][0-9]{0,3}/)?[a-z]{1,5}(/[a-z]{1,5}){0,2}:[A-Za-z0-9_]{1,5}(/[a-z]{1,7}/?)?(\\?platform=linux/(amd64|arm64/v8))?".prop_map(|s| {
            let image = parse(&s).unwrap();
            (s, image)
        }),
        Just(("peer:".to_owned(), Location::Serve)),
        Just(("-".to_owned(), Location::Pipe)),
    ]
}

/// Text that starts like a location of some kind and then goes wrong.
fn near_location() -> impl Strategy<Value = String> {
    let start = prop_oneof![
        Just("file:"),
        Just("file://"),
        Just("https://"),
        Just("hf://"),
        Just("oci://"),
        Just("oci://ghcr.io/org/app"),
        Just("http:"),
        Just("mux://"),
        Just("peer:"),
        Just("s3://"),
        Just("crypt:"),
        Just("crypt:s3://"),
        Just("crypt:host:"),
        Just("crypt:file://"),
        Just("C:"),
        Just("host:"),
        Just("user@host:"),
        Just("ssh://"),
        Just("ssh://host:"),
        Just(""),
    ];
    (start, "[ -~%é\\x00]{0,60}").prop_map(|(start, tail)| format!("{start}{tail}"))
}

/// The scheme of the protocol that `place` belongs to.
fn scheme(place: &Location) -> &str {
    match place {
        Location::Local(_) | Location::Pipe => "file",
        Location::Web(url) if url.starts_with("https:") => "https",
        Location::Web(_) => "http",
        Location::Hub(_) => "hf",
        Location::Image(_) => "oci",
        Location::Ticket(_) => "mux",
        Location::Remote(_) => "ssh",
        Location::Cloud(place) => &place.scheme,
        Location::Serve => "peer",
        Location::Crypt(_) => "crypt",
    }
}

proptest! {
    #[test]
    fn a_ticket_survives_printing_and_parsing(ticket in ticket()) {
        let text = ticket.to_string();
        prop_assert_eq!(text.parse::<Ticket>().unwrap(), ticket);
    }

    #[test]
    fn parsing_a_ticket_never_panics(text in ".{0,200}") {
        if let Ok(ticket) = text.parse::<Ticket>() {
            // Anything accepted prints to something that parses to the same
            // ticket: nothing is silently dropped or reinterpreted.
            prop_assert_eq!(ticket.to_string().parse::<Ticket>().unwrap(), ticket);
        }
    }

    #[test]
    fn parsing_a_near_ticket_never_panics(artifact in hash(), tail in "[ -~]{0,120}") {
        // With a secret and without: most of what a ticket can hold is
        // read only once it has one.
        let secret = format!("?secret={}", "5e".repeat(16));
        for start in ["", secret.as_str()] {
            let text = format!("mux://{artifact}{start}{tail}");
            if let Ok(ticket) = text.parse::<Ticket>() {
                prop_assert_eq!(ticket.artifact, artifact);
                prop_assert_eq!(ticket.to_string().parse::<Ticket>().unwrap(), ticket);
            }
        }
    }

    #[test]
    fn every_written_form_names_its_place_and_prints_back((text, place) in written()) {
        prop_assert_eq!(parse(&text), Ok(place.clone()), "{:?}", text);
        prop_assert_eq!(parse(&place.to_string()), Ok(place));
    }

    /// Whatever is typed, the answer is a place that prints back to itself
    /// or a sentence that says what is wrong.
    #[test]
    fn reading_a_location_never_panics(text in prop_oneof![".{0,120}", near_location()]) {
        match parse(&text) {
            Ok(place) => prop_assert_eq!(parse(&place.to_string()), Ok(place)),
            Err(error) => prop_assert!(error.to_string().len() > 20, "{}", error),
        }
    }

    /// A build is refused nothing it lists and granted nothing it lacks.
    #[test]
    fn a_build_reads_only_what_it_lists((text, _) in written(), keep in vec(any::<bool>(), EVERY.len())) {
        let listed: Vec<Protocol> = EVERY.iter().zip(&keep).filter(|(_, keep)| **keep).map(|(p, _)| *p).collect();
        let place = parse(&text).unwrap();
        // An encrypted folder is in a place of some other kind.
        let within = match &place {
            Location::Crypt(place) => scheme(&place.root),
            _ => scheme(&place),
        };
        let has = |scheme| listed.iter().any(|protocol| protocol.scheme == scheme);
        prop_assert_eq!(Location::parse(&text, &listed).is_ok(), has(scheme(&place)) && has(within));
    }
}
