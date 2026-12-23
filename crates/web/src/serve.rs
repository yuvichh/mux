//! A place shown over the web: to a browser, to a program that fetches
//! files, and to one that opens a folder over WebDAV.
//!
//! Nothing can be changed through it, unless the server is given a
//! [`Keeper`] that does it. What a request for a file is answered with is
//! decided in [`model::answer`], and what comes of one that wants to change
//! something in [`model::change`]; here the request is read and the answer
//! is written.

mod ask;
mod change;
mod file;
mod folder;
mod locks;
mod reply;
mod shelf;

use crate::headers;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use change::Writing;
use hyper::body::Incoming;
use hyper::header::{AUTHORIZATION, HOST, HeaderMap, HeaderValue, LOCATION};
use hyper::server::conn::http1;
use hyper::{Method, Request, StatusCode, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use model::keeper::{Keeper, Shown};
use model::location::percent_decode;
use model::place::{Failure, Pending, Room};
use reply::{Reply, Response};
use ring::digest::{Digest, SHA256, digest};
use shelf::{Found, Listing, Shelf};
use std::convert::Infallible;
use std::fmt;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

/// The port that is listened on when none is named.
const PORT: u16 = 8080;

/// How long nothing is accepted after accepting failed, which it does when
/// this machine has no room for another connection.
const BREATH: Duration = Duration::from_millis(100);

/// Lists the place again, as it is by now.
pub type Lister = Box<dyn Fn() -> Pending<'static, Shown> + Send + Sync>;

/// The name and the password that a client has to give.
///
/// Only a digest of the two is kept. Comparing digests takes as long
/// whatever is wrong with a guess.
#[derive(Clone)]
pub struct Login(Digest);

impl Login {
    /// Reads `name:password`. `None` if either is missing.
    pub fn parse(text: &str) -> Option<Self> {
        let (name, password) = text.split_once(':')?;
        let whole = !name.is_empty() && !password.is_empty();
        whole.then(|| Self::of(text.as_bytes()))
    }

    fn of(given: &[u8]) -> Self {
        Self(digest(&SHA256, given))
    }

    /// Whether `headers` carry this name and password.
    fn is_given(&self, headers: &HeaderMap) -> bool {
        let given = text(headers, &AUTHORIZATION).and_then(|value| {
            let (scheme, given) = value.split_once(' ')?;
            let basic = scheme.eq_ignore_ascii_case("basic");
            basic.then(|| STANDARD.decode(given.trim()).ok())?
        });
        given.is_some_and(|given| Self::of(&given).0.as_ref() == self.0.as_ref())
    }
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Login")
    }
}

/// A server that listens and has not begun to answer.
#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    at: SocketAddr,
    login: Option<Login>,
}

impl Server {
    /// Listens at `listen`: a port, an address, or both, as `8080`,
    /// `0.0.0.0`, `192.168.1.5:80` or `:8080`. A port alone is one that only
    /// this machine reaches, and one after a bare `:` is open to all that
    /// reach this machine.
    ///
    /// # Errors
    ///
    /// Returns a failure if `listen` is not one of these, or cannot be
    /// listened at.
    pub async fn bind(listen: &str, login: Option<Login>) -> Result<Self, Failure> {
        let wanted = spelled_out(listen);
        let listener = TcpListener::bind(&wanted).await.map_err(|error| {
            Failure::Fatal(match error.kind() {
                ErrorKind::AddrInUse => format!(
                    "{wanted} is taken by another program. Name another port, as `--address 8081`, \
                     or `--address 0` for any that is free."
                ),
                ErrorKind::PermissionDenied => format!(
                    "This user may not listen at {wanted}. Name a port above 1023, as `--address 8080`."
                ),
                _ => format!(
                    "Cannot listen at {wanted}: {error}. Write a port, an address of this machine \
                     or both, as `8080`, `0.0.0.0` or `192.168.1.5:8080`."
                ),
            })
        })?;
        let at = listener.local_addr();
        let at = at.map_err(|error| Failure::Fatal(format!("Cannot listen: {error}")))?;
        Ok(Self {
            listener,
            at,
            login,
        })
    }

    /// Whether other machines may reach the server.
    pub fn is_open(&self) -> bool {
        !self.at.ip().is_loopback()
    }

    /// Whether a name and a password are asked for.
    pub fn asks_for_login(&self) -> bool {
        self.login.is_some()
    }

    /// The address to type. Where every address of this machine is listened
    /// at, it is the one that other machines on its network use.
    pub fn url(&self) -> String {
        let ip = if self.at.ip().is_unspecified() {
            outward().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
        } else {
            self.at.ip()
        };
        format!("http://{}/", SocketAddr::new(ip, self.at.port()))
    }

