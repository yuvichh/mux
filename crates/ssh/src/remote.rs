//! A file or a folder on another machine, as a place to read from.

use crate::session::{Asked, Session};
use crate::shell::Shell;
use crate::wire::{self, Attrs, Kind, Named, Reply, Request, status};
use model::artifact::path::{depth, is_safe_target};
use model::artifact::{
    DigestKind, Entry, EntryKind, EntryMetadata, FileDigest, PERMISSION_BITS, Timestamp,
    is_part_name,
};
use model::filter::{Rules, Selection};
use model::mirror::TRASH;
use model::place::{
    Arrived, Capabilities, Description, Failure, Foreknown, Pending, Reader, Source,
};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::sync::Arc;
use tokio::process::Command;
use tokio::task::JoinSet;

/// The most directories that are being listed at one time.
const LISTED_AT_ONCE: usize = 16;

/// How the other machine is reached.
#[derive(Debug, Clone)]
pub struct Options {
    /// The program to run: `ssh`, unless another is to stand in for it. It
    /// is run as `ssh` is, and must carry SFTP on its input and output.
    pub program: OsString,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            program: "ssh".into(),
        }
    }
}

/// A file or a folder on a machine reached by SSH.
///
/// What it holds is looked at once, when it is found: every folder is
/// listed, and no file is read. A file that is then found to have another
/// size or another time when it is opened is reported as changed.
#[derive(Debug, Clone)]
pub struct Remote(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    session: Arc<Session>,
    /// The machine, for what is said of it.
    host: String,
    described: Description,
    /// Where each entry is on the other machine, and for a file, what was
    /// recorded of it.
    found: Vec<Found>,
    skipped: usize,
    unfinished: usize,
}

/// One entry as it was found.
#[derive(Debug, Clone)]
struct Found {
    /// Its path there, from the root.
    path: String,
    attrs: Attrs,
}

impl Remote {
    /// Reaches `host` with the system's `ssh`, and looks at what is at
    /// `path` there. A path that does not begin with `/` is read from the
    /// home folder, and an empty one is the home folder.
    ///
    /// `host` is whatever `ssh` takes: a name, an address, `user@host`, or
    /// a host of the user's SSH configuration. Keys, agents, jump hosts and
    /// a password typed at the terminal work as they do for `ssh`.
    ///
    /// # Errors
    ///
    /// Returns a failure if the machine cannot be reached or does not
    /// offer SFTP, if nothing is at the path, or if what is there cannot
    /// be listed.
    pub async fn find(
        host: &str,
        port: Option<u16>,
        path: &str,
        options: &Options,
    ) -> Result<Self, Failure> {
        let session = reach(host, port, options).await?;
        Self::over(session, host, path).await
    }

    /// List the selected entries without opening excluded directories.
    ///
    /// # Errors
    ///
    /// As for [`Self::find`] on the selected paths.
    pub async fn find_filtered(
        host: &str,
        port: Option<u16>,
        path: &str,
        options: &Options,
        selection: &mut Selection,
    ) -> Result<Self, Failure> {
        let session = reach(host, port, options).await?;
        Self::over_filtered(session, host, path, selection).await
    }

    /// Looks at what is at `path` in a conversation that has begun.
    pub(crate) async fn over(
        session: Arc<Session>,
        host: &str,
        path: &str,
    ) -> Result<Self, Failure> {
        Self::over_filtered(session, host, path, &mut Selection::default()).await
    }

