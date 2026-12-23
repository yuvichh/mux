//! Changing the place: what is asked for with `PUT`, `DELETE`, `MKCOL`,
//! `MOVE`, `COPY`, `LOCK`, `UNLOCK` and `PROPPATCH`.
//!
//! Whether something is done is decided in [`model::change`]. Here it is
//! found out what is there and what the request makes a condition, and what
//! was decided is carried out.

use super::ask::{self, Claim, State};
use super::file::{self, Version};
use super::locks::{Change, Lock, Locks, how_long};
use super::reply::{self, Reply};
use super::shelf::{Change as Shelved, Found, Listing, Target};
use super::{Asked, Desk, Shown, folder, text};
use hyper::body::{Body as HttpBody, Bytes, Incoming};
use hyper::header::{CONTENT_RANGE, EXPECT, HOST, HeaderMap, HeaderName, HeaderValue, IF_MATCH};
use hyper::http::request::Parts;
use hyper::{StatusCode, Uri};
use model::artifact::{Timestamp, is_safe_component};
use model::change::{self, Spot, There, Verdict};
use model::mirror::overlap;
use model::object::Told;
use model::place::{Failure, Pending};
use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Notify, mpsc};

/// How many pieces of a file wait to be written while more arrive.
const WAITING: usize = 64;

/// The header a client says the time of a file with, when it saves one. It
/// comes from ownCloud, and rclone and others send it too.
const TIME: HeaderName = HeaderName::from_static("x-oc-mtime");

/// Whoever changes the place.
///
/// A path is given with `/` between its names. It is one that was listed, or
/// a new name in a folder that was, and no link has to be followed on the
/// way to it.
pub trait Keeper: Send + Sync {
    /// Where on this machine a file is written to while it arrives that is
    /// to be saved at `path`. Nothing is there yet.
    ///
    /// # Errors
    ///
    /// Returns a failure if there is no room for one.
    fn room(&self, path: &str) -> Result<PathBuf, Failure>;

    /// Saves the file that has `arrived` at `path`, over one that is there.
    /// Whoever reads that gets the one or the other, whole.
    fn save<'a>(&'a self, arrived: &'a Path, path: &'a str) -> Pending<'a, ()>;

    /// Makes a folder where nothing is.
    fn make_folder<'a>(&'a self, path: &'a str) -> Pending<'a, ()>;

    /// Removes a file, a link, or a folder with all that lies in it.
    fn remove<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, ()>;

    /// Moves what is at `from` to `to`, where nothing is, or a file that a
    /// file is to replace.
    fn rename<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()>;

    /// Copies what is at `from` to `to`, likewise.
    fn copy<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()>;

    /// Finds out what is at `path` after something was put there. It is no
    /// link.
    fn look<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, Shown>;
}

/// What a server has that may change its place.
pub(super) struct Writing {
    keeper: Arc<dyn Keeper>,
    pub(super) locks: Locks,
    busy: Busy,
}

impl Writing {
    pub(super) fn new(keeper: Arc<dyn Keeper>) -> Self {
        Self {
            keeper,
            locks: Locks::default(),
            busy: Busy::default(),
        }
    }
}

impl fmt::Debug for Writing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Writing")
    }
}

/// The paths that are being changed. What one request found out about a path
/// holds until it is done with it.
#[derive(Default)]
struct Busy {
    paths: Mutex<Vec<String>>,
    freed: Notify,
}

struct Taken<'a> {
    busy: &'a Busy,
    paths: Vec<String>,
}

impl Busy {
    /// Waits until nothing is done to `paths`, to what lies in them, or to
    /// what they lie in.
    async fn take(&self, paths: Vec<String>) -> Taken<'_> {
        loop {
            let mut freed = pin!(self.freed.notified());
            freed.as_mut().enable();
            {
                let mut all = self.paths.lock().unwrap_or_else(PoisonError::into_inner);
                let free = |path: &String| !all.iter().any(|other| overlap(path, other));
                if paths.iter().all(free) {
                    all.extend(paths.iter().cloned());
                    return Taken { busy: self, paths };
                }
            }
            freed.await;
        }
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let busy = self.busy;
        let mut all = busy.paths.lock().unwrap_or_else(PoisonError::into_inner);
        for path in &self.paths {
            if let Some(at) = all.iter().position(|other| other == path) {
                all.swap_remove(at);
            }
        }
        drop(all);
        busy.freed.notify_waiters();
    }
}

