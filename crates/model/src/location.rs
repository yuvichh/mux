//! Naming a place: a path, a web address, a ticket or another machine.
//!
//! Every command takes the places it works on in one written form, and this
//! module is the one reader of that form. It decides what kind of place a
//! text names and nothing more. Whether the place exists is for the code
//! that opens it.

use crate::artifact::is_safe_component;
use crate::error::{Error, Result};
use crate::hex;
use crate::ticket::Ticket;
use alloc::borrow::ToOwned;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

mod hub;
mod image;
pub use hub::Hub;
pub use image::Image;

/// A kind of place a build of mux can use, selected by a location's scheme.
///
/// Each backend declares the protocols it provides. A build's list is that
/// of the backends compiled into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Protocol {
    /// The scheme that selects it, as in `https://…`.
    pub scheme: &'static str,
    /// Whether data can be read from such a place.
    pub reads: bool,
    /// Whether data can be written to such a place.
    pub writes: bool,
    /// What kind of place it is, in a few words.
    pub about: &'static str,
}

/// Every scheme mux has a meaning for, with the kind of place it names and
/// the feature a build needs for it. A scheme with no feature is always
/// there, or is reserved for a place mux cannot use yet.
const KNOWN: &[(&str, &str, Option<&str>)] = &[
    ("file", "local files", None),
    ("http", "web addresses", Some("web")),
    ("https", "web addresses", Some("web")),
    ("mux", "tickets", None),
    ("peer", "serving to other machines", None),
    ("ssh", "machines reached by SSH", Some("ssh")),
    ("sftp", "machines reached by SSH", Some("ssh")),
    ("s3", "cloud storage", Some("cloud")),
    ("gs", "cloud storage", Some("cloud")),
    ("az", "cloud storage", Some("cloud")),
    ("gdrive", "cloud storage", Some("cloud")),
    ("dropbox", "cloud storage", Some("cloud")),
    ("onedrive", "cloud storage", Some("cloud")),
    ("webdav", "cloud storage", Some("cloud")),
    ("hf", "Hugging Face repositories", Some("web")),
    ("oci", "container registries", Some("web")),
    ("magnet", "torrents", None),
    (CRYPT, "encrypted folders", None),
];

/// The scheme of an encrypted folder.
const CRYPT: &str = "crypt";

/// A place data can come from or go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// Standard input as a copy source, standard output as a destination.
    Pipe,
    /// A file or folder on this machine, as the operating system names it.
    Local(String),
    /// A web address, starting with `http://` or `https://`.
    Web(String),
    /// A file, directory or repository snapshot on the Hugging Face Hub.
    Hub(Hub),
    /// An image or an artifact in a container registry.
    Image(Image),
    /// Content held by other machines.
    Ticket(Ticket),
    /// A file or folder on a machine reached by SSH.
    Remote(Remote),
    /// An object or a folder of them in cloud storage.
    Cloud(Cloud),
    /// This machine, serving what it is given to other machines.
    Serve,
    /// A file or a folder in an encrypted folder.
    Crypt(Crypt),
}

/// A place in an encrypted folder: `crypt:FOLDER`, or `crypt:FOLDER//path`
/// for something in it. The folder may be on this machine, on one reached by
/// SSH or in cloud storage. What it is called is not encrypted, and
/// everything in it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crypt {
    /// The encrypted folder: a [`Location::Local`], [`Location::Remote`] or
    /// [`Location::Cloud`].
    pub root: Box<Location>,
    /// The path in it, by the names that are encrypted there, with `/`
    /// between them and none at either end. Empty for all of it.
    pub path: String,
    /// Whether it is written as a folder: with a `/` at its end, or with no
    /// path at all.
    pub folder: bool,
}

impl Crypt {
    /// Reads what follows `crypt:`.
    fn parse(rest: &str, protocols: &[Protocol]) -> Result<Self> {
        let (root, inside) = in_and_out(rest);
        if root.is_empty() {
            return Err(invalid(format!(
                "`crypt:` is followed by the folder that is encrypted. {CRYPT_SHAPE}"
            )));
        }
        let inner = scheme_of(root).map(|(scheme, _)| scheme.to_ascii_lowercase());
        if inner.as_deref() == Some(CRYPT) {
            return Err(invalid(
                "a folder is encrypted once. Write `crypt:` one time only.",
            ));
        }
        let mut root = Location::parse(root, protocols)?;
        if !matches!(
            root,
            Location::Local(_) | Location::Remote(_) | Location::Cloud(_)
        ) {
            return Err(invalid(format!(
                "`crypt:` is for a folder on this machine, on one reached by SSH or in cloud storage, and {} is none of these. {CRYPT_SHAPE}",
                root.in_a_message()
            )));
        }
        if let Location::Local(path) = &root
            && (path == "~" || path.starts_with("~/"))
        {
            return Err(invalid(format!(
                "a shell puts the home folder in place of `~` at the start of a word only, and {path:?} is a folder named `~`. Write `crypt:$HOME/…`, or `crypt:./~/…` if that is its name."
            )));
        }
        if let Location::Local(path) | Location::Remote(Remote { path, .. }) = &root
            && path.ends_with('/')
            && matches!(path.trim_end_matches('/').as_bytes(), [] | [_, b':'])
        {
            return Err(invalid(format!(
                "{root} is a whole disk. Name a folder on it. {CRYPT_SHAPE}"
            )));
        }
        // It is a folder, with a `/` at its end and without one.
        match &mut root {
            Location::Local(path) | Location::Remote(Remote { path, .. }) => {
                path.truncate(path.trim_end_matches('/').len());
            }
            Location::Cloud(place) => place.folder = place.path.is_empty(),
            _ => {}
        }
        // Without it, the name of a folder can read as something else, and
        // is then marked as a path.
        let root = Location::parse(&root.to_string(), protocols)?;
        // Escapes in a URL can stand for a `//` that is not in the text.
        if in_and_out(&root.to_string()).1.is_some() {
            return Err(invalid(format!(
                "the path of an encrypted folder has no `//` in it, and {root} has one."
            )));
        }
        let inside = inside.unwrap_or_default();
        let path = inside.strip_suffix('/').unwrap_or(inside);
        if let Some(name) = path.split('/').find(|name| !is_safe_component(name))
            && !path.is_empty()
        {
            return Err(invalid(format!(
                "{name:?} is not a name a file or a folder can have. {CRYPT_SHAPE}"
            )));
        }
        Ok(Self {
            root: Box::new(root),
            path: path.to_owned(),
            folder: path.len() < inside.len() || path.is_empty(),
        })
    }