    pub(crate) async fn over_filtered(
        session: Arc<Session>,
        host: &str,
        path: &str,
        selection: &mut Selection,
    ) -> Result<Self, Failure> {
        let place = format!("{host}:{path}");
        let asked = if path.is_empty() { "." } else { path };
        let root = realpath(&session, asked, &place).await?;
        let attrs = match session
            .ask(&Request::Stat(root.as_bytes()))
            .answer()
            .await?
        {
            Reply::Attrs(attrs) => attrs,
            other => return Err(refused(&other, &place)),
        };
        let name = root.rsplit('/').find(|part| !part.is_empty());
        let Some(name) = name.map(str::to_owned) else {
            return Err(Failure::Fatal(format!(
                "{place} is the root of the machine, which has no name to be copied under. Name a folder in it."
            )));
        };

        let mut listed = Listing::default();
        let kind = match attrs.kind() {
            Kind::Directory => EntryKind::Directory,
            Kind::File => EntryKind::File {
                size: size_of(&attrs, &place)?,
            },
            Kind::Link | Kind::Other => {
                return Err(Failure::Fatal(format!(
                    "{place} is neither a file nor a folder"
                )));
            }
        };
        let is_folder = kind == EntryKind::Directory;
        listed.entries.push((
            String::new(),
            kind,
            Found {
                path: root.clone(),
                attrs,
            },
        ));
        if is_folder {
            listed.walk(&session, &root, host, selection).await?;
        }
        Ok(Self::of(session, host, name, listed))
    }

    /// Looks at what lies in one folder, `inside` in the folder at `root`,
    /// and in none of the folders in it. Those are found as if they were
    /// empty. The folders on the way to it are entries too, and nothing is
    /// known of those but that they are there. Also gives which entry the
    /// folder is.
    pub(crate) async fn look_into(
        session: Arc<Session>,
        host: &str,
        root: &str,
        inside: &str,
    ) -> Result<(Self, usize), Failure> {
        let root = if root.is_empty() { "." } else { root };
        let at = if inside.is_empty() {
            root.to_owned()
        } else {
            format!("{}/{inside}", root.trim_end_matches('/'))
        };
        let place = format!("{host}:{at}");
        // The place itself may be named by a link that leads to it.
        let asked = session.ask(&if inside.is_empty() {
            Request::Stat(at.as_bytes())
        } else {
            Request::Lstat(at.as_bytes())
        });
        let wanted = Wanted::default();
        let (found, listed) = tokio::join!(
            asked.answer(),
            list(&session, inside, &at, host, &wanted, &[])
        );
        let attrs = match found? {
            Reply::Attrs(attrs) if attrs.kind() == Kind::Directory => attrs,
            Reply::Attrs(_) => return Err(Failure::Changed(format!("{place} is no folder"))),
            other => return Err(refused(&other, &place)),
        };
        let mut listed = listed?;
        let above =
            std::iter::once("").chain(inside.match_indices('/').map(|(at, _)| &inside[..at]));
        for path in above.filter(|path| *path != inside) {
            let found = Found {
                path: format!("{root}/{path}"),
                attrs: Attrs::default(),
            };
            let folder = (path.to_owned(), EntryKind::Directory, found);
            listed.entries.push(folder);
        }
        let found = Found { path: at, attrs };
        let folder = (inside.to_owned(), EntryKind::Directory, found);
        listed.entries.push(folder);
        // Nobody asks what the place is called.
        let found = Self::of(session, host, "place".to_owned(), listed);
        let mut entries = found.0.described.entries.iter();
        let folder = entries.position(|(entry, _)| entry.path == inside);
        Ok((found, folder.unwrap_or_default()))
    }

    /// What was listed over `session`, in the order of the paths.
    fn of(session: Arc<Session>, host: &str, name: String, mut listed: Listing) -> Self {
        listed.entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut described = Description {
            name,
            entries: Vec::with_capacity(listed.entries.len()),
            known: Vec::with_capacity(listed.entries.len()),
        };
        let mut found = Vec::with_capacity(listed.entries.len());
        for (path, kind, at) in listed.entries {
            described.known.push(known(&kind, &at.attrs));
            described.entries.push((
                Entry {
                    path,
                    kind: kind.clone(),
                },
                recorded(&kind, &at.attrs),
            ));
            found.push(at);
        }
        Self(Arc::new(Inner {
            session,
            host: host.to_owned(),
            described,
            found,
            skipped: listed.skipped,
            unfinished: listed.unfinished,
        }))
    }

