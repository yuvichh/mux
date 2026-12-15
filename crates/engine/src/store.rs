use crate::sync;
use model::artifact::{Artifact, Bitfield, EntryKind, FileDigest, Hash, Tree};
use model::assembly::Assembly;
use model::notes::Notes;
use model::place::{Begun, Failure, Foreknown, Naming, Sink, Source, Verification};
use model::search::ChunkHints;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, TryLockError};
use std::time::{Duration, Instant};

/// What became of a chunk handed to a [`Store`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    /// The bytes are not the chunk. Nothing was written.
    Refused,
    /// The chunk was there already: it came from somewhere else first.
    /// Nothing was written.
    Held,
    /// The chunk is stored.
    Stored,
    /// The chunk is stored, and it was the last of this file, which is
    /// committed. It has its final name now or a moment later: see
    /// [`Store::newly_named`].
    Completed(usize),
}

/// A place is settled at most this often: the time from one settling to
/// the next is this many times what the last one took. So making files last
/// never takes more than about a tenth of a copy, however many files there
/// are and whatever a flush costs on the disk they go to.
const SETTLING_SHARE: u32 = 10;

/// The shortest time from one settling to the next. A flush that took no
/// time at all says little of what the next will take.
const LEAST_GAP: Duration = Duration::from_millis(10);

/// The longest time from one settling to the next, which is the longest a
/// file that is whole waits for its name while chunks go on arriving.
const MOST_GAP: Duration = Duration::from_secs(1);

/// When a place was last settled.
#[derive(Debug, Default)]
struct Settled {
    /// When it ended, and how long it took. `None` until the first time.
    last: Option<(Instant, Duration)>,
}

impl Settled {
    /// Whether the place may be settled again at `now`. The first time it
    /// always may, so a file that arrives alone is named at once.
    fn due(&self, now: Instant) -> bool {
        self.last
            .is_none_or(|(ended, took)| now.saturating_duration_since(ended) >= gap(took))
    }
}

/// How long to leave a place alone after a settling that took `took`.
fn gap(took: Duration) -> Duration {
    took.saturating_mul(SETTLING_SHARE)
        .clamp(LEAST_GAP, MOST_GAP)
}

/// A tree's chunks in a place, addressed by chunk index.
///
/// The place moves bytes. The store does what is the same for every place:
/// it checks what arrives before the place is given it, knows which chunks
/// are held, and has a file committed the moment its last chunk is in.
/// `model::assembly`, which is proven, makes that last call.
///
/// A place may hold a committed file back, to make many files last for
/// what one costs. The store has it settled as chunks go on arriving, no
/// oftener than keeps that cost small, and once more at the end.
///
/// The digest of each chunk is either known from the start, in which case a
/// chunk is compared with it before it is kept, or learned as the chunk
/// arrives. What can be said of the bytes at the end differs: see
/// [`Store::verification`].
#[derive(Debug)]
pub struct Store {
    tree: Arc<Tree>,
    digests: Digests,
    source: Arc<dyn Source>,
    /// `None` for a place that holds everything already and is only read.
    sink: Option<Arc<dyn Sink>>,
    /// Which chunks are in the place, and which files are whole.
    assembly: RwLock<Assembly>,
    /// The files that have been given their final names, until they are
    /// asked for.
    named: Mutex<Vec<usize>>,
    /// Whether the place holds back a file that was committed.
    held_back: AtomicBool,
    /// When the place was last settled. Held while it is being settled.
    settled: Mutex<Settled>,
    /// One for each entry, held while a chunk is added to that file, so the
    /// file is not committed while another chunk is being written into it.
    writing: Vec<Mutex<()>>,
    /// Set when a whole file did not have the digest given for it and was
    /// thrown away. What the store records as held is then no longer what
    /// the place holds, so it takes nothing more and is never complete.
    spoiled: OnceLock<Failure>,
}

#[derive(Debug)]
enum Digests {
    /// Known before the transfer began.
    Known(Arc<Artifact>),
    /// Not known. Each is recorded as its chunk is stored.
    Learned(Learned),
}

