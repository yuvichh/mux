//! What is in a mount, and what is done to it.
//!
//! A file that is written to is a draft: a file of this machine that has all
//! of it. When it is saved is decided in [`model::draft`], and what is
//! called what in [`model::listing::numbered`]. Here it is carried out.

use super::ahead::{Ahead, Piece, Readers};
use super::looks::{Look, RENEWED, Walk};
use crate::io as fs_io;
use fuser::Errno;
use model::artifact::{EntryKind, EntryMetadata, PERMISSION_BITS, is_safe_component};
use model::draft::{self, Draft, Moment, Step};
use model::keeper::{Keeper, Looker, Manner, Shown};
use model::listing::nested::{Nested, leads_down};
use model::listing::numbered::{Going, Numbered, Numbering, ROOT};
use model::place::{Failure, Room, Source};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Instant, SystemTime};
use tokio::sync::{Notify, RwLock, Semaphore};

/// What came of something, or how the system is told that nothing did.
pub(super) type Done<T> = Result<T, Errno>;

pub(super) struct Files {
    now: Mutex<Now>,
    freed: Notify,
    /// What looks into the folders of the place. Without it, all that is in
    /// the place is known from the beginning and does not change.
    pub(super) looker: Option<Arc<dyn Looker>>,
    pub(super) manner: Manner,
    /// What changes the place, if it may be changed.
    keeper: Option<Arc<dyn Keeper>>,
    readers: Arc<Readers>,
    /// What folders are looked into again with while they are shown.
    pub(super) renewed: Semaphore,
}

pub(super) struct Now {
    pub(super) all: Numbered<Held>,
    /// The entries that something is being done to.
    pub(super) busy: Vec<usize>,
    /// What lay in each folder that somebody reads, when they began to.
    read: HashMap<u64, Vec<usize>>,
    next: u64,
    /// Who goes from folder to folder, the last that moved last.
    pub(super) walks: Vec<Walk>,
    /// How many folders are looked into ahead of them right now.
    pub(super) ahead: usize,
}

/// What is kept with an entry.
#[derive(Default)]
pub(super) struct Held {
    /// Where its bytes come from, and which of the files there it is.
    origin: Option<(Arc<dyn Source>, usize)>,
    /// What is read of that, as long as it is open.
    pub(super) ahead: Option<Arc<Ahead>>,
    /// The last that was read of it before it became longer.
    before: Option<Piece>,
    pub(super) draft: Option<Arc<Written>>,
    /// How many times it is open, and how many of these to be written to.
    open: usize,
    pub(super) writes: usize,
    /// When it was put there through the mount, if it was.
    pub(super) put: Option<Instant>,
    /// What is known of it if it is a folder.
    pub(super) look: Look,
}

/// A file that is written to.
pub(super) struct Written {
    file: File,
    room: Mutex<String>,
    is: Mutex<Draft>,
    /// Held by whoever writes to it, and by whoever saves it alone, so that
    /// what is saved is no half of anything. It says whether the draft can
    /// still be written to.
    goes_on: RwLock<bool>,
}

/// What a system wants to know of an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Facts {
    pub(super) number: usize,
    pub(super) kind: Kind,
    pub(super) size: u64,
    pub(super) mode: u16,
    pub(super) modified: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Folder,
    File,
    Link,
}

/// Entries that nobody else does anything to for as long as this is there.
struct Taken<'a> {
    files: &'a Files,
    entries: Vec<usize>,
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let mut now = self.files.now();
        for entry in &self.entries {
            if let Some(at) = now.busy.iter().position(|busy| busy == entry) {
                now.busy.swap_remove(at);
            }
        }
        drop(now);
        self.files.freed.notify_waiters();
    }
}

pub(super) fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether an entry that is not in the place, or not any more, is still of
/// use to somebody.
pub(super) fn stays(held: &Held) -> bool {
    held.open > 0 || held.draft.is_some()
}

/// Notes that the entries of a listing are to be read from `source`. Whoever
/// reads one that is what it was goes on as before.
pub(super) fn hold(source: &Arc<dyn Source>) -> impl FnMut(&mut Held, usize, bool) + use<> {
    let source = source.clone();
    move |held, entry, is_same| {
        held.origin = Some((source.clone(), entry));
        if !is_same {
            held.before = held.ahead.take().and_then(|ahead| ahead.last_read());
        }
    }
}

impl Held {
    /// Where its bytes are is not known any more.
    fn is_lost(&mut self) {
        self.origin = None;
        self.ahead = None;
        self.before = None;
    }
}

/// How the system is told of a failure. Why is for whoever runs mux.
pub(super) fn told(doing: &str, path: &str, failure: &Failure) -> Errno {
    tracing::warn!("cannot {doing} /{path}: {failure}");
    match failure {
        Failure::Absent(_) => Errno::ENOENT,
        _ => Errno::EIO,
    }
}