    /// Answers requests for `shown` until it is dropped. As time goes by the
    /// place is listed again with `list`. What clients want to change is
    /// done by `keeper`, and refused without one. It ends by itself only if
    /// `shown` is not a tree that can be walked, and gives what is wrong
    /// with it.
    pub async fn run(self, shown: Shown, list: Lister, keeper: Option<Arc<dyn Keeper>>) -> Failure {
        let first = match Shelf::new(shown, list) {
            Ok(first) => first,
            Err(failure) => return failure,
        };
        let desk = Arc::new(Desk {
            shelf: first,
            only_here: !self.is_open() && self.login.is_none(),
            login: self.login,
            writing: keeper.map(Writing::new),
        });
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        connections.spawn(converse(stream, desk.clone()));
                    }
                    Err(error) => {
                        tracing::debug!("cannot accept a connection: {error}");
                        tokio::time::sleep(BREATH).await;
                    }
                },
                Some(_) = connections.join_next() => {}
            }
        }
    }
}

/// `listen` as an address and a port.
fn spelled_out(listen: &str) -> String {
    if let Ok(port) = listen.parse::<u16>() {
        return SocketAddr::from((Ipv4Addr::LOCALHOST, port)).to_string();
    }
    if let Ok(ip) = listen.trim_matches(['[', ']']).parse::<IpAddr>() {
        return SocketAddr::new(ip, PORT).to_string();
    }
    match listen.split_once(':') {
        Some(("", port)) => format!("{}:{port}", Ipv4Addr::UNSPECIFIED),
        Some(_) => listen.to_owned(),
        None => format!("{listen}:{PORT}"),
    }
}

/// The address this machine has on the network it reaches others by. The
/// socket is told where it would send, and nothing is sent. The address it
/// is told is one that is set aside for writing about networks.
fn outward() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// Answers the requests that come on one connection, one after another.
async fn converse(stream: TcpStream, desk: Arc<Desk>) {
    // The last piece of an answer is not held back to be sent with more.
    let _ = stream.set_nodelay(true);
    let service = service_fn(|request| {
        let desk = desk.clone();
        async move { Ok::<_, Infallible>(desk.answer(request).await) }
    });
    let conversation = http1::Builder::new()
        .timer(TokioTimer::new())
        .serve_connection(TokioIo::new(stream), service);
    // A client that hangs up is no concern of anyone's.
    if let Err(error) = conversation.await {
        tracing::debug!("a connection ended early: {error}");
    }
}

/// Where requests are answered.
struct Desk {
    shelf: Arc<Shelf>,
    login: Option<Login>,
    /// Only this machine reaches the server, and it asks for no password.
    only_here: bool,
    writing: Option<Writing>,
}