#[derive(Debug)]
struct Learned {
    /// The digest of each chunk that is stored, by chunk index.
    digests: Mutex<Vec<Option<Hash>>>,
    /// For each entry, what was known of it beforehand, and the notes its
    /// digests are written into if it has a validator.
    files: Vec<(Foreknown, Option<Notes>)>,
    /// Whether a file with bytes in it was taken as it was in the place,
    /// on its size and time, and so was checked against nothing.
    kept_unread: bool,
    /// The artifact the tree turned out to be, once every digest is in.
    artifact: OnceLock<Arc<Artifact>>,
}

impl Store {
    /// A store over a place that holds every chunk already, as after
    /// indexing it. Nothing is read: the caller vouches for the content.
    pub fn whole(artifact: Arc<Artifact>, source: Arc<dyn Source>) -> Arc<Self> {
        let begun = Begun {
            held: Bitfield::full(artifact.chunk_count()),
            named: Vec::new(),
            older: false,
        };
        let tree = artifact.tree().clone();
        Self::over(tree, Digests::Known(artifact), source, None, begun)
    }

    /// Opens a place to be filled in with an artifact. The place is made
    /// ready, and what it already holds counts as held. `examined` is
    /// called with the size of each chunk the place looks at.
    ///
    /// # Errors
    ///
    /// Returns the place's failure if it cannot be made ready.
    pub async fn resume<P: Source + Sink + 'static>(
        artifact: Arc<Artifact>,
        place: Arc<P>,
        examined: impl Fn(u64) + Send + Sync + 'static,
    ) -> Result<Arc<Self>, Failure> {
        Self::resume_with_hints(artifact, place, examined, std::future::ready(None)).await
    }

    /// Resumes a verified transfer, requesting rolling hashes only if an
    /// older file could supply missing chunks. An unavailable hint table
    /// leaves the ordinary resume path in effect.
    ///
    /// # Errors
    ///
    /// Returns the place's failure if it cannot prepare or reuse its files.
    pub async fn resume_with_hints<P: Source + Sink + 'static>(
        artifact: Arc<Artifact>,
        place: Arc<P>,
        examined: impl Fn(u64) + Send + Sync + 'static,
        hints: impl Future<Output = Option<ChunkHints>>,
    ) -> Result<Arc<Self>, Failure> {
        let (opened, expected) = (place.clone(), artifact.clone());
        let (mut begun, examined) = waiting(move || {
            if opened.links_files() {
                for link in expected.hard_links() {
                    opened.keep(link.alias as usize)?;
                }
            }
            let begun = opened.begin(&|index| expected.chunk_hash(index), &examined)?;
            Ok((begun, examined))
        })
        .await?;
        if begun.older
            && let Some(hints) = hints.await
        {
            let (opened, expected) = (place.clone(), artifact.clone());
            begun = waiting(move || {
                opened.search(
                    &mut begun,
                    &|index| expected.chunk_hash(index),
                    &hints,
                    &examined,
                )?;
                Ok(begun)
            })
            .await?;
        }
        let tree = artifact.tree().clone();
        let digests = Digests::Known(artifact);
        Ok(Self::over(tree, digests, place.clone(), Some(place), begun))
    }

    /// Opens a place to be filled in with a tree whose digests are not
    /// known. They are learned as the chunks arrive, and noted in the place
    /// so that a transfer that is interrupted can carry on.
    ///
    /// `files` says, for each entry of the tree, what is known of it
    /// beforehand. What an earlier transfer left is kept only if it was
    /// noted for the same version of the same file, and if its bytes still
    /// have the digests that were noted.
    ///
    /// # Errors
    ///
    /// Returns the place's failure if it cannot be made ready.
    pub async fn learn<P: Source + Sink + 'static>(
        tree: Arc<Tree>,
        place: Arc<P>,
        files: Vec<Foreknown>,
        examined: impl Fn(u64) + Send + Sync + 'static,
    ) -> Result<Arc<Self>, Failure> {
        Self::learn_beside(tree, place, files, Vec::new(), examined).await
    }

    /// The same, with some files taken as they are in the place: each
    /// entry of the tree that `kept` says yes to. They are files that
    /// [`Sink::is_current`] found there with the size and the time the
    /// tree records. They are not read, they count as held, and no digest
    /// is learned for them.
    ///
    /// # Errors
    ///
    /// Returns the place's failure if it cannot be made ready.
    pub async fn learn_beside<P: Source + Sink + 'static>(
        tree: Arc<Tree>,
        place: Arc<P>,
        files: Vec<Foreknown>,
        kept: Vec<bool>,
        examined: impl Fn(u64) + Send + Sync + 'static,
    ) -> Result<Arc<Self>, Failure> {
        let (opened, outline) = (place.clone(), tree.clone());
        let (learned, begun) =
            waiting(move || Learned::open(&outline, &*opened, files, &kept, &examined)).await?;
        let digests = Digests::Learned(learned);
        Ok(Self::over(tree, digests, place.clone(), Some(place), begun))
    }

    fn over(
        tree: Arc<Tree>,
        digests: Digests,
        source: Arc<dyn Source>,
        sink: Option<Arc<dyn Sink>>,
        begun: Begun,
    ) -> Arc<Self> {
        Arc::new(Self {
            // A set of the wrong length describes nothing, and the assembly
            // then starts from nothing held.
            assembly: RwLock::new(Assembly::new(tree.layout().clone(), begun.held)),
            named: Mutex::new(begun.named),
            held_back: AtomicBool::new(false),
            settled: Mutex::default(),
            writing: tree.entries().iter().map(|_| Mutex::new(())).collect(),
            spoiled: OnceLock::new(),
            tree,
            digests,
            source,
            sink,
        })
    }

    /// Progress that takes place between a final chunk and its commit.
    pub(crate) fn commit_progress(&self) -> u64 {
        self.sink.as_deref().map_or(0, Sink::commit_progress)
    }

    /// The tree this store holds.
    pub fn tree(&self) -> &Arc<Tree> {
        &self.tree
    }

    /// The artifact this store holds: its tree with the digest of every
    /// chunk. `None` while digests are still being learned.
    pub fn artifact(&self) -> Option<Arc<Artifact>> {
        match &self.digests {
            Digests::Known(artifact) => Some(artifact.clone()),
            Digests::Learned(learned) => learned.artifact(&self.tree),
        }
    }

    /// Whether the digest of every chunk was known before anything was
    /// fetched. Each chunk in the place has then been compared with its
    /// own, whichever supplier it came from, so no two of them can be of
    /// different versions of a file.
    pub fn knows_every_digest(&self) -> bool {
        matches!(self.digests, Digests::Known(_))
    }

    /// How far the bytes in this store have been checked, once it is
    /// complete.
    pub fn verification(&self) -> Verification {
        match &self.digests {
            Digests::Known(_) => Verification::Verified,
            Digests::Learned(learned) => learned.verification(&self.tree),
        }
    }

    /// The files that have been given their final names since this was
    /// last asked. The first time, those are the files that got theirs as
    /// the place was made ready, which needed nothing fetched. Each file is
    /// given once, to whoever asks first, so that each is told of once.
    pub fn newly_named(&self) -> Vec<usize> {
        std::mem::take(&mut sync::lock(&self.named))
    }

    /// Whether chunk `index` is in the place.
    pub fn has(&self, index: u64) -> bool {
        sync::read(&self.assembly).has(index)
    }

    /// A snapshot of which chunks are in the place.
    pub fn held(&self) -> Bitfield {
        sync::read(&self.assembly).held().clone()
    }

    /// Exclude aliases from scheduling, but never advertise those chunks
    /// to another peer until the corresponding name exists on disk.
    pub(crate) fn not_needed(&self) -> Bitfield {
        let mut skip = self.held();
        if self.sink.as_ref().is_some_and(|sink| sink.links_files()) {
            for link in self.tree.hard_links() {
                for i in self.tree.file_chunks(link.alias as usize) {
                    skip.set(i);
                }
            }
        }
        skip
    }

    pub(crate) async fn link_files(self: &Arc<Self>) -> Result<(), Failure> {
        if self.tree.hard_links().is_empty() {
            return Ok(());
        }
        let Some(sink) = self.sink.clone().filter(|s| s.links_files()) else {
            return Ok(());
        };
        let store = self.clone();
        waiting(move || {
            for link in store.tree.hard_links() {
                let (alias, target) = (link.alias as usize, link.target as usize);
                if !sync::read(&store.assembly).is_whole(target) {
                    return Err(Failure::Fatal(
                        "Incomplete hard-link target. Retry the copy.".into(),
                    ));
                }
                sink.link_file(alias, target)?;
                if let Digests::Learned(learned) = &store.digests {
                    let mut digests = sync::lock(&learned.digests);
                    for (a, t) in store
                        .tree
                        .file_chunks(alias)
                        .zip(store.tree.file_chunks(target))
                    {
                        digests[model::artifact::to_usize(a)] =
                            digests[model::artifact::to_usize(t)];
                    }
                }
                let mut assembly = sync::write(&store.assembly);
                for i in store.tree.file_chunks(alias) {
                    assembly.add(i);
                }
                sync::lock(&store.named).push(alias);
            }
            Ok(())
        })
        .await
    }

    /// Whether every chunk is in the place, which is also when every file
    /// has been committed.
    pub fn is_complete(&self) -> bool {
        self.spoiled.get().is_none() && sync::read(&self.assembly).is_complete()
    }

    /// Reads one chunk from the place.
    ///
    /// # Errors
    ///
    /// Returns [`Failure::Absent`] if the chunk is not held, and the place's
    /// failure if it cannot be read.
    pub async fn read_chunk(&self, index: u64) -> Result<Vec<u8>, Failure> {
        let location = self.tree.locate(index).ok_or_else(out_of_range)?;
        if !self.has(index) {
            return Err(Failure::Absent(format!("chunk {index} is not held")));
        }
        let data = self
            .source
            .read(location.file, location.offset, location.len)
            .await?;
        if data.len() != location.len as usize {
            return Err(Failure::Corrupt(format!(
                "asked for the {} bytes of chunk {index} and was given {}",
                location.len,
                data.len()
            )));
        }
        Ok(data)
    }

    /// Takes the bytes of chunk `index` and has the place write them. If
    /// the chunk's digest is known the bytes are compared with it first,
    /// and if not, their digest is learned. When the chunk makes a file
    /// whole, the file is committed. Call [`Store::settle`] once the last
    /// chunk is in, to have every file named, and [`Store::finish`] after.
    ///
    /// Once started, the work runs to its end even if the caller stops
    /// waiting for it, so a file is never counted as whole and left
    /// uncommitted.
    ///
    /// # Errors
    ///
    /// Returns a failure if the index is out of range, if the place cannot
    /// write the chunk or commit the file, or if a file that is whole does
    /// not have the digest that was given for it.
    pub async fn write_chunk(self: &Arc<Self>, index: u64, data: Vec<u8>) -> Result<Put, Failure> {
        let store = self.clone();
        waiting(move || store.put(index, &data)).await
    }

    /// Hashes, writes and commits on the thread it is called from, and has
    /// the place settled if that is due.
    fn put(&self, index: u64, data: &[u8]) -> Result<Put, Failure> {
        let put = self.put_one(index, data)?;
        if matches!(put, Put::Stored | Put::Completed(_))
            && let Some(sink) = &self.sink
        {
            self.settle_if_due(&**sink)?;
        }
        Ok(put)
    }

    /// Settles the place if it holds a file back, if no other thread is
    /// doing so this moment, and if it was not done too lately.
    fn settle_if_due(&self, sink: &dyn Sink) -> Result<(), Failure> {
        if !self.held_back.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut settled = match self.settled.try_lock() {
            Ok(settled) => settled,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            // What this thread committed is named by the next settling.
            Err(TryLockError::WouldBlock) => return Ok(()),
        };
        if !settled.due(Instant::now()) {
            return Ok(());
        }
        self.settle_now(&mut settled, sink)
    }

    /// Settles the place, and keeps how long that took. A file committed
    /// while this runs sets the mark again, and is named the next time.
    fn settle_now(&self, settled: &mut Settled, sink: &dyn Sink) -> Result<(), Failure> {
        self.held_back.store(false, Ordering::Release);
        let began = Instant::now();
        let named = sink.settle()?;
        let ended = Instant::now();
        settled.last = Some((ended, ended.saturating_duration_since(began)));
        sync::lock(&self.named).extend(named);
        Ok(())
    }

    fn put_one(&self, index: u64, data: &[u8]) -> Result<Put, Failure> {
        let location = self.tree.locate(index).ok_or_else(out_of_range)?;
        let digest = Hash::of(data);
        let acceptable = match &self.digests {
            Digests::Known(artifact) => artifact.chunk_hash(index) == Some(digest),
            // Nothing says what the bytes should be, only how many.
            Digests::Learned(_) => data.len() == location.len as usize,
        };
        if !acceptable {
            return Ok(Put::Refused);
        }

        let _writing = sync::lock(&self.writing[location.file]);
        if let Some(failure) = self.spoiled.get() {
            return Err(failure.clone());
        }
        if self.has(index) {
            return Ok(Put::Held);
        }
        let Some(sink) = &self.sink else {
            return Err(Failure::Fatal("this place is only read from".into()));
        };
        sink.write(location.file, location.offset, data)?;
        if let Digests::Learned(learned) = &self.digests {
            let first = self.tree.file_chunks(location.file).start;
            learned.record(&**sink, location.file, index, index - first, digest)?;
        }
        let Some(file) = sync::write(&self.assembly).add(index) else {
            return Ok(Put::Stored);
        };
        if let Digests::Learned(learned) = &self.digests
            && let Err(failure) = learned.check(&self.tree, &**sink, file)
        {
            return Err(self.spoiled.get_or_init(|| failure).clone());
        }
        match sink.commit(file)? {
            Naming::Named => sync::lock(&self.named).push(file),
            Naming::HeldBack => self.held_back.store(true, Ordering::Release),
        }
        Ok(Put::Completed(file))
    }

    /// Has the place give every file that is committed its final name,
    /// whenever it was last settled. [`Store::newly_named`] then gives
    /// them. Call it once the last chunk is in.
    ///
    /// # Errors
    ///
    /// Returns the place's failure if it cannot make the files last or
    /// name them.
    pub async fn settle(self: &Arc<Self>) -> Result<(), Failure> {
        let store = self.clone();
        waiting(move || match &store.sink {
            Some(sink) => store.settle_now(&mut sync::lock(&store.settled), &**sink),
            None => Ok(()),
        })
        .await
    }

    /// Finishes the tree once the last chunk is in, and makes what was
    /// committed last through a power cut. A file the place still holds
    /// back is named first, and is given by [`Store::newly_named`].
    ///
    /// # Errors
    ///
    /// Returns the place's failure if it cannot finish.
    pub async fn finish(self: &Arc<Self>) -> Result<(), Failure> {
        self.settle().await?;
        match self.sink.clone() {
            Some(sink) => waiting(move || sink.finish()).await,
            None => Ok(()),
        }
    }

    /// Throws away every file that has been written to and not committed.
    /// For when what was being read turned out to have changed: bytes of
    /// two versions cannot be told apart, so none of them is kept.
    ///
    /// # Errors
    ///
    /// Returns the place's failure if something cannot be thrown away.
    pub async fn abandon(&self) -> Result<(), Failure> {
        let Some(sink) = self.sink.clone() else {
            return Ok(());
        };
        let tree = self.tree.clone();
        waiting(move || {
            for (file, entry) in tree.entries().iter().enumerate() {
                if entry.is_file() {
                    sink.abort(file)?;
                }
            }
            Ok(())
        })
        .await
    }
}