/// A file of this machine that is there only as long as it is worked on.
struct Arriving(PathBuf);

impl Drop for Arriving {
    fn drop(&mut self) {
        // It is not there any more if it was saved by moving it.
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A request that wants to change something, as it was read.
struct Request {
    asked: Asked,
    headers: HeaderMap,
    /// What `If` says, and the tokens it shows.
    claims: Vec<Claim>,
    shown: Vec<String>,
}

/// Reads what comes with a request that is refused, so that the connection
/// can carry the next one. A client that asked first whether to send it is
/// not told to.
async fn pass(headers: &HeaderMap, body: Incoming) {
    if !headers.contains_key(EXPECT) {
        reply::read_past(body).await;
    }
}

/// What came of something, or what the client is told instead.
type Or<T> = Result<T, Reply>;

fn refused(why: &str) -> Reply {
    Reply::text(StatusCode::BAD_REQUEST, why)
}

impl Request {
    fn read(head: &Parts) -> Or<Self> {
        let asked = Asked::read(head.uri.path()).ok_or_else(|| {
            refused("This address cannot name a file: a name is empty, `.`, `..` or has a `/`.")
        })?;
        let claims = match text(&head.headers, &HeaderName::from_static("if")) {
            Some(header) => ask::claims(header)
                .ok_or_else(|| refused("The header `If` is not written as one."))?,
            None if head.headers.contains_key("if") => {
                return Err(refused("The header `If` is there twice, or is not text."));
            }
            None => Vec::new(),
        };
        let states = claims.iter().flat_map(|claim| &claim.all);
        let shown = states.filter_map(|condition| match &condition.state {
            State::Token(token) if condition.is => Some(token.clone()),
            _ => None,
        });
        Ok(Self {
            asked,
            headers: head.headers.clone(),
            shown: shown.collect(),
            claims,
        })
    }

    fn says(&self, name: &'static str) -> Option<&str> {
        text(&self.headers, &HeaderName::from_static(name))
    }

    /// Where something is to be moved or copied to.
    fn destination(&self) -> Or<Asked> {
        let to = self
            .says("destination")
            .ok_or_else(|| refused("The header `Destination` says where to put it."))?;
        let path = self.own_path(to).ok_or_else(|| {
            Reply::text(
                StatusCode::BAD_GATEWAY,
                "The destination is on another server. Only what is shown here can be changed.",
            )
        })?;
        Asked::read(&path).ok_or_else(|| refused("The destination cannot name a file."))
    }

    /// The path in an address, if it is one of this server.
    fn own_path(&self, address: &str) -> Option<String> {
        let address: Uri = address.parse().ok()?;
        if let Some(host) = address.authority() {
            // A server in front of this one may be known by another name.
            let names = [HOST.as_str(), "x-forwarded-host"];
            let mut names = names
                .into_iter()
                .filter_map(|name| self.headers.get(name)?.to_str().ok());
            if !names.any(|name| host.as_str().eq_ignore_ascii_case(name)) {
                return None;
            }
        }
        Some(address.path().to_owned())
    }

    /// Whether what `If` says is so: one of its lists, in all it says.
    fn holds(&self, writing: &Writing, listing: &Listing) -> Told {
        if self.claims.is_empty() {
            return Told::Unsaid;
        }
        let is_so = |claim: &Claim| {
            let asked = match &claim.of {
                Some(address) => self
                    .own_path(address)
                    .and_then(|path| Some(Asked::read(&path)?.path)),
                None => Some(self.asked.path.clone()),
            };
            let target = asked.and_then(|path| listing.target(&path));
            claim.all.iter().all(|condition| {
                let found = target
                    .as_ref()
                    .is_some_and(|target| match &condition.state {
                        State::Token(token) => writing.locks.are_on(&target.path, token),
                        State::Tag(tag) => tag_of(listing, target).as_deref() == Some(tag),
                    });
                found == condition.is
            })
        };
        if self.claims.iter().any(is_so) {
            Told::Same
        } else {
            Told::Different
        }
    }

    /// What there is at `target`, and what stands in the way of a change
    /// that is `whole` if all that lies there changes with it.
    fn spot(
        &self,
        writing: &Writing,
        listing: &Listing,
        target: Option<&Target>,
        change: (bool, bool),
    ) -> Spot {
        let there = target.map_or(There::Nothing, Target::there);
        let version = target.and_then(|target| match target.found {
            Some(Found::File(entry) | Found::Folder(entry)) => Some(Version::of(listing, entry)),
            None => None,
        });
        let (tags, held) = match &version {
            Some(version) => (
                file::only(version, &self.headers),
                file::but(version, &self.headers),
            ),
            // No version is there, so not the one that is wanted either.
            None if self.headers.contains_key(IF_MATCH) => (Told::Different, Told::Unsaid),
            None => (Told::Unsaid, Told::Unsaid),
        };
        let only = match (tags, self.holds(writing, listing)) {
            (Told::Different, _) | (_, Told::Different) => Told::Different,
            (Told::Unsaid, told) | (told, _) => told,
        };
        let (adds, whole) = change;
        let locked = target.is_some_and(|target| {
            let change = Change {
                path: &target.path,
                adds,
                whole,
            };
            writing.locks.bar(change, &self.shown)
        });
        Spot {
            there,
            in_folder: target.is_some(),
            locked,
            only,
            held,
        }
    }

    /// The time the client gives the file it saves: seconds since 1970, and
    /// a fraction of one if it likes.
    fn time(&self) -> Option<Timestamp> {
        let said = text(&self.headers, &TIME)?;
        let (seconds, fraction) = said.split_once('.').unwrap_or((said, ""));
        let fraction = fraction.get(..9).unwrap_or(fraction);
        let digits = u32::try_from(fraction.len()).ok()?;
        let nanos: u32 = if fraction.is_empty() {
            0
        } else {
            fraction.parse().ok()?
        };
        Some(Timestamp {
            seconds: seconds.parse().ok()?,
            nanos: nanos * 10_u32.pow(9 - digits),
        })
    }
}

impl Target {
    fn there(&self) -> There {
        match (self.found, self.own) {
            (Some(Found::Folder(_)), _) => There::Folder,
            // Also a link that leads nowhere, or out of the place.
            (Some(Found::File(_)), _) | (None, Some(_)) => There::File,
            (None, None) => There::Nothing,
        }
    }

    /// Whether a folder is there, and not a link to one.
    fn is_folder(&self) -> bool {
        matches!(self.found, Some(Found::Folder(entry)) if Some(entry) == self.own)
    }

    fn is_link(&self) -> bool {
        self.own.is_some()
            && self.own
                != self
                    .found
                    .map(|(Found::File(entry) | Found::Folder(entry))| entry)
    }

    /// Refuses a new name that not every system can have, or that mux gives
    /// to what is not whole yet. It would be left out when this is copied.
    fn can_be(&self) -> Or<()> {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        if self.own.is_some() || is_safe_component(name) {
            return Ok(());
        }
        Err(Reply::text(
            StatusCode::FORBIDDEN,
            "Not every system can have a file of this name. Choose another.",
        ))
    }

    /// What a link here leads to, if it leads to a file. What is saved here
    /// is saved there, as it would be by a program on that machine.
    fn followed(mut self, listing: &Listing) -> Self {
        if let Some(Found::File(entry)) = self.found
            && let Some(file) = listing.entry(entry)
        {
            self.path.clone_from(&file.path);
            self.own = Some(entry);
        }
        self
    }
}

fn tag_of(listing: &Listing, target: &Target) -> Option<String> {
    match target.found? {
        Found::File(entry) | Found::Folder(entry) => Version::of(listing, entry).tag,
    }
}

/// Whether it is to be done, or what is said instead.
fn goes(verdict: Verdict) -> Or<StatusCode> {
    let (status, why) = match verdict {
        Verdict::Made => return Ok(StatusCode::CREATED),
        Verdict::Done => return Ok(StatusCode::NO_CONTENT),
        Verdict::Absent => return Err(Reply::nothing_there()),
        Verdict::NoFolder => (
            StatusCode::CONFLICT,
            "There is no folder to put this in. Make that first.",
        ),
        Verdict::Taken => {
            return Err(Reply::what_is_possible(
                StatusCode::METHOD_NOT_ALLOWED,
                true,
            ));
        }
        Verdict::Itself => (
            StatusCode::FORBIDDEN,
            "It cannot be put where it is, or into itself.",
        ),
        Verdict::Locked => return Err(Reply::locked()),
        Verdict::Refused => (
            StatusCode::PRECONDITION_FAILED,
            "What is there is not what the request makes a condition.",
        ),
    };
    Err(Reply::text(status, why))
}

/// Says that a change could not be made. Why is for whoever runs the server.
fn failed(what: &str, failure: &Failure) -> Reply {
    tracing::warn!("cannot {what}: {failure}");
    match failure {
        Failure::Absent(_) => Reply::nothing_there(),
        Failure::Changed(_) | Failure::Unreachable(_) => Reply::text(
            StatusCode::SERVICE_UNAVAILABLE,
            "The place did not take this now. Try again.",
        ),
        Failure::Corrupt(_) | Failure::Fatal(_) => Reply::text(
            StatusCode::INTERNAL_SERVER_ERROR,
            "This cannot be changed. mux says why where it is running.",
        ),
    }
}

impl Desk {
    /// Answers a request with one of the methods that change something.
    /// `None` if this is none of them, or nothing may be changed.
    pub(super) async fn changed(self: &Arc<Self>, head: &Parts, body: Incoming) -> Option<Reply> {
        let writing = self.writing.as_ref()?;
        let method = head.method.as_str();
        let request = match method {
            "PUT" | "DELETE" | "MKCOL" | "MOVE" | "COPY" | "LOCK" | "UNLOCK" | "PROPPATCH" => {
                Request::read(head)
            }
            _ => return None,
        };
        let request = match request {
            Ok(request) => request,
            Err(reply) => {
                pass(&head.headers, body).await;
                return Some(reply);
            }
        };
        let answered = match method {
            "PUT" => self.put(writing, request, body).await,
            "LOCK" => self.lock(writing, request, body).await,
            "UNLOCK" => self.unlock(writing, &request, body).await,
            "PROPPATCH" => self.set(writing, &request, body).await,
            _ => self.rearranged(method, request, body).await,
        };
        Some(answered.unwrap_or_else(|reply| reply))
    }

    /// Does the rest of a change in a task of its own: once it has begun it
    /// is brought to its end, also if the client hangs up.
    async fn through(
        self: &Arc<Self>,
        act: impl Future<Output = Or<Reply>> + Send + 'static,
    ) -> Or<Reply> {
        tokio::spawn(act).await.unwrap_or_else(|error| {
            tracing::error!("a change was not brought to its end: {error}");
            Err(Reply::new(StatusCode::INTERNAL_SERVER_ERROR))
        })
    }

    /// Decides whether a file is saved, by what is there now.
    async fn may_save(&self, writing: &Writing, request: &Request) -> Or<(Target, StatusCode)> {
        let listing = self.shelf.current().await;
        let target = listing.target(&request.asked.path);
        let target = target.map(|target| target.followed(&listing));
        let is_new = target.as_ref().is_some_and(|target| target.own.is_none());
        let spot = request.spot(writing, &listing, target.as_ref(), (is_new, false));
        let status = goes(change::save(spot))?;
        let target = target.ok_or_else(Reply::nothing_there)?;
        target.can_be()?;
        Ok((target, status))
    }

    async fn put(
        self: &Arc<Self>,
        writing: &Writing,
        request: Request,
        body: Incoming,
    ) -> Or<Reply> {
        let decided = if request.headers.contains_key(CONTENT_RANGE) {
            Err(refused("Only a whole file can be saved."))
        } else if request.asked.folder {
            goes(Verdict::Taken).and(Err(Reply::nothing_there()))
        } else {
            self.may_save(writing, &request).await
        };
        // Whoever may not save the file need not send it.
        let (target, _) = match decided {
            Ok(decided) => decided,
            Err(reply) => {
                pass(&request.headers, body).await;
                return Err(reply);
            }
        };
        let room = writing.keeper.room(&target.path);
        let room = Arriving(room.map_err(|why| failed("take a file", &why))?);
        receive(body, &room.0, request.time()).await?;

        let desk = self.clone();
        self.through(async move {
            let Some(writing) = &desk.writing else {
                return Err(Reply::nothing_there());
            };
            let _mine = writing.busy.take(vec![target.path.clone()]).await;
            // Others may have changed something while the file arrived.
            let (target, status) = desk.may_save(writing, &request).await?;
            desk.keep(writing, &room, &target, status, request.time())
                .await
        })
        .await
    }

    /// Saves what has arrived.
    async fn keep(
        &self,
        writing: &Writing,
        arrived: &Arriving,
        target: &Target,
        status: StatusCode,
        time: Option<Timestamp>,
    ) -> Or<Reply> {
        let path = &target.path;
        let saved = writing.keeper.save(&arrived.0, path).await;
        saved.map_err(|why| failed(&format!("save /{path}"), &why))?;
        self.show(writing, path, false).await;
        let listing = self.shelf.current().await;
        let mut reply = Reply::new(status);
        if let Some(entry) = listing.own(path) {
            reply = Version::of(&listing, entry).told_in(reply);
            // Not every place can say later which time a file was given.
            let kept = listing
                .nested
                .metadata(entry)
                .and_then(|kept| kept.modified);
            let seconds = |time: Option<Timestamp>| time.map(|time| time.seconds);
            if time.is_some() && seconds(kept) == seconds(time) {
                reply = reply.with(TIME, HeaderValue::from_static("accepted"));
            }
        }
        Ok(reply)
    }

    /// Shows what is at `path` now that something was put there.
    async fn show(&self, writing: &Writing, path: &str, is_folder: bool) {
        match writing.keeper.look(path, is_folder).await {
            Ok(shown) => self.shelf.change(Shelved::Put(path.to_owned(), shown)),
            Err(why) => {
                tracing::debug!("cannot see what is at /{path} now: {why}");
                self.shelf.again().await;
            }
        }
    }

    /// Makes a folder, or removes, moves or copies something.
    async fn rearranged(
        self: &Arc<Self>,
        method: &str,
        request: Request,
        body: Incoming,
    ) -> Or<Reply> {
        let is_empty = body.is_end_stream();
        if !reply::read_past(body).await || (method == "MKCOL" && !is_empty) {
            return Err(Reply::text(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Nothing is known that could come with this request.",
            ));
        }
        if request.asked.path.is_empty() {
            return Err(Reply::text(
                StatusCode::FORBIDDEN,
                "This is the folder that is served. Only what lies in it can be changed.",
            ));
        }
        let desk = self.clone();
        let method = method.to_owned();
        self.through(async move {
            match method.as_str() {
                "MKCOL" => desk.make_folder(&request).await,
                "DELETE" => desk.remove(&request).await,
                method => desk.bring(&request, method == "MOVE").await,
            }
        })
        .await
    }

    async fn make_folder(&self, request: &Request) -> Or<Reply> {
        let writing = self.writing.as_ref().ok_or_else(Reply::nothing_there)?;
        let _mine = writing.busy.take(vec![request.asked.path.clone()]).await;
        let listing = self.shelf.current().await;
        let target = listing.target(&request.asked.path);
        let spot = request.spot(writing, &listing, target.as_ref(), (true, false));
        let status = goes(change::make_folder(spot))?;
        let target = target.ok_or_else(Reply::nothing_there)?;
        target.can_be()?;
        let path = target.path;
        let made = writing.keeper.make_folder(&path).await;
        made.map_err(|why| failed(&format!("make the folder /{path}"), &why))?;
        self.shelf.change(Shelved::Made(path));
        Ok(Reply::new(status))
    }

    async fn remove(&self, request: &Request) -> Or<Reply> {
        let writing = self.writing.as_ref().ok_or_else(Reply::nothing_there)?;
        let _mine = writing.busy.take(vec![request.asked.path.clone()]).await;
        let listing = self.shelf.current().await;
        let target = listing.target(&request.asked.path);
        let spot = request.spot(writing, &listing, target.as_ref(), (true, true));
        let status = goes(change::remove(spot))?;
        let target = target.ok_or_else(Reply::nothing_there)?;
        self.take_out(writing, &target).await?;
        Ok(Reply::new(status))
    }

    /// Removes what is at `target`.
    async fn take_out(&self, writing: &Writing, target: &Target) -> Or<()> {
        let path = &target.path;
        let removed = writing.keeper.remove(path, target.is_folder()).await;
        if let Err(why) = removed {
            // Some of a folder may be gone, and what went wrong may be that
            // the thing is not there any more.
            self.shelf.again().await;
            return Err(failed(&format!("remove /{path}"), &why));
        }
        writing.locks.forget(path);
        self.shelf.change(Shelved::Cut(path.clone()));
        Ok(())
    }

    /// Moves or copies something.
    async fn bring(&self, request: &Request, moves: bool) -> Or<Reply> {
        let writing = self.writing.as_ref().ok_or_else(Reply::nothing_there)?;
        let to = request.destination()?;
        let over = !request
            .says("overwrite")
            .is_some_and(|said| said.trim().eq_ignore_ascii_case("f"));
        let empty = match request.says("depth").map(str::trim) {
            None => false,
            Some(depth) if depth.eq_ignore_ascii_case("infinity") => false,
            Some("0") if !moves => true,
            Some(_) => {
                return Err(refused(
                    "A folder is moved or copied with all that is in it.",
                ));
            }
        };
        let paths = [&request.asked.path, &to.path].map(String::clone);
        let same = overlap(&paths[0], &paths[1]);
        let paths = if same {
            vec![String::new()]
        } else {
            paths.to_vec()
        };
        let _mine = writing.busy.take(paths).await;

        let listing = self.shelf.current().await;
        let nothing = Reply::nothing_there;
        let source = listing.target(&request.asked.path).ok_or_else(nothing)?;
        // A link is moved itself, and what it leads to is copied.
        let source = if moves {
            source
        } else {
            source.followed(&listing)
        };
        if moves {
            let spot = request.spot(writing, &listing, Some(&source), (true, true));
            if spot.locked {
                return Err(Reply::locked());
            }
        }
        let target = listing.target(&to.path);
        let is_new = target.as_ref().is_some_and(|target| target.own.is_none());
        let mut spot = request.spot(writing, &listing, target.as_ref(), (is_new, true));
        // The conditions are about what is moved or copied.
        let from = request.spot(writing, &listing, Some(&source), (false, false));
        (spot.only, spot.held) = (from.only, from.held);
        let apart = target
            .as_ref()
            .is_none_or(|target| !overlap(&source.path, &target.path));
        let status = goes(change::bring(source.there(), spot, apart, over))?;
        let target = target.ok_or_else(nothing)?;
        target.can_be()?;

        let one_file = source.there() == There::File && target.there() == There::File;
        if target.own.is_some() && !one_file {
            self.take_out(writing, &target).await?;
        }
        let (from, path) = (&source.path, &target.path);
        let keeper = &writing.keeper;
        let is_folder = source.is_folder();
        let only_the_folder = empty && is_folder;
        let (brought, what) = if moves {
            (keeper.rename(from, path, is_folder).await, "move")
        } else if only_the_folder {
            (keeper.make_folder(path).await, "copy")
        } else {
            (keeper.copy(from, path, is_folder).await, "copy")
        };
        if let Err(why) = brought {
            // Some of a folder may be there already.
            self.shelf.again().await;
            return Err(failed(&format!("{what} /{from} to /{path}"), &why));
        }
        if moves {
            writing.locks.forget(from);
            self.shelf.change(Shelved::Cut(from.clone()));
        }
        if only_the_folder {
            self.shelf.change(Shelved::Made(path.clone()));
        } else if source.is_link() {
            self.shelf.again().await;
        } else {
            self.show(writing, path, is_folder).await;
        }
        Ok(Reply::new(status))
    }

    async fn lock(
        self: &Arc<Self>,
        writing: &Writing,
        request: Request,
        body: Incoming,
    ) -> Or<Reply> {
        let text = small(body).await?;
        let lasts = how_long(request.says("timeout"));
        let listing = self.shelf.current().await;
        if text.is_empty() {
            // One that is held is to last anew.
            let target = listing.target(&request.asked.path);
            let target = target.ok_or_else(Reply::nothing_there)?.followed(&listing);
            let lock = writing.locks.renew(&target.path, &request.shown, lasts);
            let lock = lock.ok_or_else(|| {
                Reply::text(
                    StatusCode::PRECONDITION_FAILED,
                    "The header `If` shows no lock on this.",
                )
            })?;
            return Ok(lock_given(StatusCode::OK, &lock));
        }
        let wanted = ask::wanted(&text)
            .ok_or_else(|| refused("What came with the request does not ask for a lock."))?;
        if wanted.shared {
            return Err(Reply::text(
                StatusCode::FORBIDDEN,
                "Only one client can hold a lock here. Ask for an exclusive one.",
            ));
        }
        let deep = match request.says("depth").map(str::trim) {
            Some("0") => false,
            None => true,
            Some(depth) if depth.eq_ignore_ascii_case("infinity") => true,
            Some(_) => {
                return Err(refused(
                    "A lock is on one thing, or on all that lies in it.",
                ));
            }
        };
        let is_there = listing
            .target(&request.asked.path)
            .is_some_and(|target| target.there() != There::Nothing);
        if is_there {
            let target = listing.target(&request.asked.path);
            let target = target.ok_or_else(Reply::nothing_there)?.followed(&listing);
            let spot = request.spot(writing, &listing, Some(&target), (false, deep));
            if spot.locked {
                return Err(Reply::locked());
            }
            goes(change::remove(spot))?;
            let lock = writing.locks.take(&target.path, deep, wanted.owner, lasts);
            let lock = lock.ok_or_else(Reply::locked)?;
            return Ok(lock_given(StatusCode::OK, &lock));
        }
        // What nobody has made yet is made, with nothing in it, so that no
        // one else can make it before the holder of the lock does.
        let desk = self.clone();
        self.through(async move {
            let Some(writing) = &desk.writing else {
                return Err(Reply::nothing_there());
            };
            let _mine = writing.busy.take(vec![request.asked.path.clone()]).await;
            let (target, _) = desk.may_save(writing, &request).await?;
            let room = writing.keeper.room(&target.path);
            let room = Arriving(room.map_err(|why| failed("take a file", &why))?);
            File::create_new(&room.0).map_err(|why| unwritten(&why))?;
            let lock = writing
                .locks
                .take(&target.path, deep, wanted.owner, lasts)
                .ok_or_else(Reply::locked)?;
            let status = StatusCode::CREATED;
            let kept = desk.keep(writing, &room, &target, status, None).await;
            if let Err(reply) = kept {
                writing.locks.release(&target.path, &lock.token);
                return Err(reply);
            }
            Ok(lock_given(status, &lock))
        })
        .await
    }

    async fn unlock(&self, writing: &Writing, request: &Request, body: Incoming) -> Or<Reply> {
        small(body).await?;
        let token = request.says("lock-token").map(str::trim);
        let token = token.and_then(|token| token.strip_prefix('<')?.strip_suffix('>'));
        let token = token.ok_or_else(|| refused("The header `Lock-Token` says which lock."))?;
        let listing = self.shelf.current().await;
        let target = listing.target(&request.asked.path);
        let target = target.ok_or_else(Reply::nothing_there)?.followed(&listing);
        if writing.locks.release(&target.path, token) {
            Ok(Reply::new(StatusCode::NO_CONTENT))
        } else {
            Err(Reply::text(
                StatusCode::CONFLICT,
                "There is no such lock on this.",
            ))
        }
    }

    /// Says of each property that is to be set that it cannot be: all that
    /// is known of a file is what the place knows of it.
    async fn set(&self, writing: &Writing, request: &Request, body: Incoming) -> Or<Reply> {
        let text = small(body).await?;
        let properties = ask::properties(&text)
            .ok_or_else(|| refused("What came with the request sets no properties."))?;
        let listing = self.shelf.current().await;
        let target = listing.target(&request.asked.path);
        let spot = request.spot(writing, &listing, target.as_ref(), (false, false));
        goes(change::remove(spot))?;
        Ok(folder::unset(&request.asked.path, &properties))
    }
}

fn lock_given(status: StatusCode, lock: &Lock) -> Reply {
    let reply = folder::lock_given(status, lock);
    match HeaderValue::try_from(format!("<{}>", lock.token)) {
        Ok(token) => reply.with(HeaderName::from_static("lock-token"), token),
        Err(_) => reply,
    }
}

/// The few lines that come with a request.
async fn small(body: Incoming) -> Or<String> {
    let all = reply::read_all(body)
        .await
        .ok_or_else(|| Reply::text(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large."))?;
    String::from_utf8(all).map_err(|_| refused("What came with the request is not UTF-8."))
}

fn unwritten(error: &std::io::Error) -> Reply {
    tracing::warn!("a file cannot be written while it arrives: {error}");
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded | ErrorKind::FileTooLarge => Reply::text(
            StatusCode::INSUFFICIENT_STORAGE,
            "There is no room for this file.",
        ),
        _ => Reply::new(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// Writes a file to `path` as it arrives.
async fn receive(mut body: Incoming, path: &Path, time: Option<Timestamp>) -> Or<()> {
    let (pieces, mut arriving) = mpsc::channel::<Bytes>(WAITING);
    let path = path.to_owned();
    let writing = tokio::task::spawn_blocking(move || {
        let mut file = File::create_new(path)?;
        while let Some(piece) = arriving.blocking_recv() {
            file.write_all(&piece)?;
        }
        if let Some(time) = time.and_then(moment) {
            file.set_modified(time)?;
        }
        Ok(())
    });
    let mut whole = true;
    loop {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        match frame {
            None => break,
            Some(Ok(frame)) => {
                if let Ok(piece) = frame.into_data()
                    && pieces.send(piece).await.is_err()
                {
                    // Writing went wrong, and says how below.
                    break;
                }
            }
            Some(Err(error)) => {
                tracing::debug!("a file was cut off on its way: {error}");
                whole = false;
                break;
            }
        }
    }
    drop(pieces);
    let written = writing.await.unwrap_or_else(|error| Err(error.into()));
    written.map_err(|error| unwritten(&error))?;
    if whole {
        Ok(())
    } else {
        Err(refused("The end of the file is missing."))
    }
}

fn moment(time: Timestamp) -> Option<SystemTime> {
    let seconds = Duration::from_secs(time.seconds.unsigned_abs());
    let at = if time.seconds < 0 {
        UNIX_EPOCH.checked_sub(seconds)
    } else {
        UNIX_EPOCH.checked_add(seconds)
    };
    at?.checked_add(Duration::from_nanos(time.nanos.into()))
}