    pub(crate) fn root(&self) -> &str {
        &self.0.found[0].path
    }

    /// How many things were left out: devices, sockets and the like, links
    /// that point outside the folder, and files that a copy by mux never
    /// finished.
    pub fn skipped(&self) -> usize {
        self.0.skipped
    }

    /// How many skipped entries were regular part files left by mux.
    pub fn unfinished(&self) -> usize {
        self.0.unfinished
    }

    /// The place on the other machine that entry `file` is, for what is
    /// said of it.
    fn named(&self, file: usize) -> String {
        let path = self
            .0
            .found
            .get(file)
            .map_or("", |found| found.path.as_str());
        format!("{}:{path}", self.0.host)
    }
}

/// Begins a conversation with `host`, by the system's `ssh`.
pub(crate) async fn reach(
    host: &str,
    port: Option<u16>,
    options: &Options,
) -> Result<Arc<Session>, Failure> {
    let mut program = command(port, options);
    // After `--` nothing is read as an option, whatever the host is.
    program.args(["-s", "--", host, "sftp"]);
    Session::run(program, host, Some(Shell::of(host, port, options))).await
}

/// `ssh`, that is yet to be told which machine is meant and what to do there.
pub(crate) fn command(port: Option<u16>, options: &Options) -> Command {
    let mut program = Command::new(&options.program);
    // What OpenSSH's own `sftp` passes: nothing but this conversation
    // goes over the connection, and no terminal is asked for.
    program.args([
        "-x",
        "-oForwardAgent=no",
        "-oPermitLocalCommand=no",
        "-oClearAllForwardings=yes",
        "-oRemoteCommand=none",
        "-oRequestTTY=no",
        // A machine that is gone without a word is noticed after two
        // minutes. Otherwise whoever waits for it waits for a quarter of
        // an hour.
        "-oServerAliveInterval=30",
        "-oServerAliveCountMax=4",
    ]);
    if let Some(port) = port {
        program.arg("-p").arg(port.to_string());
    }
    program
}

/// What is recorded of an entry, as a manifest records it.
fn recorded(kind: &EntryKind, attrs: &Attrs) -> EntryMetadata {
    match kind {
        // A link's own permissions and time mean nothing and are not
        // restored, so they are recorded the same everywhere.
        EntryKind::Symlink { .. } => EntryMetadata {
            mode: PERMISSION_BITS,
            modified: None,
        },
        EntryKind::File { .. } | EntryKind::Directory => EntryMetadata {
            mode: attrs
                .mode
                .map_or(PERMISSION_BITS, |mode| (mode & 0o777) as u16),
            modified: attrs.modified.map(|seconds| Timestamp {
                seconds: i64::from(seconds),
                nanos: 0,
            }),
        },
    }
}

/// What tells one version of a file from another: its size and the time it
/// was last changed. Nothing, for a file whose time the server does not
/// give, and such a file is begun again if a copy of it is cut off.
fn known(kind: &EntryKind, attrs: &Attrs) -> Foreknown {
    let validator = match (kind, attrs.size, attrs.modified) {
        (EntryKind::File { .. }, Some(size), Some(modified)) => {
            [&size.to_le_bytes()[..], &modified.to_le_bytes()].concat()
        }
        _ => Vec::new(),
    };
    Foreknown {
        validator,
        digest: None,
        hint: None,
    }
}

fn size_of(attrs: &Attrs, place: &str) -> Result<u64, Failure> {
    attrs.size.ok_or_else(|| {
        Failure::Fatal(format!(
            "the other machine does not say how large {place} is"
        ))
    })
}

/// A name or a path of the other machine, as text.
fn text(bytes: Vec<u8>, place: &str) -> Result<String, Failure> {
    String::from_utf8(bytes).map_err(|odd| {
        let shown = String::from_utf8_lossy(odd.as_bytes()).into_owned();
        Failure::Fatal(format!(
            "{place} holds the name {shown:?}, which is not UTF-8 and cannot be copied"
        ))
    })
}