impl Learned {
    /// Reads what an earlier transfer noted, makes the place ready, and
    /// starts the notes of this one.
    fn open(
        tree: &Tree,
        sink: &dyn Sink,
        files: Vec<Foreknown>,
        kept: &[bool],
        examined: &(dyn Fn(u64) + Sync),
    ) -> Result<(Self, Begun), Failure> {
        let mut digests = vec![None; usize::try_from(tree.chunk_count()).unwrap_or(usize::MAX)];
        let mut described = Vec::with_capacity(tree.entries().len());
        let mut files = files.into_iter();
        let alias = |file: usize| sink.links_files() && tree.primary(file) != file;
        let is_kept = |file: usize| !alias(file) && kept.get(file).copied().unwrap_or(false);
        let mut kept_unread = false;
        for (file, entry) in tree.entries().iter().enumerate() {
            let known = files.next().unwrap_or_default();
            let EntryKind::File { size } = entry.kind else {
                described.push((known, None));
                continue;
            };
            if is_kept(file) || alias(file) {
                // Neither kept files nor deferred aliases need a part file.
                // Only the former count as held before transfer.
                sink.keep(file)?;
                kept_unread |= size > 0 && !alias(file);
                described.push((known, None));
                continue;
            }
            let chunks = tree.file_chunks(file);
            // A file of one chunk is whole the moment that chunk is
            // written: there is never a part of it to carry on from, and
            // so nothing to note. For a tree of small files that is one
            // write for each file, where notes made it three.
            if chunks.end - chunks.start <= 1 {
                sink.abort(file)?;
                described.push((known, None));
                continue;
            }
            // The notes of this file and no more, whatever is there.
            let limit = Notes::longest(size, tree.chunk_size());
            let earlier = Notes::read(&sink.notes(file, limit)?)
                .filter(|earlier| earlier.are_about(size, tree.chunk_size(), &known.validator));
            match earlier {
                Some(earlier) => {
                    for index in chunks.clone() {
                        if let Some(noted) = slot_of(&mut digests, index) {
                            *noted = earlier.digest(index - chunks.start);
                        }
                    }
                }
                // What is there was written for another version of the
                // file, or for none that can be told. None of it is kept.
                None => sink.abort(file)?,
            }
            let notes = Notes::new(size, tree.chunk_size(), &known.validator);
            described.push((known, notes));
        }

        let noted = &digests;
        let expected = |index: u64| noted.get(usize::try_from(index).ok()?).copied()?;
        let mut begun = sink.begin(&expected, examined)?;
        // The place reports what it has checked. What was kept unread is
        // held on the word of its size and time.
        for file in (0..tree.entries().len()).filter(|&file| is_kept(file)) {
            for index in tree.file_chunks(file) {
                begun.held.set(index);
            }
        }
        let held = &begun.held;
        for (file, (_, notes)) in described.iter().enumerate() {
            // A file that is whole already was committed as the place was
            // made ready, and has nothing left to keep notes beside.
            let unfinished = tree.file_chunks(file).any(|index| !held.get(index));
            if let Some(notes) = notes.as_ref().filter(|_| unfinished) {
                sink.note(file, 0, &notes.header())?;
            }
        }
        // A digest that was noted for bytes that are no longer right says
        // nothing.
        for (index, digest) in (0u64..).zip(&mut digests) {
            if !held.get(index) {
                *digest = None;
            }
        }
        let learned = Self {
            digests: Mutex::new(digests),
            files: described,
            kept_unread,
            artifact: OnceLock::new(),
        };
        Ok((learned, begun))
    }