fn unwritten(error: &io::Error) -> Errno {
    error.raw_os_error().map_or(Errno::EIO, Errno::from_i32)
}

impl Written {
    fn read(&self, offset: u64, size: u32) -> Done<Vec<u8>> {
        let mut bytes = vec![0; size as usize];
        let mut filled = 0;
        while filled < bytes.len() {
            let at = offset + filled as u64;
            match self.file.read_at(&mut bytes[filled..], at) {
                Ok(0) => break,
                Ok(more) => filled += more,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(unwritten(&error)),
            }
        }
        bytes.truncate(filled);
        Ok(bytes)
    }

    fn is(&self) -> Draft {
        *locked(&self.is)
    }

    fn room(&self) -> String {
        locked(&self.room).clone()
    }

    /// Nothing is to come of it any more. Whoever has it open can go on.
    fn throw_away(&self) {
        locked(&self.is).gone = true;
        // It is not there any more if it was saved by moving it.
        let _ = std::fs::remove_file(self.room());
    }

    fn write(&self, offset: u64, data: &[u8]) -> Done<()> {
        let written = self.file.write_all_at(data, offset);
        // Some of it may be there even if not all is.
        locked(&self.is).written = true;
        written.map_err(|error| unwritten(&error))
    }
}

impl Files {
    pub(super) fn new(
        nested: &Nested,
        source: &Arc<dyn Source>,
        looker: Option<Arc<dyn Looker>>,
        keeper: Option<Arc<dyn Keeper>>,
    ) -> Self {
        let mut all: Numbered<Held> = Numbered::of(nested, &mut hold(source));
        if let Some(root) = all.get_mut(ROOT) {
            root.held.look = Look::is_known();
        }
        let as_it_is = Manner {
            in_place: false,
            has_folders: true,
        };
        Self {
            now: Mutex::new(Now {
                all,
                busy: Vec::new(),
                read: HashMap::new(),
                next: 0,
                walks: Vec::new(),
                ahead: 0,
            }),
            freed: Notify::new(),
            manner: looker.as_ref().map_or(as_it_is, |it| it.manner()),
            renewed: Semaphore::new(RENEWED),
            looker,
            keeper,
            readers: Arc::default(),
        }
    }