    /// The place where what is stored under `path` is. The names in `path`
    /// are the encrypted ones.
    pub fn stored_at(&self, path: &str) -> Location {
        let folder = self.folder || path.is_empty();
        let end = if folder && !path.is_empty() { "/" } else { "" };
        // What the path of the folder ends with, for something to follow.
        let joined = |root: &str| {
            let between = if root.is_empty() || root.ends_with('/') {
                ""
            } else {
                "/"
            };
            format!("{root}{between}{path}{end}")
        };
        match &*self.root {
            Location::Local(root) => Location::Local(joined(root)),
            Location::Remote(root) => Location::Remote(Remote {
                path: joined(&root.path),
                ..root.clone()
            }),
            Location::Cloud(root) => Location::Cloud(Cloud {
                path: joined(&root.path).trim_end_matches('/').to_owned(),
                folder,
                ..root.clone()
            }),
            other => other.clone(),
        }
    }
}

const CRYPT_SHAPE: &str = "An encrypted folder is written `crypt:` and then where it is, as in `crypt:s3://bucket/backup`, and what is in it after `//`, as in `crypt:s3://bucket/backup//2026/beach.jpg`.";

/// Splits what a URL begins with, up to its `//`, from the rest of `text`.
/// Nothing is split from what is not a URL.
fn start_of_a_url(text: &str) -> (&str, &str) {
    let start = scheme_of(text)
        .filter(|(scheme, after)| {
            let scheme = scheme.to_ascii_lowercase();
            after.starts_with("//") && KNOWN.iter().any(|(known, _, _)| *known == scheme)
        })
        .map_or(0, |(scheme, _)| scheme.len() + "://".len());
    text.split_at(start)
}

/// Splits what follows `crypt:` at the first `//` that is not the one of a
/// URL: into the encrypted folder, and the path in it, if there is a `//`.
fn in_and_out(text: &str) -> (&str, Option<&str>) {
    let (start, rest) = start_of_a_url(text);
    match rest.split_once("//") {
        Some((folder, inside)) => (&text[..start.len() + folder.len()], Some(inside)),
        None => (text, None),
    }
}

impl fmt::Display for Crypt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let root = self.root.to_string();
        if self.path.is_empty() {
            return write!(f, "{CRYPT}:{root}");
        }
        // A `/` at the end of the folder would be one more than the two.
        let (start, rest) = start_of_a_url(&root);
        write!(
            f,
            "{CRYPT}:{start}{}//{}",
            rest.trim_end_matches('/'),
            self.path
        )?;
        if self.folder {
            f.write_str("/")
        } else {
            Ok(())
        }
    }
}

/// A place in cloud storage: `s3://bucket/path`, `gs://bucket/path`,
/// `az://container/path`, or in a drive: `gdrive://path`, `dropbox://path`,
/// `onedrive://path` or `webdav://path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cloud {
    /// Which kind of store, in small letters: `s3`, `gs`, `az`, `gdrive`,
    /// `dropbox`, `onedrive`, `webdav`.
    pub scheme: String,
    /// The bucket, or what the store calls one. Empty for a store that has
    /// none: a drive is one tree.
    pub bucket: String,
    /// The path there, with `/` between names and none at either end.
    /// Empty for everything the bucket or the drive holds.
    pub path: String,
    /// Whether it is written as a folder: with a `/` at its end, or with
    /// no path at all. What is copied to a folder goes inside it, and a
    /// folder is never one object.
    pub folder: bool,
}

/// A file or folder on another machine, named as `scp` and `rsync` name
/// one: `host:path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    /// The machine, as `ssh` is to be told it: a name, an address or a host
    /// of the user's SSH configuration, with `user@` before it if a user
    /// was given.
    pub host: String,
    /// The port, if one was given. Only `ssh://host:port/path` can say it.
    pub port: Option<u16>,
    /// The path there. One that does not begin with `/` is read from the
    /// home folder, and an empty one is the home folder.
    pub path: String,
}

impl Location {
    /// Reads a location as a person types it.
    ///
    /// `protocols` lists what this build can use. A location of any other
    /// kind is refused, even when its text is well formed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidLocation`] with a sentence that says what to
    /// type instead, or [`Error::InvalidTicket`] for a ticket that cannot be
    /// read.
    pub fn parse(text: &str, protocols: &[Protocol]) -> Result<Self> {
        if text.is_empty() {
            return Err(invalid(
                "a location is empty. Write a path, a web address or a ticket.",
            ));
        }
        if text == "-" {
            require("file", text, protocols)?;
            return Ok(Self::Pipe);
        }
        if let Some(remote) = remote_of(text) {
            // It may have been meant as a file with a colon in its name.
            require("ssh", text, protocols).map_err(|refused| {
                invalid(format!(
                    "{refused} If {text:?} is a file, write `./{text}`."
                ))
            })?;
            return Ok(Self::Remote(remote));
        }
        let Some((scheme, rest)) = scheme_of(text) else {
            require("file", text, protocols)?;
            return local(text);
        };
        let scheme = scheme.to_ascii_lowercase();
        // `sftp:` is one more way to write `ssh:`.
        let protocol = if scheme == "sftp" { "ssh" } else { &scheme };
        require(protocol, text, protocols)?;
        match scheme.as_str() {
            "file" => local(&file_url_path(rest)?),
            "http" | "https" => web(&scheme, rest),
            "hf" => Hub::parse(rest).map(Self::Hub),
            "oci" => Image::parse(rest).map(Self::Image),
            "ssh" | "sftp" => Ok(Self::Remote(remote_url(&scheme, rest)?)),
            "s3" | "gs" | "az" | "gdrive" | "dropbox" | "onedrive" | "webdav" => {
                Ok(Self::Cloud(cloud(&scheme, rest)?))
            }
            "mux" => Ok(Self::Ticket(format!("mux:{rest}").parse()?)),
            CRYPT => Crypt::parse(rest, protocols).map(Self::Crypt),
            "peer" if rest.is_empty() => Ok(Self::Serve),
            "peer" => Err(invalid(format!(
                "`peer:` means this machine and takes nothing after the colon, but {text:?} has more. Write `peer:`."
            ))),
            _ => Err(invalid(format!(
                "this build lists `{scheme}:`, but mux has no rule for reading such a location."
            ))),
        }
    }
}

impl Location {
    /// The place as a message names it: as it is written, but for a ticket
    /// only as far as the id of what it names. What follows the id holds
    /// the ticket's secret, and a message is read by more people than a
    /// ticket is meant for.
    pub fn in_a_message(&self) -> String {
        match self {
            Self::Ticket(ticket) => format!("mux://{}", ticket.artifact),
            other => format!("{other}"),
        }
    }
}