    /// Records the digest of a chunk that has just been written, in memory
    /// and in the notes of its file.
    fn record(
        &self,
        sink: &dyn Sink,
        file: usize,
        index: u64,
        chunk_of_file: u64,
        digest: Hash,
    ) -> Result<(), Failure> {
        if let Some(known) = slot_of(&mut sync::lock(&self.digests), index) {
            *known = Some(digest);
        }
        let notes = self.files.get(file).and_then(|(_, notes)| notes.as_ref());
        match notes.and_then(|notes| notes.slot(chunk_of_file, digest)) {
            Some((offset, bytes)) => sink.note(file, offset, &bytes),
            None => Ok(()),
        }
    }

    /// Checks a file that is whole against the digest that was given for
    /// it, if one was. A file that does not have it is thrown away.
    fn check(&self, tree: &Tree, sink: &dyn Sink, file: usize) -> Result<(), Failure> {
        let Some(expected) = self.files.get(file).and_then(|(known, _)| known.digest) else {
            return Ok(());
        };
        let mut hasher = Hasher::new(&expected);
        for index in tree.file_chunks(file) {
            let at = tree.locate(index).ok_or_else(out_of_range)?;
            hasher.update(&sink.read_back(file, at.offset, at.len)?);
        }
        let found = hasher.finish();
        if found == expected {
            return Ok(());
        }
        sink.abort(file)?;
        let path = tree.entries().get(file).map_or("", |entry| &entry.path);
        let name = if path.is_empty() { tree.name() } else { path };
        Err(Failure::Corrupt(format!(
            "{name} does not have the digest that was given for it: \
             expected {expected}, found {found}"
        )))
    }