/// What an answer that is not what was asked for means.
fn refused(reply: &Reply, place: &str) -> Failure {
    match reply {
        Reply::Status { code, .. } if *code == status::NO_SUCH_FILE => {
            Failure::Absent(format!("nothing is at {place}"))
        }
        Reply::Status { code, .. } if *code == status::PERMISSION_DENIED => {
            Failure::Fatal(format!("{place} may not be read: permission was denied"))
        }
        Reply::Status { message, .. } if !message.is_empty() => {
            Failure::Fatal(format!("{place} could not be read: {message}"))
        }
        Reply::Status { code, .. } => Failure::Fatal(format!(
            "{place} could not be read: the other machine answered {code}"
        )),
        _ => Failure::Corrupt(format!(
            "the other machine answered a question about {place} with something else"
        )),
    }
}

/// What a folder on the other machine holds, as it is found.
#[derive(Debug, Default)]
struct Listing {
    /// Each entry: its path in the tree, what it is, and where it is.
    entries: Vec<(String, EntryKind, Found)>,
    /// Subdirectories to recurse into, with their canonical ancestor chain.
    subdirs: Vec<Folder>,
    excluded: Vec<String>,
    /// What no copy can hold.
    leftovers: Vec<String>,
    skipped: usize,
    unfinished: usize,
}

/// A directory still to be listed: its path in the tree, where it is, and
/// canonical ancestors when following symbolic links.
type Folder = (String, String, Vec<String>);

fn modified_ts(attrs: &Attrs) -> Option<Timestamp> {
    attrs.modified.map(|seconds| Timestamp {
        seconds: i64::from(seconds),
        nanos: 0,
    })
}

impl Listing {
    /// Lists the folder at `root` and every folder in it, several at a
    /// time.
    async fn walk(
        &mut self,
        session: &Arc<Session>,
        root: &str,
        host: &str,
        selection: &mut Selection,
    ) -> Result<(), Failure> {
        let follow = selection.follow_links;
        let initial = if follow {
            vec![root.to_owned()]
        } else {
            Vec::new()
        };
        let mut waiting: Vec<Folder> = vec![(String::new(), root.to_owned(), initial)];
        let mut listing = JoinSet::new();
        loop {
            while listing.len() < LISTED_AT_ONCE {
                let Some((path, at, ancestors)) = waiting.pop() else {
                    break;
                };
                let (session, host) = (session.clone(), host.to_owned());
                let rules = selection.rules.clone();
                let all = selection.leftovers.is_some();
                listing.spawn(async move {
                    let wanted = Wanted { rules, follow, all };
                    list(&session, &path, &at, &host, &wanted, &ancestors).await
                });
            }
            let Some(listed) = listing.join_next().await else {
                return Ok(());
            };
            let listed =
                listed.map_err(|e| Failure::Fatal(format!("listing was cut short: {e}")))??;
            selection.excluded.extend(listed.excluded);
            for path in &listed.leftovers {
                selection.leave_over(path);
            }
            self.skipped += listed.skipped;
            self.unfinished += listed.unfinished;
            let mut folders = listed.subdirs;
            folders.retain(|(path, ..)| selection.looks_into(path));
            waiting.extend(folders);
            self.entries.extend(listed.entries);
        }
    }
}

/// What a folder is listed for.
#[derive(Default)]
struct Wanted {
    rules: Rules,
    /// Links are followed.
    follow: bool,
    /// What earlier syncs took away is part of it.
    all: bool,
}