    pub(super) fn now(&self) -> MutexGuard<'_, Now> {
        locked(&self.now)
    }

    /// Whether anything may be changed.
    pub(super) fn changes(&self) -> bool {
        self.keeper.is_some()
    }

    /// How much room the place has, as far as it says so. `None` if nothing
    /// is written to it.
    pub(super) async fn space(&self) -> Option<Room> {
        let space = self.keeper.as_ref()?.space().await;
        Some(space.unwrap_or_else(|failure| {
            tracing::debug!("cannot tell how much room there is: {failure}");
            Room::default()
        }))
    }

    /// Whether somebody has a file open that is not saved yet.
    pub(super) fn is_written_to(&self) -> bool {
        let now = self.now();
        let mut numbers = now.all.numbers();
        numbers.any(|number| {
            let held = now.all.get(number).map(|entry| &entry.held);
            held.is_some_and(|held| held.open > 0 && held.draft.is_some())
        })
    }

    fn keeper(&self) -> Done<&dyn Keeper> {
        self.keeper.as_deref().ok_or(Errno::EROFS)
    }

    /// Waits until nothing is done to `entries`, to what lies in them, or to
    /// what they lie in.
    async fn take(&self, entries: Vec<usize>) -> Taken<'_> {
        loop {
            let mut freed = pin!(self.freed.notified());
            freed.as_mut().enable();
            {
                let mut now = self.now();
                let all = &now.all;
                let is_free = |entry: usize| {
                    let mut busy = now.busy.iter();
                    !busy.any(|&busy| all.is_within(entry, busy) || all.is_within(busy, entry))
                };
                if entries.iter().all(|&entry| is_free(entry)) {
                    now.busy.extend(&entries);
                    return Taken {
                        files: self,
                        entries,
                    };
                }
            }
            freed.await;
        }
    }

    pub(super) fn facts(&self, number: usize) -> Done<Facts> {
        self.now().facts(number)
    }

    /// As [`Self::facts`], once it is known what they are by now.
    pub(super) async fn facts_now(self: &Arc<Self>, number: usize) -> Done<Facts> {
        let folder = {
            let now = self.now();
            let entry = now.all.get(number).ok_or(Errno::ENOENT)?;
            entry.folder().filter(|_| entry.held.draft.is_none())
        };
        if let Some(folder) = folder {
            // Whoever has something open still has it if the folder is gone.
            let _ = self.up_to_date(folder).await;
        }
        self.facts(number)
    }

    /// What lies in `folder` under `name` by now.
    pub(super) async fn find_now(self: &Arc<Self>, folder: usize, name: &str) -> Done<Facts> {
        self.up_to_date(folder).await?;
        self.find(folder, name)
    }

    /// What lies in `folder` under `name`.
    pub(super) fn find(&self, folder: usize, name: &str) -> Done<Facts> {
        let now = self.now();
        let found = now.all.child(folder, name).ok_or(Errno::ENOENT)?;
        now.facts(found)
    }

    /// Where a link leads, as it is written. One that could lead out of the
    /// mount is not followed.
    pub(super) fn target(&self, number: usize) -> Done<String> {
        let now = self.now();
        let Some(EntryKind::Symlink { target }) = now.all.get(number).map(|entry| &entry.kind)
        else {
            return Err(Errno::EINVAL);
        };
        let path = now.all.path(number).ok_or(Errno::ENOENT)?;
        if !leads_down(target, path.split('/').count()) {
            tracing::warn!("link /{path} is not followed: {target} may lead out of the mount");
            return Err(Errno::EACCES);
        }
        Ok(target.clone())
    }

    /// Begins to read a folder. Whoever does sees what lies in it now, also
    /// if they remove one thing after another on the way.
    pub(super) async fn open_folder(self: &Arc<Self>, folder: usize) -> Done<u64> {
        self.up_to_date(folder).await?;
        let handle = self.begin_folder(folder)?;
        self.walk(folder);
        Ok(handle)
    }

    fn begin_folder(&self, folder: usize) -> Done<u64> {
        let mut now = self.now();
        let entry = now.all.get(folder).ok_or(Errno::ENOENT)?;
        if entry.kind != EntryKind::Directory {
            return Err(Errno::ENOTDIR);
        }
        let above = entry.folder().unwrap_or(folder);
        let mut lies = vec![folder, above];
        lies.extend(entry.children());
        let handle = now.next;
        now.next += 1;
        now.read.insert(handle, lies);
        Ok(handle)
    }

    /// Goes on reading a folder after the first `past` things in it, until
    /// `take` has enough. It is told how many are read with each.
    pub(super) fn read_folder(
        &self,
        handle: u64,
        past: u64,
        take: &mut dyn FnMut(u64, usize, Kind, &str) -> bool,
    ) -> Done<()> {
        let now = self.now();
        let lies = now.read.get(&handle).ok_or(Errno::EBADF)?;
        for (at, &number) in (1..)
            .zip(lies)
            .skip(usize::try_from(past).unwrap_or(usize::MAX))
        {
            let Some(entry) = now.all.get(number) else {
                continue;
            };
            let name = match at {
                1 => ".",
                2 => "..",
                _ => entry.name(),
            };
            if take(at, number, kind_of(&entry.kind), name) {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn close_folder(&self, handle: u64) {
        self.now().read.remove(&handle);
    }

    /// Notes that a file is open once more, and whether to be written to.
    pub(super) fn open(&self, number: usize, writes: bool) -> Done<()> {
        let mut now = self.now();
        let entry = now.all.get_mut(number).ok_or(Errno::ENOENT)?;
        if entry.kind == EntryKind::Directory {
            return Err(Errno::EISDIR);
        }
        entry.held.open += 1;
        entry.held.writes += usize::from(writes);
        Ok(())
    }

    /// The bytes of a file from `offset`: `size` of them, or fewer where it
    /// ends.
    pub(super) async fn read(
        self: &Arc<Self>,
        number: usize,
        offset: u64,
        size: u32,
    ) -> Done<Vec<u8>> {
        if self.draft_of(number).is_none() && !self.is_known(number) {
            self.look_again(number).await?;
        }
        if let Some(draft) = self.draft_of(number) {
            return draft.read(offset, size);
        }
        let mut is_new = false;
        loop {
            let facts = self.facts(number)?;
            if facts.kind != Kind::File {
                return Err(Errno::EISDIR);
            }
            let left = facts.size.saturating_sub(offset);
            let len = size.min(u32::try_from(left).unwrap_or(u32::MAX));
            if len == 0 {
                return Ok(Vec::new());
            }
            let ahead = self.ahead_of(number, facts.size).ok_or(Errno::EIO)?;
            let failure = match ahead.read(offset, len).await {
                Ok(bytes) => return Ok(bytes),
                Err(failure) => failure,
            };
            let has_changed = matches!(failure, Failure::Changed(_) | Failure::Absent(_));
            let is_away = matches!(failure, Failure::Unreachable(_));
            // Whoever has some of a file is not given the rest of another.
            let may_go_on = self.manner.in_place || !ahead.has_begun() || is_away;
            let is_found = (has_changed || is_away)
                && !ahead.is_another()
                && !is_new
                && self.find_anew(number).await;
            if !is_found || !may_go_on {
                let path = self.now().all.path(number).unwrap_or_default();
                let told = told("read", &path, &failure);
                return Err(if has_changed { Errno::ESTALE } else { told });
            }
            is_new = true;
        }
    }

    /// Finds out where the bytes of a file are by now. Gives whether they are
    /// anywhere.
    async fn find_anew(self: &Arc<Self>, number: usize) -> bool {
        let folder = |now: &Now| now.all.get(number)?.folder();
        let Some(folder_of_it) = folder(&self.now()).filter(|_| self.looker.is_some()) else {
            return false;
        };
        if self.look_anew(folder_of_it).await.is_err() {
            return false;
        }
        let mut now = self.now();
        let is_there = folder(&now).is_some();
        if let Some(entry) = now.all.get_mut(number).filter(|_| is_there) {
            entry.held.ahead = None;
        }
        is_there
    }

    fn draft_of(&self, number: usize) -> Option<Arc<Written>> {
        self.now().all.get(number)?.held.draft.clone()
    }

    fn is_known(&self, number: usize) -> bool {
        let now = self.now();
        let entry = now.all.get(number);
        entry.is_some_and(|entry| entry.held.origin.is_some())
    }

    /// Whoever reads a file of `size` bytes, and what is read ahead of them.
    fn ahead_of(&self, number: usize, size: u64) -> Option<Arc<Ahead>> {
        let mut now = self.now();
        let held = &mut now.all.get_mut(number)?.held;
        let (source, entry) = held.origin.clone()?;
        let before = &mut held.before;
        let open = || {
            let readers = self.readers.clone();
            Arc::new(Ahead::of(source, entry, size, readers).after(before.take()))
        };
        Some(held.ahead.get_or_insert_with(open).clone())
    }

    /// Finds out what is at an entry now that something was done to it.
    async fn look_again(self: &Arc<Self>, number: usize) -> Done<()> {
        let (path, folder) = {
            let now = self.now();
            let entry = now.all.get(number).ok_or(Errno::ENOENT)?;
            let path = now.all.path(number).ok_or(Errno::ENOENT)?;
            let is_folder = entry.kind == EntryKind::Directory;
            (path, is_folder.then(|| entry.folder().unwrap_or(ROOT)))
        };
        if let Some(folder) = folder {
            return self.look_anew(folder).await;
        }
        let shown = self.keeper()?.look(&path, false).await;
        let Shown { tree, source, .. } =
            shown.map_err(|failure| told("look at", &path, &failure))?;
        let nested = Nested::of(tree).ok_or(Errno::EIO)?;
        let mut now = self.now();
        let settled = now.all.settle(number, &nested, &mut hold(&source), &stays);
        settled.then_some(()).ok_or(Errno::EIO)
    }

    /// Makes a new file, and opens it. The place does not have it before it
    /// is saved.
    pub(super) fn create(&self, folder: usize, name: &str, mode: u32) -> Done<Facts> {
        let keeper = self.keeper()?;
        can_be(name)?;
        let path = self.now().path_in(folder, name)?;
        let room = keeper
            .room(&path)
            .map_err(|failure| told("write", &path, &failure))?;
        let draft = written_in(room, mode, true)?;
        let mut now = self.now();
        let metadata = EntryMetadata {
            mode: permissions(mode),
            modified: None,
        };
        let added = now
            .all
            .add(folder, name, EntryKind::File { size: 0 }, metadata);
        let Some(number) = added else {
            draft.throw_away();
            return Err(Errno::EEXIST);
        };
        if let Some(entry) = now.all.get_mut(number) {
            entry.held.open = 1;
            entry.held.writes = 1;
            entry.held.draft = Some(Arc::new(draft));
        }
        now.facts(number)
    }

    /// Writes to a file at once, if it is being written to and nothing else
    /// is done to it. `None` if that has to be waited for.
    pub(super) fn write_now(&self, number: usize, offset: u64, data: &[u8]) -> Option<Done<()>> {
        let draft = self.draft_of(number)?;
        let goes_on = draft.goes_on.try_read().ok()?;
        goes_on.then(|| draft.write(offset, data))
    }

    /// Writes to a file. All of it is fetched first, if somebody only just
    /// begins to.
    pub(super) async fn write(
        self: &Arc<Self>,
        number: usize,
        offset: u64,
        data: &[u8],
    ) -> Done<()> {
        loop {
            let draft = self.begin(number, false).await?;
            let goes_on = draft.goes_on.read().await;
            if *goes_on {
                return draft.write(offset, data);
            }
        }
    }

    /// The draft of a file, which is begun if there is none: with all that
    /// is in the file, or `empty`.
    async fn begin(self: &Arc<Self>, number: usize, empty: bool) -> Done<Arc<Written>> {
        let keeper = self.keeper()?;
        let _mine = self.take(vec![number]).await;
        if let Some(draft) = self.draft_of(number) {
            return Ok(draft);
        }
        let facts = self.facts(number)?;
        let path = self.now().all.path(number).ok_or(Errno::ENOENT)?;
        let room = keeper.room(&path);
        let room = room.map_err(|failure| told("write", &path, &failure))?;
        if !empty && facts.size > 0 {
            let fetched = keeper.fetch(&path, &room).await;
            fetched.map_err(|failure| {
                let _ = std::fs::remove_file(&room);
                told("fetch", &path, &failure)
            })?;
        }
        let draft = written_in(room, u32::from(facts.mode), false)?;
        let len = draft.file.metadata().map(|it| it.len());
        if !empty && len.ok() != Some(facts.size) {
            draft.throw_away();
            let why = Failure::Changed("it was changed since it was listed".into());
            told("write", &path, &why);
            let _ = self.look_again(number).await;
            return Err(Errno::ESTALE);
        }
        let draft = Arc::new(draft);
        if let Some(entry) = self.now().all.get_mut(number) {
            entry.held.draft = Some(draft.clone());
            entry.held.ahead = None;
        }
        Ok(draft)
    }

    /// Cuts a file to `size` bytes, or fills it up to that with zeros. It is
    /// saved right away if nobody has it open to write to it. A program that
    /// writes a file anew has it cut to nothing first, and the system does
    /// not say that the two belong together.
    pub(super) async fn resize(self: &Arc<Self>, number: usize, size: u64) -> Done<()> {
        loop {
            let draft = self.begin(number, size == 0).await?;
            let goes_on = draft.goes_on.read().await;
            if !*goes_on {
                continue;
            }
            locked(&draft.is).written = true;
            let cut = draft.file.set_len(size);
            cut.map_err(|error| unwritten(&error))?;
            break;
        }
        let writes = |now: &Now| now.all.get(number).is_some_and(|it| it.held.writes > 0);
        if writes(&self.now()) {
            return Ok(());
        }
        let saved = self.finish(number, Moment::Synced).await;
        // Unless somebody else has it open, nobody else lets go of it.
        self.let_go(number).await;
        saved
    }

    /// Gives an entry a mode, a time or both, as far as the place keeps them.
    pub(super) async fn record(
        self: &Arc<Self>,
        number: usize,
        mode: Option<u32>,
        modified: Option<SystemTime>,
    ) -> Done<()> {
        let keeper = self.keeper()?;
        let mine = self.take(vec![number]).await;
        let (path, mut metadata, draft) = {
            let now = self.now();
            let entry = now.all.get(number).ok_or(Errno::ENOENT)?;
            let path = now.all.path(number);
            (path, entry.metadata, entry.held.draft.clone())
        };
        if let Some(mode) = mode {
            metadata.mode = permissions(mode);
        }
        if let Some(time) = modified {
            metadata.modified = fs_io::timestamp(time);
        }
        if let Some(draft) = &draft {
            let on_draft = EntryMetadata {
                mode: metadata.mode | OWN,
                modified: metadata.modified.filter(|_| modified.is_some()),
            };
            let set = fs_io::restore_metadata(&draft.file, on_draft);
            set.map_err(|error| unwritten(&error))?;
            if let Some(entry) = self.now().all.get_mut(number) {
                entry.metadata.mode = metadata.mode;
            }
        }
        // What was removed has it from its draft, and what the place does
        // not have yet is given it when it is saved.
        let Some(path) = path.filter(|_| !draft.is_some_and(|it| it.is().new)) else {
            return Ok(());
        };
        let recorded = keeper.record(&path, metadata).await;
        recorded.map_err(|failure| told("change", &path, &failure))?;
        {
            let mut now = self.now();
            if let Some(folder) = now.all.get(number).and_then(Numbering::folder) {
                self.touch(&mut now, folder);
            }
        }
        // What is half done in a folder is not shown.
        drop(mine);
        self.look_again(number).await
    }

    /// Saves a file that is open, if that is to be done at this `moment`.
    pub(super) async fn finish(self: &Arc<Self>, number: usize, moment: Moment) -> Done<()> {
        if self.draft_of(number).is_none() {
            return Ok(());
        }
        let _mine = self.take(vec![number]).await;
        self.save_at(number, moment).await
    }

    /// As [`Self::finish`], for whoever has taken the file.
    async fn save_at(self: &Arc<Self>, number: usize, moment: Moment) -> Done<()> {
        let Some(draft) = self.draft_of(number) else {
            return Ok(());
        };
        if draft::step(draft.is(), moment) != Step::Save {
            return Ok(());
        }
        if moment == Moment::Synced {
            let synced = draft.file.sync_all();
            synced.map_err(|error| unwritten(&error))?;
        }
        self.save(number, &draft).await
    }

    fn without_draft(&self, number: usize) {
        if let Some(entry) = self.now().all.get_mut(number) {
            entry.held.draft = None;
        }
    }

    async fn save(self: &Arc<Self>, number: usize, draft: &Written) -> Done<()> {
        let keeper = self.keeper()?;
        let mut goes_on = draft.goes_on.write().await;
        if !*goes_on {
            return Ok(());
        }
        let Some(path) = self.now().all.path(number) else {
            return Ok(());
        };
        let (room, size) = (draft.room(), draft.file.metadata().map_or(0, |it| it.len()));
        let saved = keeper.save(&room, &path).await;
        saved.map_err(|failure| told("save", &path, &failure))?;
        {
            let mut is = locked(&draft.is);
            *is = draft::saved(*is);
        }
        self.was_put(number);
        if self.look_again(number).await.is_err()
            && let Some(entry) = self.now().all.get_mut(number)
        {
            // It is looked at when somebody reads it.
            entry.kind = EntryKind::File { size };
            entry.held.is_lost();
        }
        // The place took the file itself, and not a copy of it.
        if !Path::new(&room).exists() {
            *goes_on = false;
            self.without_draft(number);
        }
        Ok(())
    }

    /// Notes that a file is open once less, as [`Self::open`] did. Gives
    /// whether there is anything left to do, now that nobody has it open:
    /// see [`Self::let_go`].
    pub(super) fn close(&self, number: usize, writes: bool) -> bool {
        let mut now = self.now();
        let Some(entry) = now.all.get_mut(number) else {
            return false;
        };
        entry.held.open = entry.held.open.saturating_sub(1);
        entry.held.writes = entry.held.writes.saturating_sub(usize::from(writes));
        if entry.held.open == 0 {
            (entry.held.ahead, entry.held.before) = (None, None);
        }
        entry.held.open == 0 && (entry.held.draft.is_some() || entry.folder().is_none())
    }

    /// Does what is left to do with a file that nobody has open any more.
    pub(super) async fn let_go(self: &Arc<Self>, number: usize) {
        let _mine = self.take(vec![number]).await;
        let is_open = |now: &Now| {
            let entry = now.all.get(number);
            entry.is_none_or(|entry| entry.held.open > 0)
        };
        if is_open(&self.now()) {
            return;
        }
        let saved = self.save_at(number, Moment::Left).await;
        let draft = {
            let mut now = self.now();
            // Whoever has opened it meanwhile lets go of it later, and so
            // does whoever has written to it meanwhile.
            let is_written = |it: &Arc<Written>| draft::step(it.is(), Moment::Left) != Step::Drop;
            let draft = now.all.get(number).and_then(|it| it.held.draft.as_ref());
            if is_open(&now) || saved.is_ok() && draft.is_some_and(is_written) {
                return;
            }
            now.all.get_mut(number).and_then(|it| it.held.draft.take())
        };
        if let Some(draft) = draft {
            let is = draft.is();
            if draft::is_put_aside(is) {
                self.put_aside(number, &draft);
            } else {
                draft.throw_away();
            }
            if saved.is_err() && is.new {
                self.now().all.cut(number, &stays);
            } else if saved.is_err() {
                let _ = self.look_again(number).await;
            }
        }
        self.now().all.forget(number);
    }

    fn put_aside(&self, number: usize, draft: &Written) {
        let path = self.now().all.path(number).unwrap_or_default();
        let room = draft.room();
        let at = match &self.keeper {
            Some(keeper) => keeper.put_aside(&room, &path),
            None => room,
        };
        tracing::error!("/{path} is not saved. What was written to it is in {at}.");
    }

    /// Makes a new folder.
    pub(super) async fn make_folder(&self, folder: usize, name: &str, mode: u32) -> Done<Facts> {
        let keeper = self.keeper()?;
        can_be(name)?;
        let metadata = EntryMetadata {
            mode: permissions(mode),
            modified: fs_io::timestamp(SystemTime::now()),
        };
        let (path, number) = {
            let mut now = self.now();
            let path = now.path_in(folder, name)?;
            let added = now.all.add(folder, name, EntryKind::Directory, metadata);
            (path, added.ok_or(Errno::EEXIST)?)
        };
        let _mine = self.take(vec![number]).await;
        if let Err(failure) = keeper.make_folder(&path).await {
            self.now().all.cut(number, &stays);
            return Err(told("make", &path, &failure));
        }
        if metadata.mode != model::listing::FOLDER_MODE
            && let Err(failure) = keeper.record(&path, metadata).await
        {
            // It is there, and that is what was asked for.
            let _ = told("change", &path, &failure);
        }
        if let Some(entry) = self.now().all.get_mut(number) {
            entry.held.look = Look::is_known();
        }
        self.was_put(number);
        self.facts(number)
    }

    /// Removes a file or a link, or a folder with nothing in it.
    pub(super) async fn remove(
        self: &Arc<Self>,
        folder: usize,
        name: &str,
        is_folder: bool,
    ) -> Done<()> {
        let keeper = self.keeper()?;
        let number = self.find_now(folder, name).await?.number;
        if is_folder {
            self.up_to_date(number).await?;
        }
        let _mine = self.take(vec![number]).await;
        let (path, draft) = {
            let now = self.now();
            let entry = now.all.get(number).ok_or(Errno::ENOENT)?;
            match (is_folder, entry.kind == EntryKind::Directory) {
                (true, false) => return Err(Errno::ENOTDIR),
                (false, true) => return Err(Errno::EISDIR),
                _ if !entry.children().is_empty() => return Err(Errno::ENOTEMPTY),
                _ => {}
            }
            let path = now.all.path(number).ok_or(Errno::ENOENT)?;
            (path, entry.held.draft.clone())
        };
        let removed = if draft.as_ref().is_some_and(|it| it.is().new) {
            Ok(())
        } else if is_folder {
            keeper.remove_empty(&path).await
        } else {
            keeper.remove(&path, false).await
        };
        match removed {
            // Somebody else was faster.
            Ok(()) | Err(Failure::Absent(_)) => {}
            Err(failure) => {
                let told = told("remove", &path, &failure);
                // Somebody else may have put something in it.
                let looked = is_folder && self.look_anew(number).await.is_ok();
                let now = self.now();
                let filled = now
                    .all
                    .get(number)
                    .is_some_and(|it| !it.children().is_empty());
                return Err(if looked && filled {
                    Errno::ENOTEMPTY
                } else {
                    told
                });
            }
        }
        if let Some(draft) = draft {
            draft.throw_away();
        }
        let mut now = self.now();
        now.all.cut(number, &stays);
        self.touch(&mut now, folder);
        Ok(())
    }

    /// Moves what lies in one folder to another, or gives it another name.
    /// With `only_new` nothing is replaced.
    pub(super) async fn rename(
        self: &Arc<Self>,
        (folder, name): (usize, &str),
        (into, called): (usize, &str),
        only_new: bool,
    ) -> Done<()> {
        let keeper = self.keeper()?;
        can_be(called)?;
        let number = self.find_now(folder, name).await?.number;
        self.up_to_date(into).await?;
        let there = self.now().all.child(into, called);
        if let Some(there) = there {
            self.up_to_date(there).await?;
        }
        let _mine = self.take([number].into_iter().chain(there).collect()).await;
        let (from, to, replaced) = {
            let now = self.now();
            let replaced = match now.all.may_go(number, into, called) {
                Going::Over(Some(_)) if only_new => return Err(Errno::EEXIST),
                Going::Over(replaced) => replaced,
                Going::There => return Ok(()),
                Going::IntoItself => return Err(Errno::EINVAL),
                Going::NotEmpty => return Err(Errno::ENOTEMPTY),
                Going::IsFolder => return Err(Errno::EISDIR),
                Going::IsNoFolder => return Err(Errno::ENOTDIR),
                Going::Nowhere => return Err(Errno::ENOENT),
            };
            let from = now.all.path(number).ok_or(Errno::ENOENT)?;
            (from, now.path_in(into, called)?, replaced)
        };
        let is_folder = self.facts(number)?.kind == Kind::Folder;
        let draft = self.draft_of(number);
        // What the place does not have yet is saved under the new name.
        if !draft.is_some_and(|it| it.is().new) {
            if is_folder && replaced.is_some() {
                let removed = keeper.remove_empty(&to).await;
                removed.map_err(|failure| told("replace", &to, &failure))?;
            }
            let moved = keeper.rename(&from, &to, is_folder).await;
            moved.map_err(|failure| told("move", &from, &failure))?;
        }
        if let Some(gone) = replaced.and_then(|replaced| self.draft_of(replaced)) {
            gone.throw_away();
        }
        {
            let mut now = self.now();
            now.all.rename(number, into, called, &stays);
            self.touch(&mut now, folder);
        }
        self.was_put(number);
        self.follow(number);
        if !is_folder {
            // Nobody can read what is there now with what was known of it. If
            // that cannot be found out, it is tried again when somebody does.
            let _ = self.look_again(number).await;
        }
        Ok(())
    }

    /// Notes that an entry was put where it is through the mount.
    fn was_put(&self, number: usize) {
        let mut now = self.now();
        let entry = now.all.get_mut(number);
        let folder = entry.and_then(|entry| {
            entry.held.put = Some(Instant::now());
            entry.folder()
        });
        if let Some(folder) = folder {
            self.touch(&mut now, folder);
        }
    }

    /// Follows what was moved: forgets where the bytes of the files in it
    /// were, and takes along the drafts that lie in the place itself.
    fn follow(&self, number: usize) {
        let mut now = self.now();
        for number in now.all.within(number) {
            let path = now.all.path(number);
            let Some(entry) = now.all.get_mut(number) else {
                continue;
            };
            entry.held.is_lost();
            entry.held.look.is_lost();
            let draft = entry.held.draft.as_ref();
            if let (Some(draft), Some(path), Some(keeper)) = (draft, path, &self.keeper)
                && let Ok(beside) = keeper.room(&path)
            {
                let mut room = locked(&draft.room);
                let name = Path::new(room.as_str()).file_name();
                let new = name.map(|name| Path::new(&beside).with_file_name(name));
                let Some(new) = new.and_then(|new| new.into_os_string().into_string().ok()) else {
                    continue;
                };
                // It is there already if the folder it lies in was moved.
                if Path::new(&new).exists() || std::fs::rename(room.as_str(), &new).is_ok() {
                    *room = new;
                }
            }
        }
    }

    /// Ends what was not ended when the mount did. If that was cut short,
    /// what is not saved is put aside. So is what somebody still had open:
    /// it may be half written, and is not to replace what is whole.
    pub(super) async fn end_all(self: &Arc<Self>, is_whole: bool) {
        let drafts: Vec<_> = {
            let now = self.now();
            let numbers = now.all.numbers();
            let drafts = numbers.filter_map(|number| {
                let held = &now.all.get(number)?.held;
                Some((number, held.draft.clone()?, held.open > 0))
            });
            drafts.collect()
        };
        for (number, draft, is_open) in drafts {
            if is_whole && !is_open {
                self.let_go(number).await;
            } else if draft::is_put_aside(draft.is()) {
                self.put_aside(number, &draft);
            } else {
                draft.throw_away();
            }
        }
    }
}

/// What the owner of a file may always do with a draft of it.
const OWN: u16 = 0o600;

fn permissions(mode: u32) -> u16 {
    u16::try_from(mode & u32::from(PERMISSION_BITS)).unwrap_or(OWN)
}

/// Refuses a name that not every system can have, or that mux gives to what
/// is not whole yet. It would be left out when this is copied.
fn can_be(name: &str) -> Done<()> {
    is_safe_component(name).then_some(()).ok_or(Errno::EINVAL)
}

/// The file in `room` to be written to, which is made if it is not there.
fn written_in(room: String, mode: u32, new: bool) -> Done<Written> {
    let mode = u32::from(permissions(mode) | OWN);
    let mut how = File::options();
    how.read(true).write(true).create(true).mode(mode);
    let file = how.open(&room).map_err(|error| {
        tracing::warn!("cannot write to {room}: {error}");
        unwritten(&error)
    })?;
    Ok(Written {
        file,
        room: Mutex::new(room),
        is: Mutex::new(Draft {
            written: false,
            new,
            gone: false,
        }),
        goes_on: RwLock::new(true),
    })
}

fn kind_of(kind: &EntryKind) -> Kind {
    match kind {
        EntryKind::Directory => Kind::Folder,
        EntryKind::File { .. } => Kind::File,
        EntryKind::Symlink { .. } => Kind::Link,
    }
}

impl Now {
    /// The path that something called `name` has in `folder`.
    fn path_in(&self, folder: usize, name: &str) -> Done<String> {
        let mut path = self.all.path(folder).ok_or(Errno::ENOENT)?;
        if folder != ROOT {
            path.push('/');
        }
        path.push_str(name);
        Ok(path)
    }

    fn facts(&self, number: usize) -> Done<Facts> {
        let entry = self.all.get(number).ok_or(Errno::ENOENT)?;
        let mut facts = Facts {
            number,
            kind: kind_of(&entry.kind),
            size: match &entry.kind {
                EntryKind::File { size } => *size,
                EntryKind::Symlink { target } => target.len() as u64,
                EntryKind::Directory => 0,
            },
            mode: entry.metadata.mode,
            modified: entry.metadata.modified.and_then(fs_io::system_time),
        };
        if let Some(draft) = &entry.held.draft
            && let Ok(is) = draft.file.metadata()
        {
            facts.size = is.len();
            facts.modified = is.modified().ok();
        }
        Ok(facts)
    }
}