    /// The artifact, once every digest has been learned.
    fn artifact(&self, tree: &Tree) -> Option<Arc<Artifact>> {
        if let Some(artifact) = self.artifact.get() {
            return Some(artifact.clone());
        }
        let digests: Option<Vec<Hash>> = sync::lock(&self.digests).iter().copied().collect();
        let artifact = Arc::new(tree.with_digests(digests?).ok()?);
        Some(self.artifact.get_or_init(|| artifact).clone())
    }

    /// Verified if a digest was given for every file that has bytes, and
    /// so was checked before the file was committed. Consistent otherwise,
    /// and if a file was kept on its size and time, which is no check.
    fn verification(&self, tree: &Tree) -> Verification {
        let files = tree.entries().iter().zip(&self.files);
        let every_one_given = files
            .filter(|(entry, _)| entry.size() > 0)
            .all(|(_, (known, _))| known.digest.is_some());
        if every_one_given && !self.kept_unread {
            Verification::Verified
        } else {
            Verification::Consistent
        }
    }
}

/// The place of chunk `index` in a list with one place for each chunk.
fn slot_of(digests: &mut [Option<Hash>], index: u64) -> Option<&mut Option<Hash>> {
    digests.get_mut(usize::try_from(index).ok()?)
}

/// Computes a digest of the kind that was given, over a whole file.
pub(crate) enum Hasher {
    Blake3(Box<blake3::Hasher>),
    Sha256(Box<ring::digest::Context>),
}