/// Lists one directory: `at` on the other machine, `path` in the tree.
async fn list(
    session: &Session,
    path: &str,
    at: &str,
    host: &str,
    wanted: &Wanted,
    ancestors: &[String],
) -> Result<Listing, Failure> {
    let (rules, follow_links) = (&wanted.rules, wanted.follow);
    let place = format!("{host}:{at}");
    let names = directory_entries(session, at, &place).await?;
    let mut listed = Listing::default();
    for Named { name, mut attrs } in names {
        if name == b"." || name == b".." {
            continue;
        }
        // What a sync took away from this folder is not part of what the
        // folder holds.
        if path.is_empty() && name == TRASH.as_bytes() && !wanted.all {
            continue;
        }
        let name = text(name, &place)?;
        let inside = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}/{name}")
        };
        let there = format!("{}/{name}", at.trim_end_matches('/'));
        let mut followed_real: Option<String> = None;
        if follow_links && attrs.kind() == Kind::Link {
            if rules.excludes(&inside, true) && rules.excludes(&inside, false) {
                listed.excluded.push(inside);
                continue;
            }
            let (resolved, real) = resolve_link(session, host, &there).await?;
            attrs = resolved;
            followed_real = real;
        }
        if rules.excludes(&inside, attrs.kind() == Kind::Directory) {
            listed.excluded.push(inside);
            continue;
        }
        // A part file is mux's own unfinished work, and no manifest may
        // name one.
        if is_part_name(&name) {
            listed.skipped += 1;
            listed.unfinished += usize::from(attrs.kind() == Kind::File);
            listed.leftovers.push(inside);
            continue;
        }
        // Anything else is a device, a socket or a pipe, and a link is
        // kept only if it stays inside the folder.
        let kind = match attrs.kind() {
            Kind::Directory => {
                let next_ancestors = if follow_links {
                    let canon = followed_real.unwrap_or_else(|| {
                        let base = ancestors.last().map_or(at, String::as_str);
                        format!("{}/{name}", base.trim_end_matches('/'))
                    });
                    if ancestors.contains(&canon) {
                        return Err(Failure::Fatal(format!(
                            "{host}:{there} is a symbolic link loop. Remove the cycle or omit --copy-links."
                        )));
                    }
                    let mut next = ancestors.to_vec();
                    next.push(canon);
                    next
                } else {
                    Vec::new()
                };
                listed
                    .subdirs
                    .push((inside.clone(), there.clone(), next_ancestors));
                Some(EntryKind::Directory)
            }
            Kind::File => {
                let size = size_of(&attrs, &format!("{host}:{there}"))?;
                if rules.excludes_file(size, modified_ts(&attrs)) {
                    listed.excluded.push(inside);
                    continue;
                }
                Some(EntryKind::File { size })
            }
            Kind::Link => target(session, &there, &inside)
                .await?
                .map(|target| EntryKind::Symlink { target }),
            Kind::Other => None,
        };
        let Some(kind) = kind else {
            listed.skipped += 1;
            listed.leftovers.push(inside);
            continue;
        };
        listed
            .entries
            .push((inside, kind, Found { path: there, attrs }));
    }
    Ok(listed)
}

pub(crate) async fn directory_entries(
    session: &Session,
    at: &str,
    place: &str,
) -> Result<Vec<Named>, Failure> {
    let handle = match session
        .ask(&Request::Opendir(at.as_bytes()))
        .answer()
        .await?
    {
        Reply::Handle(handle) => Opened { session, handle },
        other => return Err(refused(&other, place)),
    };
    let mut names = Vec::new();
    loop {
        match session
            .ask(&Request::Readdir(&handle.handle))
            .answer()
            .await?
        {
            Reply::Name(more) => names.extend(more),
            Reply::Status { code, .. } if code == status::EOF => return Ok(names),
            other => return Err(refused(&other, place)),
        }
    }
}

/// Return the target metadata and, for a directory, its canonical name.
async fn resolve_link(
    session: &Session,
    host: &str,
    there: &str,
) -> Result<(Attrs, Option<String>), Failure> {
    let place = format!("{host}:{there}");
    let attrs = match session
        .ask(&Request::Stat(there.as_bytes()))
        .answer()
        .await?
    {
        Reply::Attrs(resolved) => resolved,
        Reply::Status { code, .. } if code == status::NO_SUCH_FILE => {
            return Err(Failure::Fatal(format!(
                "{place} is a broken symbolic link. Fix its target or omit --copy-links."
            )));
        }
        other => return Err(refused(&other, &place)),
    };
    if attrs.kind() != Kind::Directory {
        return Ok((attrs, None));
    }
    Ok((attrs, Some(realpath(session, there, &place).await?)))
}