impl fmt::Display for Location {
    /// Prints text that [`Location::parse`] reads back as the same place.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // A path that would read as something else is marked as a path.
            Self::Local(path)
                if path == "-" || scheme_of(path).is_some() || remote_of(path).is_some() =>
            {
                write!(f, "./{path}")
            }
            Self::Local(text) | Self::Web(text) => f.write_str(text),
            Self::Hub(hub) => hub.fmt(f),
            Self::Image(image) => image.fmt(f),
            Self::Ticket(ticket) => ticket.fmt(f),
            Self::Remote(remote) => remote.fmt(f),
            Self::Cloud(place) => place.fmt(f),
            Self::Serve => f.write_str("peer:"),
            Self::Crypt(place) => place.fmt(f),
            Self::Pipe => f.write_str("-"),
        }
    }
}

impl fmt::Display for Cloud {
    /// Prints the place as it is written: the bucket, if the store has
    /// buckets, and then the path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme, self.bucket)?;
        if !self.bucket.is_empty() && !self.path.is_empty() {
            f.write_str("/")?;
        }
        f.write_str(&self.path)?;
        if self.folder && !self.path.is_empty() {
            f.write_str("/")?;
        }
        Ok(())
    }
}

impl fmt::Display for Remote {
    /// Prints `host:path` where that reads back as the same place, and
    /// `ssh://host:port/path` where it would not: with a port, or a host
    /// or a path that the short form would take for something else.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let short = format!("{}:{}", self.host, self.path);
        if self.port.is_none() && remote_of(&short).as_ref() == Some(self) {
            return f.write_str(&short);
        }
        write!(f, "ssh://{}", self.host)?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        match self.path.as_str() {
            "" => Ok(()),
            // A literal /~ or /~/... needs the marker too. Otherwise
            // reading the URL would discard the first path component.
            path if path.starts_with('/') && url_home(path).is_none() => f.write_str(path),
            path => write!(f, "/~/{path}"),
        }
    }
}

/// Reads `[user@]host:path`, the way `scp` and `rsync` name a place on
/// another machine. It is one if a colon comes before any slash, and what
/// is before the colon can be a host: more than one character, since one
/// letter and a colon is a Windows drive, and not the name of a scheme mux
/// has a meaning for, as in `file:` or `peer:`.
fn remote_of(text: &str) -> Option<Remote> {
    // The host begins after `user@`, if a user is named.
    let host_at = match text.find('@') {
        Some(at) if !text[..at].contains([':', '/', '[']) => at + 1,
        _ => 0,
    };
    let colon = match text[host_at..].strip_prefix('[') {
        // An IPv6 address is in brackets and has colons of its own.
        Some(v6) => host_at + v6.find(']')? + 2,
        None => host_at + text[host_at..].find(':')?,
    };
    let (host, after) = text.split_at(colon);
    let path = after.strip_prefix(':')?;
    // One letter and a colon is a Windows drive, unless a user is named.
    let drive = host.len() < 2 && !host.contains('@');
    if drive || !is_host(host) || path.starts_with("//") || path.contains('\0') {
        return None;
    }
    let lower = host.to_ascii_lowercase();
    if KNOWN.iter().any(|(scheme, _, _)| *scheme == lower) {
        return None;
    }
    Some(Remote {
        host: host.to_owned(),
        port: None,
        path: from_home(path).unwrap_or(path).to_owned(),
    })
}

/// Whether `text` can be `[user@]host` for `ssh`: a name or an address, or
/// an IPv6 address in brackets. It does not begin with a dash, which `ssh`
/// would read as an option.
fn is_host(text: &str) -> bool {
    let (user, host) = match text.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, text),
    };
    let named = |part: &str, more: &[char]| {
        !part.is_empty()
            && !part.starts_with('-')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || more.contains(&c))
    };
    let host_is = match host.strip_prefix('[').and_then(|v6| v6.strip_suffix(']')) {
        Some(v6) => named(v6, &[':', '.', '%']),
        None => named(host, &['.', '-', '_']),
    };
    host_is && user.is_none_or(|user| named(user, &['.', '-', '_', '+']))
}

/// The part after an explicit home marker. A name like `~user` is literal.
fn from_home(path: &str) -> Option<&str> {
    match path {
        "~" => Some(""),
        _ => path.strip_prefix("~/"),
    }
}

/// In a URL the marker follows the first slash after the host.
fn url_home(path: &str) -> Option<&str> {
    from_home(path.strip_prefix('/')?)
}

/// Reads what follows `ssh:` in `ssh://[user@]host[:port][/path]`. The
/// path starts at the root, and `/~/path` at the home folder.
fn remote_url(scheme: &str, rest: &str) -> Result<Remote> {
    let shape = format!(
        "A machine reached by SSH is written `host:path`, or `{scheme}://host/path` to give a port as well."
    );
    let Some(after) = rest.strip_prefix("//") else {
        return Err(invalid(format!("`{scheme}:` is followed by `//`. {shape}")));
    };
    let (authority, path) = after.split_at(after.find('/').unwrap_or(after.len()));
    let Some((host, port)) = host_and_port(authority).filter(|(host, _)| is_host(host)) else {
        return Err(invalid(format!(
            "{authority:?} is not a host, or a host and a port number. {shape}"
        )));
    };
    let port = match port {
        Some(port) => Some(
            port.parse::<u16>()
                .map_err(|_| invalid(format!("{port:?} is not a port number. {shape}")))?,
        ),
        None => None,
    };
    if path.contains('\0') {
        return Err(invalid("a path cannot contain a NUL character. Remove it."));
    }
    Ok(Remote {
        host: host.to_owned(),
        port,
        path: url_home(path).unwrap_or(path).to_owned(),
    })
}

/// Splits a scheme from what follows its colon. A scheme is a letter, then
/// letters, digits, `+`, `-` or `.`, and at least two characters in all:
/// one letter and a colon is a Windows drive, as in `C:\data`.
fn scheme_of(text: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = text.split_once(':')?;
    let named = scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    named.then_some((scheme, rest))
}