impl Desk {
    async fn answer(self: &Arc<Self>, request: Request<Incoming>) -> Response {
        let (head, body) = request.into_parts();
        let (method, path) = (&head.method, head.uri.path());
        let writes = self.writing.is_some();
        let reply = if self.only_here && !names_this_machine(&head.headers) {
            Reply::text(
                StatusCode::MISDIRECTED_REQUEST,
                "This server answers to localhost and to an IP address. To let it answer to \
                 another name, ask for a password: see `mux serve` in the documentation.",
            )
        } else if !self
            .login
            .as_ref()
            .is_none_or(|l| l.is_given(&head.headers))
        {
            Reply::log_in()
        } else if method == Method::OPTIONS {
            Reply::what_is_possible(StatusCode::OK, writes)
        } else if method == Method::GET || method == Method::HEAD {
            self.fetched(path, &head.headers, method == Method::HEAD)
                .await
        } else if method.as_str() == "PROPFIND" {
            // All that is known is told, whatever is asked for. But a
            // client that did not write what it meant to learns that.
            match reply::read_all(body).await {
                Some(body) if body.is_empty() || ask::is_xml(&body) => {
                    let room = self.room(ask::wants_room(&body)).await;
                    self.listed(path, &head.headers, room).await
                }
                Some(_) => Reply::text(
                    StatusCode::BAD_REQUEST,
                    "What came with the request is not XML.",
                ),
                None => Reply::text(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large."),
            }
        } else {
            let changed = self.changed(&head, body).await;
            changed
                .unwrap_or_else(|| Reply::what_is_possible(StatusCode::METHOD_NOT_ALLOWED, writes))
        };
        let response = reply.finish(*method == Method::HEAD);
        tracing::info!("{method} {path} {}", response.status().as_u16());
        response
    }

    /// What `GET` and `HEAD` are answered with.
    async fn fetched(&self, path: &str, headers: &HeaderMap, head_only: bool) -> Reply {
        let Some(asked) = Asked::read(path) else {
            return Reply::nothing_there();
        };
        let mut listing = self.shelf.current().await;
        let mut again = false;
        loop {
            let entry = match listing.find(&asked.path) {
                Some(Found::File(entry)) if !asked.folder => entry,
                Some(Found::Folder(folder)) => {
                    if !asked.folder {
                        return moved_to_folder(path);
                    }
                    match listing.own_page(folder) {
                        Some(entry) => entry,
                        None => return folder::page(&listing, folder, &asked.path),
                    }
                }
                _ => return Reply::nothing_there(),
            };
            let failure = match file::answer(&listing, entry, headers, head_only).await {
                Ok(reply) => return reply,
                Err(failure) => failure,
            };
            // What was listed is not what is there. It is listed again, once.
            let stale = matches!(failure, Failure::Changed(_) | Failure::Absent(_));
            if !stale || again {
                tracing::warn!("cannot read {path}: {failure}");
                return Reply::failed(&failure);
            }
            again = true;
            listing = self.shelf.again().await;
        }
    }

    /// How much room there is for what a client brings, if it is `wanted`.
    async fn room(&self, wanted: bool) -> Room {
        let Some(writing) = self.writing.as_ref().filter(|_| wanted) else {
            return Room::default();
        };
        writing.keeper.space().await.unwrap_or_else(|failure| {
            tracing::debug!("cannot tell how much room there is: {failure}");
            Room::default()
        })
    }

    /// What `PROPFIND` is answered with: what is known of one thing, or also
    /// of each thing in a folder.
    async fn listed(&self, path: &str, headers: &HeaderMap, room: Room) -> Reply {
        let deep = match headers.get("depth").map(HeaderValue::as_bytes) {
            Some(b"0") => false,
            Some(b"1") => true,
            _ => return folder::too_deep(),
        };
        let Some(asked) = Asked::read(path) else {
            return Reply::nothing_there();
        };
        let listing: Arc<Listing> = self.shelf.current().await;
        match listing.find(&asked.path) {
            Some(found) => {
                let locks = self.writing.as_ref().map(|writing| &writing.locks);
                folder::properties(&listing, found, &asked.path, deep, locks, room)
            }
            None => Reply::nothing_there(),
        }
    }
}

/// The path of a request.
struct Asked {
    /// The names on the way, with `/` between them.
    path: String,
    /// It is written as a folder, with a `/` at its end.
    folder: bool,
}

impl Asked {
    /// Reads a path. `None` for one that names nothing that could be there,
    /// such as one with `..` in it or a `/` that is hidden in an escape.
    fn read(path: &str) -> Option<Self> {
        let path = path.strip_prefix('/')?;
        if path.is_empty() {
            return Some(Self {
                path: String::new(),
                folder: true,
            });
        }
        let (path, folder) = path
            .strip_suffix('/')
            .map_or((path, false), |path| (path, true));
        let names = path.split('/').map(|part| {
            let name = percent_decode(part)?;
            let plain = !matches!(name.as_str(), "" | "." | "..") && !name.contains('/');
            plain.then_some(name)
        });
        let names: Option<Vec<_>> = names.collect();
        Some(Self {
            path: names?.join("/"),
            folder,
        })
    }
}

/// A folder is shown at an address that ends in `/`: the links on its page
/// lead below it.
fn moved_to_folder(path: &str) -> Reply {
    let reply = Reply::text(StatusCode::MOVED_PERMANENTLY, "This is a folder.");
    match HeaderValue::try_from(format!("{path}/")) {
        Ok(to) => reply.with(LOCATION, to),
        Err(_) => Reply::nothing_there(),
    }
}

/// Whether a request was sent to a name that is this machine's whoever asks
/// for its address: an IP address, or `localhost`.
///
/// A page from elsewhere can have its own name lead to this machine, and a
/// browser then lets the page read what is served here. The name it asked
/// for gives it away.
fn names_this_machine(headers: &HeaderMap) -> bool {
    let Some(host) = text(headers, &HOST) else {
        // Every browser says which name it asked for.
        return true;
    };
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    let last = name.rsplit('.').next().unwrap_or(name);
    last.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok()
}

/// A header that is text, if it is there once.
fn text<'a>(headers: &'a HeaderMap, name: &hyper::header::HeaderName) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    values.next().is_none().then(|| value.to_str().ok())?
}

#[cfg(test)]
mod tests;