pub(crate) async fn realpath(
    session: &Session,
    path: &str,
    place: &str,
) -> Result<String, Failure> {
    match session
        .ask(&Request::Realpath(path.as_bytes()))
        .answer()
        .await?
    {
        Reply::Name(mut names) if names.len() == 1 => text(names.remove(0).name, place),
        other => Err(refused(&other, place)),
    }
}

/// Where the link at `there` points, if its target stays inside the tree.
/// `inside` is the link's own path in the tree.
async fn target(session: &Session, there: &str, inside: &str) -> Result<Option<String>, Failure> {
    let read = session
        .ask(&Request::Readlink(there.as_bytes()))
        .answer()
        .await?;
    let Reply::Name(mut names) = read else {
        return Ok(None);
    };
    let Some(Ok(target)) = names.pop().map(|named| String::from_utf8(named.name)) else {
        return Ok(None);
    };
    Ok(is_safe_target(target.as_bytes(), depth(inside.as_bytes())).then_some(target))
}

/// A file or a directory that is open on the other machine. It is let go
/// of there when it is let go of here.
#[derive(Debug)]
struct Opened<'a> {
    session: &'a Session,
    handle: Vec<u8>,
}

impl Drop for Opened<'_> {
    fn drop(&mut self) {
        self.session.send(&Request::Close(&self.handle));
    }
}

impl Source for Remote {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: true,
            // Every request is a packet of the one connection.
            multiplexed: true,
            near: false,
        }
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(std::future::ready(Ok(self.0.described.clone())))
    }

    fn digest(&self, file: usize, kind: DigestKind) -> Pending<'_, Option<FileDigest>> {
        Box::pin(async move {
            let Some(found) = self.0.found.get(file) else {
                return Ok(None);
            };
            let session = &self.0.session;
            Ok(session.digest(&found.path, &found.attrs, kind).await)
        })
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        Box::pin(async move {
            let inner = &self.0;
            let place = self.named(file);
            let entry = inner.described.entries.get(file).zip(inner.found.get(file));
            let Some((
                (
                    Entry {
                        kind: EntryKind::File { size },
                        ..
                    },
                    _,
                ),
                found,
            )) = entry
            else {
                return Err(Failure::Absent(format!("{place} is not a file")));
            };
            if offset.checked_add(len).is_none_or(|end| end > *size) {
                return Err(Failure::Absent(format!(
                    "{place} is a file of {size} bytes"
                )));
            }
            let opened = inner.session.ask(&Request::Open(found.path.as_bytes()));
            let handle = match opened.answer().await? {
                Reply::Handle(handle) => handle,
                Reply::Status { code, .. } if code == status::NO_SUCH_FILE => {
                    return Err(changed(&place));
                }
                other => return Err(refused(&other, &place)),
            };
            let file = OpenFile {
                session: inner.session.clone(),
                handle,
            };
            // The file that is open is the one that was looked at, or the
            // bytes of two versions would be put together.
            let now = match inner
                .session
                .ask(&Request::Fstat(&file.handle))
                .answer()
                .await?
            {
                Reply::Attrs(now) => now,
                other => return Err(refused(&other, &place)),
            };
            if now.size != found.attrs.size || now.modified != found.attrs.modified {
                return Err(changed(&place));
            }
            let reader: Box<dyn Reader> = Box::new(Ranged {
                file,
                place,
                asked: VecDeque::new(),
                rest: Vec::new(),
                at: offset,
                end: offset + len,
            });
            Ok(reader)
        })
    }
}

fn changed(place: &str) -> Failure {
    Failure::Changed(format!("{place} has changed since the copy began"))
}

/// A file that is open on the other machine, for as long as it is read.
#[derive(Debug)]
struct OpenFile {
    session: Arc<Session>,
    handle: Vec<u8>,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        self.session.send(&Request::Close(&self.handle));
    }
}