/// Refuses a scheme this build has no protocol for, saying whether mux
/// knows the scheme at all and what the build can use.
fn require(scheme: &str, text: &str, protocols: &[Protocol]) -> Result<()> {
    if protocols.iter().any(|protocol| protocol.scheme == scheme) {
        return Ok(());
    }
    let usable = protocols
        .iter()
        .map(|protocol| protocol.scheme)
        .collect::<Vec<_>>()
        .join(", ");
    Err(match KNOWN.iter().find(|(known, _, _)| *known == scheme) {
        Some((_, place, Some(feature))) => invalid(format!(
            "this build of mux cannot use `{scheme}:` locations ({place}): it was built without the `{feature}` feature. It can use: {usable}."
        )),
        Some((_, place, None)) => invalid(format!(
            "this build of mux cannot use `{scheme}:` locations ({place}). It can use: {usable}."
        )),
        None => invalid(format!(
            "`{scheme}:` is not a kind of place mux knows. This build can use: {usable}. If {text:?} is a file, write `./{text}`."
        )),
    })
}

fn local(path: &str) -> Result<Location> {
    if path.contains('\0') {
        return Err(invalid("a path cannot contain a NUL character. Remove it."));
    }
    Ok(Location::Local(path.to_owned()))
}

/// The path a `file:` URL names: an empty or `localhost` authority is
/// dropped and percent escapes are decoded.
fn file_url_path(rest: &str) -> Result<String> {
    const SHAPE: &str = "A file URL is written `file:///folder/name`. The path itself works too.";
    let path = match rest.strip_prefix("//") {
        Some(after) => {
            let (host, path) = after.split_at(after.find('/').unwrap_or(after.len()));
            if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
                return Err(invalid(format!(
                    "a file URL cannot name another machine, and this one names {host:?}. Give the path as this machine sees it."
                )));
            }
            path
        }
        None => rest,
    };
    if !path.starts_with('/') {
        return Err(invalid(format!(
            "a file URL holds a path that starts at the root. {SHAPE}"
        )));
    }
    if path.contains(['?', '#']) {
        return Err(invalid(
            "a file URL cannot have `?` or `#` in it. Write %3F or %23 for one in a name, or give the path itself.",
        ));
    }
    let mut decoded = percent_decode(path).ok_or_else(|| {
        invalid(format!(
            "a `%` in a file URL is followed by two hex digits, and the result must be text. {SHAPE}"
        ))
    })?;
    // `/C:/data` is how a URL writes the Windows path `C:/data`.
    let drive = matches!(
        decoded.as_bytes(),
        [b'/', letter, b':', after @ ..]
            if letter.is_ascii_alphabetic() && matches!(after.first(), None | Some(b'/' | b'\\'))
    );
    Ok(if drive { decoded.split_off(1) } else { decoded })
}

/// Replaces each `%XX` with the byte it stands for. `None` if an escape is
/// cut short or not hex, or if the bytes are not UTF-8.
pub fn percent_decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('%') {
        let (plain, escaped) = rest.split_at(at);
        out.extend_from_slice(plain.as_bytes());
        out.extend(hex::decode(escaped.get(1..3)?)?);
        rest = escaped.get(3..)?;
    }
    out.extend_from_slice(rest.as_bytes());
    String::from_utf8(out).ok()
}

/// Reads a web address by itself, as [`Location::parse`] reads one, and
/// gives it as a [`Location::Web`] holds it.
///
/// # Errors
///
/// Returns [`Error::InvalidLocation`] if it is not one.
pub(crate) fn web_address(text: &str) -> Result<String> {
    let read = scheme_of(text).map(|(scheme, rest)| (scheme.to_ascii_lowercase(), rest));
    match read {
        Some((scheme, rest)) if matches!(scheme.as_str(), "http" | "https") => {
            match web(&scheme, rest)? {
                Location::Web(address) => Ok(address),
                _ => Err(invalid(format!("{text:?} is not a web address."))),
            }
        }
        _ => Err(invalid(format!(
            "{text:?} is not a web address: one begins `https://` or `http://`."
        ))),
    }
}

/// Checks the parts of a web address that decide where a request goes: it
/// has a host, an optional numeric port and no credentials. The client that
/// fetches it reads the rest.
/// A place in cloud storage, from what follows its scheme.
fn cloud(scheme: &str, rest: &str) -> Result<Cloud> {
    // A drive is one tree, and has no bucket to name.
    let has_buckets = matches!(scheme, "s3" | "gs" | "az");
    let shape = if has_buckets {
        format!("A place in cloud storage is written `{scheme}://bucket/path`.")
    } else {
        format!("A place in a drive is written `{scheme}://folder/file`.")
    };
    let Some(after) = rest.strip_prefix("//") else {
        return Err(invalid(format!("`{scheme}:` is followed by `//`. {shape}")));
    };
    if let Some(odd) = after.chars().find(|c| c.is_control()) {
        return Err(invalid(format!(
            "a place in cloud storage cannot contain {odd:?}. {shape}"
        )));
    }
    let (bucket, path) = if has_buckets {
        after.split_once('/').unwrap_or((after, ""))
    } else {
        ("", after)
    };
    let named = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
    if has_buckets && (bucket.is_empty() || bucket.len() > 255 || !bucket.chars().all(named)) {
        return Err(invalid(format!(
            "{bucket:?} is not the name of a bucket. {shape}"
        )));
    }
    // A slash at the end says that the place is a folder, as all of a
    // bucket is. One at the start says nothing. Between two names there
    // is one, and a name is not `.` or `..`: a store would take those for
    // names, and a folder on a disk could not.
    let folder = path.is_empty() || path.ends_with('/');
    let path = path.trim_matches('/');
    if let Some(odd) = path
        .split('/')
        .find(|name| !path.is_empty() && matches!(*name, "" | "." | ".."))
    {
        return Err(invalid(format!(
            "the path {path:?} has {odd:?} where a name belongs. {shape}"
        )));
    }
    Ok(Cloud {
        scheme: scheme.to_owned(),
        bucket: bucket.to_owned(),
        path: path.to_owned(),
        folder,
    })
}

fn web(scheme: &str, rest: &str) -> Result<Location> {
    let shape = format!("A web address is written `{scheme}://host/path`.");
    let Some(after) = rest.strip_prefix("//") else {
        return Err(invalid(format!("`{scheme}:` is followed by `//`. {shape}")));
    };
    if let Some(odd) = rest.chars().find(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid(format!(
            "a web address cannot contain {odd:?}. Write it percent-encoded, as in %20 for a space."
        )));
    }
    let authority = after.split(['/', '?', '#']).next().unwrap_or(after);
    if authority.contains('@') {
        return Err(invalid(
            "mux does not take a user name or password inside a web address. Remove everything up to the `@`.",
        ));
    }
    match host_and_port(authority) {
        Some((host, port))
            if !matches!(host, "" | "[]")
                && port.is_none_or(|port| port.parse::<u16>().is_ok()) =>
        {
            Ok(Location::Web(format!("{scheme}:{rest}")))
        }
        _ => Err(invalid(format!(
            "{authority:?} is not a host, or a host and a port number. {shape}"
        ))),
    }
}