impl Hasher {
    pub(crate) fn new(kind: &FileDigest) -> Self {
        match kind {
            FileDigest::Blake3(_) => Self::Blake3(Box::default()),
            FileDigest::Sha256(_) => {
                let context = ring::digest::Context::new(&ring::digest::SHA256);
                Self::Sha256(Box::new(context))
            }
        }
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Blake3(hasher) => {
                hasher.update(bytes);
            }
            Self::Sha256(context) => context.update(bytes),
        }
    }

    pub(crate) fn finish(self) -> FileDigest {
        match self {
            Self::Blake3(hasher) => {
                FileDigest::Blake3(Hash::from_bytes(*hasher.finalize().as_bytes()))
            }
            Self::Sha256(context) => {
                let mut bytes = [0; 32];
                bytes.copy_from_slice(context.finish().as_ref());
                FileDigest::Sha256(bytes)
            }
        }
    }
}

fn out_of_range() -> Failure {
    Failure::Fatal("chunk index out of range".into())
}

/// Runs `work` on a thread that is allowed to wait for a disk or a network,
/// and to spend a while hashing.
async fn waiting<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|stopped| {
            Err(Failure::Fatal(format!(
                "work on a place was cut short: {stopped}"
            )))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The time from one settling to the next follows what the last one
    /// took, within bounds: so that the flushes of a copy take about a
    /// tenth of it, a quick disk is not flushed thousands of times a
    /// second, and a slow one does not keep a file waiting for long.
    #[test]
    fn a_place_is_left_alone_ten_times_as_long_as_its_last_settling_took() {
        let ms = Duration::from_millis;
        assert_eq!(gap(ms(4)), ms(40));
        assert_eq!(gap(ms(50)), ms(500));
        assert_eq!(gap(Duration::ZERO), LEAST_GAP);
        assert_eq!(gap(ms(1) / 2), LEAST_GAP);
        assert_eq!(gap(ms(300)), MOST_GAP);
        assert_eq!(gap(Duration::MAX), MOST_GAP);
    }

    #[test]
    fn the_first_settling_is_due_at_once_and_the_next_after_the_gap() {
        let ms = Duration::from_millis;
        let start = Instant::now();
        let mut settled = Settled::default();
        // A file that arrives alone is named the moment it is whole.
        assert!(settled.due(start));

        settled.last = Some((start, ms(4)));
        assert!(!settled.due(start));
        assert!(!settled.due(start + ms(39)));
        assert!(settled.due(start + ms(40)));
        // A clock that is read before the settling ended says "not yet".
        assert!(!settled.due(start.checked_sub(ms(1)).unwrap_or(start)));
    }
}