/// How far ahead of whoever reads a file it is asked for. What `ssh` lets the
/// other machine send before it has taken it in is no more.
const AHEAD: u64 = 2 << 20;

/// The bytes of one file from where it was opened to where it was opened
/// to, read in order.
#[derive(Debug)]
struct Ranged {
    file: OpenFile,
    place: String,
    /// What was asked for and is not read yet, in order.
    asked: VecDeque<Piece>,
    /// The bytes that came with the last that was read, and are not part of
    /// it.
    rest: Vec<u8>,
    /// How far it is asked for.
    at: u64,
    /// How far it was opened.
    end: u64,
}

/// Bytes that are on their way.
#[derive(Debug)]
struct Piece {
    offset: u64,
    len: u32,
    asked: Asked,
}

impl Ranged {
    fn ask(&self, offset: u64, len: u32) -> Asked {
        self.file.session.ask(&Request::Read {
            handle: &self.file.handle,
            offset,
            len,
        })
    }

    /// How many bytes are left of what it was opened for.
    fn left(&self) -> u64 {
        let asked: u64 = self.asked.iter().map(|piece| u64::from(piece.len)).sum();
        self.end - self.at + asked + self.rest.len() as u64
    }

    /// Asks for what is not asked for yet of the next `len` bytes, and of
    /// those that are read after them.
    fn go_ahead(&mut self, len: u32) {
        let far = self.end - self.left() + u64::from(len) + AHEAD;
        while self.at < far.min(self.end) {
            let len = u64::from(wire::READ_SIZE).min(self.end - self.at);
            let len = u32::try_from(len).unwrap_or(wire::READ_SIZE);
            let asked = self.ask(self.at, len);
            self.asked.push_back(Piece {
                offset: self.at,
                len,
                asked,
            });
            self.at += u64::from(len);
        }
    }

    /// The bytes of `piece`, once they are here. A server may give fewer than
    /// it was asked for, and is then asked for the rest.
    async fn bytes(&self, piece: Piece, arrived: &Arrived) -> Result<Vec<u8>, Failure> {
        let (mut asked, len) = (piece.asked, piece.len as usize);
        let mut read = Vec::new();
        loop {
            let data = match asked.answer().await? {
                Reply::Data(data) if !data.is_empty() && data.len() <= len - read.len() => data,
                Reply::Data(_) => {
                    return Err(Failure::Corrupt(format!(
                        "the other machine sent bytes of {} that were not asked for",
                        self.place
                    )));
                }
                // The file ends before the size it was found with.
                Reply::Status { code, .. } if code == status::EOF => {
                    return Err(changed(&self.place));
                }
                other => return Err(refused(&other, &self.place)),
            };
            arrived.add(data.len());
            if read.is_empty() {
                read = data;
            } else {
                read.extend_from_slice(&data);
            }
            let missing = u32::try_from(len - read.len()).unwrap_or(0);
            if missing == 0 {
                return Ok(read);
            }
            asked = self.ask(piece.offset + read.len() as u64, missing);
        }
    }
}

impl Reader for Ranged {
    /// All of what is asked for is on its way at once, and what is read next,
    /// so that the answers come one after another without a wait between them.
    fn read<'a>(&'a mut self, len: u32, arrived: &'a Arrived) -> Pending<'a, Vec<u8>> {
        Box::pin(async move {
            if u64::from(len) > self.left() {
                return Err(Failure::Fatal(format!(
                    "{} was opened for fewer bytes than are read from it",
                    self.place
                )));
            }
            self.go_ahead(len);
            let len = len as usize;
            let mut read = Vec::with_capacity(len);
            read.append(&mut self.rest);
            while read.len() < len {
                let Some(piece) = self.asked.pop_front() else {
                    return Err(changed(&self.place));
                };
                read.append(&mut self.bytes(piece, arrived).await?);
            }
            self.rest = read.split_off(len);
            Ok(read)
        })
    }
}