/// Splits `[user@]host[:port]`. An IPv6 host is in brackets and has colons
/// of its own, and the brackets come after the user if one is named.
fn host_and_port(authority: &str) -> Option<(&str, Option<&str>)> {
    let host_at = authority.rfind('@').map_or(0, |at| at + 1);
    let host = &authority[host_at..];
    let host_len = host_at
        + match host.strip_prefix('[') {
            Some(v6) => v6.find(']')? + 2,
            None => host.find(':').unwrap_or(host.len()),
        };
    let (host, after) = authority.split_at(host_len);
    match after.strip_prefix(':') {
        Some(port) => Some((host, Some(port))),
        None => after.is_empty().then_some((host, None)),
    }
}

fn invalid(reason: impl Into<String>) -> Error {
    Error::InvalidLocation(reason.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::Hash;

    const FILE: Protocol = Protocol {
        scheme: "file",
        reads: true,
        writes: true,
        about: "a path",
    };
    const WEB: [Protocol; 3] = [
        Protocol {
            scheme: "http",
            reads: true,
            writes: false,
            about: "a web address",
        },
        Protocol {
            scheme: "https",
            reads: true,
            writes: false,
            about: "a web address",
        },
        Protocol {
            scheme: "hf",
            reads: true,
            writes: false,
            about: "a repository",
        },
    ];
    const SSH: Protocol = Protocol {
        scheme: "ssh",
        reads: true,
        writes: false,
        about: "another machine",
    };
    const SWARM: [Protocol; 2] = [
        Protocol {
            scheme: "mux",
            reads: true,
            writes: false,
            about: "a ticket",
        },
        Protocol {
            scheme: "peer",
            reads: false,
            writes: true,
            about: "this machine",
        },
    ];

    const CLOUD: [Protocol; 7] = [
        cloud_protocol("s3"),
        cloud_protocol("gs"),
        cloud_protocol("az"),
        cloud_protocol("gdrive"),
        cloud_protocol("dropbox"),
        cloud_protocol("onedrive"),
        cloud_protocol("webdav"),
    ];

    const fn cloud_protocol(scheme: &'static str) -> Protocol {
        Protocol {
            scheme,
            reads: true,
            writes: false,
            about: "cloud storage",
        }
    }

    const ENCRYPTED: Protocol = Protocol {
        scheme: CRYPT,
        reads: true,
        writes: true,
        about: "an encrypted folder",
    };

    fn every() -> Vec<Protocol> {
        [&[FILE][..], &WEB, &SWARM, &[SSH], &CLOUD, &[ENCRYPTED]].concat()
    }

    /// A place in a store, written as a folder if `path` ends in `/` or
    /// is empty.
    fn in_a_store(scheme: &str, bucket: &str, path: &str) -> Location {
        Location::Cloud(Cloud {
            scheme: scheme.to_owned(),
            bucket: bucket.to_owned(),
            path: path.trim_end_matches('/').to_owned(),
            folder: path.is_empty() || path.ends_with('/'),
        })
    }

    fn remote(host: &str, port: Option<u16>, path: &str) -> Location {
        Location::Remote(Remote {
            host: host.to_owned(),
            port,
            path: path.to_owned(),
        })
    }

    fn parse(text: &str) -> Result<Location> {
        Location::parse(text, &every())
    }

    fn local(text: &str) -> Location {
        Location::Local(text.to_owned())
    }

    /// The sentence a refused location is answered with.
    fn refusal(text: &str) -> String {
        match parse(text) {
            Err(Error::InvalidLocation(reason)) => reason,
            other => panic!("{text:?} gave {other:?}"),
        }
    }

    #[test]
    fn a_text_without_a_scheme_is_a_path() {
        for path in [
            ".",
            "data",
            "./data",
            "../up/data",
            "/srv/data",
            "dir/a:b",
            "~/data",
            " spaced out ",
            "--help",
            "weights.safetensors",
        ] {
            assert_eq!(parse(path).unwrap(), local(path));
        }
    }

    #[test]
    fn a_windows_drive_is_a_path_not_a_scheme() {
        for path in [
            r"C:\data",
            "C:/data",
            "c:data",
            "Z:",
            r"\\server\share\data",
            r"\\?\C:\data",
        ] {
            assert_eq!(parse(path).unwrap(), local(path));
        }
    }

    #[test]
    fn a_file_url_is_the_path_it_holds() {
        for (url, path) in [
            ("file:///srv/data", "/srv/data"),
            ("file://localhost/srv/data", "/srv/data"),
            ("FILE://LocalHost/srv/data", "/srv/data"),
            ("file:/srv/data", "/srv/data"),
            ("file:///", "/"),
            ("file:///a%20b/%E2%82%AC", "/a b/€"),
            ("file:///100%25", "/100%"),
            ("file:///C:/data", "C:/data"),
            ("file:///c:", "c:"),
            (r"file:///C:\data", r"C:\data"),
            ("file:///C:data", "/C:data"),
            ("file:///CD:/data", "/CD:/data"),
        ] {
            assert_eq!(parse(url).unwrap(), local(path), "{url}");
        }
    }

    #[test]
    fn a_file_url_that_is_not_a_local_path_is_refused() {
        for (url, hint) in [
            ("file://server/share", "another machine"),
            ("file:data", "file:///folder/name"),
            ("file://", "file:///folder/name"),
            ("file:///a?b", "%3F"),
            ("file:///a#b", "%23"),
            ("file:///a%2", "two hex digits"),
            ("file:///a%zz", "two hex digits"),
            ("file:///a%ff", "must be text"),
            ("file:///a%00b", "NUL"),
        ] {
            let reason = refusal(url);
            assert!(reason.contains(hint), "{url}: {reason}");
        }
    }

    #[test]
    fn a_web_address_keeps_its_text() {
        for url in [
            "http://example.org",
            "https://example.org/",
            "https://example.org:8443/big.iso?token=1#part",
            "http://10.0.0.5:8080/a/b",
            "http://[::1]:8080/a",
            "https://[2001:db8::1]/a",
            "https://example.org/a%20b/é",
            "https://example.org?download=1",
        ] {
            assert_eq!(parse(url).unwrap(), Location::Web(url.to_owned()));
        }
        assert_eq!(
            parse("HTTPS://Example.org/A").unwrap(),
            Location::Web("https://Example.org/A".to_owned())
        );
    }

    #[test]
    fn a_web_address_that_names_no_host_is_refused() {
        for (url, hint) in [
            ("https:example.org", "followed by `//`"),
            ("https:/example.org", "followed by `//`"),
            ("https://", "is not a host"),
            ("https:///path", "is not a host"),
            ("https://:443/", "is not a host"),
            ("https://[]/", "is not a host"),
            ("https://[::1/", "is not a host"),
            ("https://[::1]x/", "is not a host"),
            ("https://host:port/", "port number"),
            ("https://host:/", "port number"),
            ("https://host:65536/", "port number"),
            ("https://user:secret@host/", "user name or password"),
            ("https://host/a b", "%20"),
            ("https://host/a\tb", "percent-encoded"),
        ] {
            let reason = refusal(url);
            assert!(reason.contains(hint), "{url}: {reason}");
        }
    }

    #[test]
    fn an_encrypted_folder_is_a_folder_and_what_is_in_it() {
        for (text, root, path, folder) in [
            ("crypt:./v", "./v", "", true),
            ("CRYPT:./v//", "./v", "", true),
            ("crypt:./v/", "./v", "", true),
            ("crypt:s3://bucket/v/", "s3://bucket/v", "", true),
            ("crypt:file:/v%2F//a", "/v", "a", false),
            ("crypt:-/", "./-", "", true),
            ("crypt:./v//a/b.txt", "./v", "a/b.txt", false),
            ("crypt:./v//a/", "./v", "a", true),
            ("crypt:/v//a", "/v", "a", false),
            ("crypt:host:v//a", "host:v", "a", false),
            ("crypt:host://a", "host:", "a", false),
            ("crypt:ssh://host:22/v//a", "ssh://host:22/v", "a", false),
            ("crypt:s3://bucket", "s3://bucket", "", true),
            ("crypt:s3://bucket//a", "s3://bucket", "a", false),
            (
                "crypt:s3://bucket/v//a b/c",
                "s3://bucket/v",
                "a b/c",
                false,
            ),
            ("crypt:file:///v//a", "/v", "a", false),
            ("crypt:gdrive://", "gdrive://", "", true),
            ("crypt:gdrive:////a", "gdrive://", "a", false),
        ] {
            let read = parse(text).unwrap();
            assert_eq!(parse(&read.to_string()).unwrap(), read, "{text}");
            let Location::Crypt(place) = read else {
                panic!("{text} is not an encrypted place");
            };
            assert_eq!(*place.root, parse(root).unwrap(), "{text}");
            // A `/` at the end of the folder makes no other place of it.
            if !text.ends_with([':', '/']) && path.is_empty() {
                assert_eq!(
                    parse(&format!("{text}/")).unwrap(),
                    Location::Crypt(place.clone())
                );
            }
            assert_eq!(place.path, path, "{text}");
            assert_eq!(place.folder, folder, "{text}");
        }
    }

    #[test]
    fn what_cannot_be_an_encrypted_folder_is_refused() {
        for (text, hint) in [
            ("crypt:", "followed by the folder"),
            ("crypt:crypt:./v", "one time only"),
            ("crypt://bucket/v", "followed by the folder"),
            ("crypt:https://example.org/v", "none of these"),
            ("crypt:peer:", "none of these"),
            ("crypt:-", "none of these"),
            ("crypt:./v//a//b", "not a name"),
            ("crypt:./v//../a", "not a name"),
            ("crypt:file:///a%2F%2Fb", "no `//` in it"),
            ("crypt:~/v", "crypt:$HOME"),
            ("crypt:/", "a whole disk"),
            ("crypt:C:/", "a whole disk"),
            ("crypt:host:/", "a whole disk"),
        ] {
            let reason = refusal(text);
            assert!(reason.contains(hint), "{text}: {reason}");
        }
    }

    /// A folder that is written with a `/` at its end is the same one once
    /// something in it is named.
    #[test]
    fn what_is_in_an_encrypted_folder_is_written_as_it_is_read() {
        for (folder, inside) in [
            ("crypt:./v/", "crypt:./v//a"),
            ("crypt:host:v/", "crypt:host:v//a"),
            ("crypt:host:", "crypt:host://a"),
            ("crypt:ssh://host:22", "crypt:ssh://host:22//a"),
            ("crypt:s3://bucket/", "crypt:s3://bucket//a"),
            ("crypt:s3://bucket/v/", "crypt:s3://bucket/v//a"),
            ("crypt:gdrive://", "crypt:gdrive:////a"),
        ] {
            let Location::Crypt(place) = parse(folder).unwrap() else {
                panic!("{folder} is not an encrypted place");
            };
            let there = Crypt {
                path: "a".to_owned(),
                folder: false,
                ..place
            };
            assert_eq!(there.to_string(), inside);
            assert!(parse(inside).is_ok(), "{inside}");
        }
    }

    /// Where the encrypted names are, in a place of each kind.
    #[test]
    fn what_is_encrypted_is_in_the_folder() {
        for (text, stored, there) in [
            ("crypt:./v", "", "./v/"),
            ("crypt:./v/", "", "./v/"),
            ("crypt:./v//a", "x", "./v/x"),
            ("crypt:./v//a/", "x", "./v/x/"),
            ("crypt:host:", "", "host:"),
            ("crypt:host://a", "x", "host:x"),
            ("crypt:host:v//a/b", "x/y", "host:v/x/y"),
            ("crypt:ssh://host:22//a", "x", "ssh://host:22/~/x"),
            ("crypt:s3://bucket", "", "s3://bucket/"),
            ("crypt:s3://bucket//a", "x", "s3://bucket/x"),
            ("crypt:s3://bucket/v//a/", "x", "s3://bucket/v/x/"),
        ] {
            let Location::Crypt(place) = parse(text).unwrap() else {
                panic!("{text} is not an encrypted place");
            };
            assert_eq!(place.stored_at(stored), parse(there).unwrap(), "{text}");
        }
    }

    #[test]
    fn a_ticket_and_this_machine_are_places() {
        let id = Hash::of(b"content");
        let secret = "5e".repeat(16);
        let peer = "ab".repeat(32);
        let text = format!("mux://{id}?secret={secret}&peer={peer}@10.0.0.5:4433");
        let Location::Ticket(ticket) = parse(&text).unwrap() else {
            panic!("not a ticket");
        };
        assert_eq!(ticket.artifact, id);
        assert_eq!(ticket.peers.len(), 1);
        assert_eq!(
            parse(&text.replacen("mux", "MUX", 1)).unwrap(),
            Location::Ticket(ticket)
        );

        // A message names the ticket and leaves its secret out.
        let named = parse(&text).unwrap().in_a_message();
        assert_eq!(named, format!("mux://{id}"));
        assert_eq!(parse("./a b").unwrap().in_a_message(), "./a b");

        assert_eq!(parse("peer:").unwrap(), Location::Serve);
        assert_eq!(parse("PEER:").unwrap(), Location::Serve);
        assert!(refusal("peer:4433").contains("Write `peer:`"));
    }

    #[test]
    fn a_bad_ticket_says_what_a_ticket_looks_like() {
        let error = parse("mux://not-an-id").unwrap_err();
        assert!(matches!(error, Error::InvalidTicket(_)), "{error}");
        assert!(error.to_string().contains("64 hex characters"));
    }

    #[test]
    fn a_lone_dash_is_a_pipe_and_an_empty_location_is_refused() {
        assert!(refusal("").contains("Write a path"));
        assert_eq!(parse("-").unwrap(), Location::Pipe);
        assert_eq!(parse("./-").unwrap(), local("./-"));
    }

    #[test]
    fn a_scheme_nobody_knows_lists_what_this_build_can_use() {
        let reason = refusal("ftp://example.org/file");
        assert!(reason.contains("`ftp:` is not a kind of place mux knows"));
        assert!(reason.contains("file, http, https, hf, mux, peer, ssh"));
    }

    #[test]
    fn a_host_and_a_path_name_a_place_on_another_machine() {
        for (text, place) in [
            (
                "server:/var/log/app",
                remote("server", None, "/var/log/app"),
            ),
            ("server:notes.txt", remote("server", None, "notes.txt")),
            // The home folder, and a path written from it.
            ("server:", remote("server", None, "")),
            ("server:~", remote("server", None, "")),
            ("server:~/site", remote("server", None, "site")),
            (
                "deploy@build.example.com:a b/c",
                remote("deploy@build.example.com", None, "a b/c"),
            ),
            ("10.0.0.5:/srv", remote("10.0.0.5", None, "/srv")),
            ("[fd00::1]:/srv", remote("[fd00::1]", None, "/srv")),
            ("me@[fd00::1]:x", remote("me@[fd00::1]", None, "x")),
            // One letter is a host when a user is named with it.
            ("me@c:x", remote("me@c", None, "x")),
            ("ssh://server/var/log", remote("server", None, "/var/log")),
            (
                "ssh://me@server:2222/srv",
                remote("me@server", Some(2222), "/srv"),
            ),
            ("SSH://server", remote("server", None, "")),
            ("ssh://server/~/site", remote("server", None, "site")),
            // An address in brackets has colons of its own, with a user
            // before it or a port after it or both.
            (
                "ssh://[fd00::1]:2222/srv",
                remote("[fd00::1]", Some(2222), "/srv"),
            ),
            (
                "ssh://me@[fd00::1]/srv",
                remote("me@[fd00::1]", None, "/srv"),
            ),
            (
                "ssh://me@[fd00::1]:2222/srv",
                remote("me@[fd00::1]", Some(2222), "/srv"),
            ),
            ("sftp://server/srv", remote("server", None, "/srv")),
            // One letter can be a host here: there is no drive to mistake it for.
            ("ssh://c/srv", remote("c", None, "/srv")),
        ] {
            assert_eq!(parse(text), Ok(place), "{text}");
        }
    }

    /// A place that is read is written in a form that is read as the same
    /// place. The first of these is what the fuzzer found: its path cannot
    /// be written the short way, and the long way did not look for the
    /// host after the user.
    #[test]
    fn a_place_on_another_machine_is_written_as_it_is_read_again() {
        for text in [
            "s@[:]:~/~/~",
            "me@[fd00::1]:~/~",
            "me@[fd00::1]:/srv/site",
            "ssh://me@[fd00::1]:22/~/~/x",
        ] {
            let place = parse(text).unwrap();
            assert!(matches!(place, Location::Remote(_)), "{text}: {place:?}");
            let written = place.to_string();
            assert_eq!(parse(&written), Ok(place), "{text}, written {written}");
        }
    }

    #[test]
    fn a_literal_tilde_at_the_root_is_distinct_from_the_home_folder() {
        for (text, expected) in [
            ("ssh://x/~//~/", remote("x", None, "/~/")),
            ("ssh://file/~//~", remote("file", None, "/~")),
            (
                "sftp://me@host:22/~//~/file",
                remote("me@host", Some(22), "/~/file"),
            ),
            ("server:/~/file", remote("server", None, "/~/file")),
            ("ssh://x/~user", remote("x", None, "/~user")),
            ("ssh://x/~/file", remote("x", None, "file")),
            ("ssh://x/~", remote("x", None, "")),
        ] {
            let place = parse(text).unwrap();
            assert_eq!(place, expected, "{text}");
            let written = place.to_string();
            assert_eq!(parse(&written), Ok(place), "{text}, written {written}");
        }
    }

    #[test]
    fn what_is_not_a_host_and_a_path_stays_a_path() {
        for text in [
            // A slash before the colon: the colon is in a name.
            "./notes:final",
            "logs/2026:11",
            // A Windows drive.
            r"C:\data",
            "C:data",
            // No host is written like these.
            "a b:c",
            "-o:x",
            "user@:x",
            "@host:x",
            "[fd00::1:/srv",
        ] {
            assert_eq!(parse(text), Ok(local(text)), "{text}");
        }
    }

    #[test]
    fn a_place_on_another_machine_that_is_written_wrong_says_how_it_is_written() {
        for text in [
            "ssh:server/x",
            "ssh://",
            "ssh:///srv",
            "ssh://-oProxyCommand=x/srv",
            "ssh://server:port/srv",
            "ssh://server:70000/srv",
            "ssh://a b/srv",
        ] {
            let reason = refusal(text);
            assert!(reason.contains("host:path"), "{text}: {reason}");
        }
    }

    #[test]
    fn a_build_without_ssh_says_what_a_file_with_a_colon_is_written_as() {
        let without = [FILE];
        let Err(Error::InvalidLocation(reason)) = Location::parse("notes:final", &without) else {
            panic!("accepted");
        };
        assert!(reason.contains("without the `ssh` feature"), "{reason}");
        assert!(reason.contains("write `./notes:final`"), "{reason}");
    }

    #[test]
    fn a_reserved_scheme_is_named_for_what_it_will_be() {
        let reason = refusal("magnet:?xt=urn:btih:abc");
        assert!(reason.contains("cannot use"), "{reason}");
        assert!(reason.contains("torrents"), "{reason}");
    }

    #[test]
    fn a_build_without_a_backend_refuses_its_locations() {
        let only_files = [FILE];
        assert_eq!(Location::parse("data", &only_files).unwrap(), local("data"));
        for text in [
            "https://example.org/a",
            "hf://org/repo",
            "oci://org/repo",
            "peer:",
            "mux://abc",
        ] {
            let Err(Error::InvalidLocation(reason)) = Location::parse(text, &only_files) else {
                panic!("{text:?} was accepted");
            };
            assert!(reason.contains("this build of mux cannot use"), "{reason}");
            assert!(reason.contains("It can use: file."), "{reason}");
            // A place that a feature would add is named with its feature.
            let optional = ["https", "hf:", "oci:"].iter().any(|s| text.starts_with(s));
            assert_eq!(
                reason.contains("without the `web` feature"),
                optional,
                "{reason}"
            );
        }
        // A build with no local storage cannot take a path either.
        assert!(Location::parse("data", &WEB).is_err());
    }

    #[test]
    fn a_protocol_without_a_rule_is_refused() {
        let odd = [Protocol {
            scheme: "odd",
            reads: true,
            writes: true,
            about: "a model",
        }];
        let Err(Error::InvalidLocation(reason)) = Location::parse("odd://org/model", &odd) else {
            panic!("accepted");
        };
        assert!(reason.contains("no rule"), "{reason}");
    }

    #[test]
    fn printing_gives_text_that_reads_back_as_the_same_place() {
        for text in [
            "data",
            "/srv/data",
            r"C:\data",
            "https://example.org:8443/a?b#c",
            "peer:",
            "server:/var/log/app",
            "me@server:site",
            "server:",
            "ssh://server:2222/srv",
            "ssh://server:2222/~/site",
            // A host that the short form would take for something else.
            "ssh://file/srv",
            "ssh://c/srv",
            "s3://bucket/models/big.bin",
            "gs://bucket",
            "az://container/a/b",
            "gdrive://Photos/2024",
            "gdrive://",
            "dropbox://Photos/2024",
            "onedrive://a b",
        ] {
            let location = parse(text).unwrap();
            assert_eq!(location.to_string(), text);
            assert_eq!(parse(&location.to_string()).unwrap(), location);
        }
        // The home folder is where a path starts that does not say more.
        assert_eq!(parse("server:~/site").unwrap().to_string(), "server:site");
        // A file URL prints as the path it holds.
        assert_eq!(parse("file:///srv/a%20b").unwrap().to_string(), "/srv/a b");
    }

    #[test]
    fn a_place_in_cloud_storage_is_a_bucket_and_a_path() {
        for (text, place) in [
            (
                "s3://bucket/models/big.bin",
                in_a_store("s3", "bucket", "models/big.bin"),
            ),
            ("S3://my.bucket-1/a", in_a_store("s3", "my.bucket-1", "a")),
            ("gs://bucket", in_a_store("gs", "bucket", "")),
            // All of a bucket is a folder, however it is written.
            ("gs://bucket/", in_a_store("gs", "bucket", "")),
            // A slash at the end says the place is a folder.
            (
                "az://container/logs/",
                in_a_store("az", "container", "logs/"),
            ),
            (
                "az://container/logs//",
                in_a_store("az", "container", "logs/"),
            ),
            // One at the start says nothing.
            ("s3://bucket//logs", in_a_store("s3", "bucket", "logs")),
            ("gdrive://Photos/", in_a_store("gdrive", "", "Photos/")),
            // A drive is one tree: what follows is all path.
            (
                "gdrive://Photos/2024",
                in_a_store("gdrive", "", "Photos/2024"),
            ),
            ("gdrive://", in_a_store("gdrive", "", "")),
            ("gdrive://a b/c", in_a_store("gdrive", "", "a b/c")),
            ("Dropbox://Photos/", in_a_store("dropbox", "", "Photos/")),
            ("onedrive://a/b", in_a_store("onedrive", "", "a/b")),
            ("webdav://", in_a_store("webdav", "", "")),
            ("webdav://a b/c/", in_a_store("webdav", "", "a b/c/")),
        ] {
            assert_eq!(parse(text).unwrap(), place, "{text}");
        }
        // Without the slashes it is not `gdrive` on a machine called so.
        for text in ["gdrive:Photos", "dropbox:Photos", "onedrive:Photos"] {
            assert!(refusal(text).contains("followed by `//`"), "{text}");
        }
        assert!(refusal("s3:bucket/key").contains("followed by `//`"));
    }

    #[test]
    fn a_place_in_cloud_storage_that_is_written_wrong_says_how_to_write_it() {
        for (text, why) in [
            ("s3://", "is not the name of a bucket"),
            ("s3:///key", "is not the name of a bucket"),
            ("s3://bu cket/key", "is not the name of a bucket"),
            ("gs://bucket/a/../b", "where a name belongs"),
            ("gs://bucket/a//b", "where a name belongs"),
            ("az://container/./a", "where a name belongs"),
            ("gdrive://a/../../b", "where a name belongs"),
            ("webdav://a/../b", "where a name belongs"),
            ("onedrive://a//b", "where a name belongs"),
            ("s3://bucket/a\nb", "cannot contain"),
        ] {
            let reason = refusal(text);
            assert!(reason.contains(why), "{text}: {reason}");
            assert!(reason.contains("is written `"), "{text}: {reason}");
        }
    }

    #[test]
    fn a_build_without_cloud_storage_says_which_feature_has_it() {
        let without = [FILE];
        for text in [
            "s3://bucket/key",
            "gs://bucket",
            "az://c/a",
            "gdrive://Photos",
            "dropbox://Photos",
            "onedrive://Photos",
            "webdav://Photos",
        ] {
            let Err(Error::InvalidLocation(reason)) = Location::parse(text, &without) else {
                panic!("{text:?} was accepted");
            };
            assert!(reason.contains("without the `cloud` feature"), "{reason}");
            assert!(reason.contains("cloud storage"), "{reason}");
        }
    }

    #[test]
    fn a_path_that_looks_like_something_else_prints_as_a_path() {
        for (path, printed) in [("-", "./-"), ("notes:final", "./notes:final")] {
            let location = local(path);
            assert_eq!(location.to_string(), printed);
            assert_eq!(parse(printed).unwrap(), local(printed));
        }
    }
}
