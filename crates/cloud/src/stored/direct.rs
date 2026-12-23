//! Files that go to a bucket without being made whole on this machine.
//!
//! A bucket puts a large object together from parts, and takes them in any
//! order. The engine brings the chunks of a file in any order as well. So
//! a part leaves as soon as it can (see [`super::filling`]), and a file that
//! is no larger than a part leaves when it is whole. Which way a file goes is
//! decided in [`model::parts`].
//!
//! Nothing of a file is to be seen in the bucket until all of it is there.
//! A copy that is cut off leaves the parts it sent, and a record of them on
//! this machine, and the next one sends the others.

use super::filling::{Chunks, Filling, read};
use super::record::{Line, Record, Upload};
use super::room::Room;
use super::{Inner, Stored, TIME};
use crate::multipart::Multipart;
use crate::objects::failure;
use crate::reach::Store;
use engine::digest::Hasher;
use model::artifact::{Bitfield, DigestKind, Tree};
use model::notes::Notes;
use model::object::Here;
use model::parts::{self, Cut, Way};
use model::place::{Expected, Failure};
use opendal::{Buffer, ErrorKind};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Instant;
use tokio::sync::{OnceCell, Semaphore};
use tokio::task::JoinSet;

/// How many parts are on their way at a time, of all files together.
const PARTS_AT_ONCE: usize = 8;

/// The most bytes that are held in memory until they are sent, unless four
/// parts are more.
const MOST_IN_MEMORY: u64 = 128 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct Direct {
    /// The bucket as one that takes parts, if it does.
    bucket: Option<Arc<Multipart>>,
    room: Arc<Room>,
    turns: Arc<Semaphore>,
    /// When the first chunk can have been asked for, at the earliest.
    since: Instant,
    /// How long a chunk lately took to come, in milliseconds.
    pace: OnceLock<AtomicU64>,
    /// For each entry of the tree, what has come of it.
    files: Vec<Mutex<Coming>>,
}

/// What has come of a file.
#[derive(Debug)]
enum Coming {
    /// It is sent in one request once all its chunks are here.
    Whole(Chunks),
    Parts(Box<Parts>),
    /// It is made whole on this machine, and not here.
    Staged,
}

/// A file that is sent in parts.
#[derive(Debug)]
struct Parts {
    cut: Cut,
    /// The parts that are not whole yet, but have some of their chunks.
    here: HashMap<u64, Arc<Filling>>,
    /// The tag of each part that is in the store.
    there: BTreeMap<u64, String>,
    /// What the store calls the upload, once it was told of it.
    upload: Arc<OnceCell<String>>,
    /// The parts that are on their way.
    sending: JoinSet<Result<(), Failure>>,
    /// Why one of them did not get there.
    failed: Option<Failure>,
    record: Option<Record>,
    /// Whether it was looked for what an earlier run left.
    looked: bool,
    /// What the engine noted in that run.
    noted: Vec<u8>,
}

impl Direct {
    pub(super) fn new(store: &Store, tree: &Tree, staging: &Path) -> Self {
        let bucket = store.parts.clone();
        let mut largest = 0;
        let files = (0..tree.entries().len())
            .map(|file| {
                let cut = cut_of(tree, file);
                let way = parts::way(cut.count(), bucket.is_some(), false);
                if way == Way::Parts {
                    largest = largest.max(cut.each().saturating_mul(tree.chunk_size().into()));
                }
                Mutex::new(Coming::new(way, cut))
            })
            .collect();
        let most = MOST_IN_MEMORY.max(largest.saturating_mul(4));
        let beside = staging.parent().unwrap_or(staging).to_owned();
        Self {
            bucket,
            room: Room::new(most, tree.chunk_size(), beside),
            turns: Arc::new(Semaphore::new(PARTS_AT_ONCE)),
            since: Instant::now(),
            pace: OnceLock::new(),
            files,
        }
    }
}

fn cut_of(tree: &Tree, file: usize) -> Cut {
    let chunks = tree.file_chunks(file);
    Cut::of(chunks.end - chunks.start, tree.chunk_size())
}

impl Coming {
    fn new(way: Way, cut: Cut) -> Self {
        match way {
            Way::Whole => Self::Whole(Chunks::new()),
            Way::Parts => Self::Parts(Box::new(Parts {
                cut,
                here: HashMap::new(),
                there: BTreeMap::new(),
                upload: Arc::default(),
                sending: JoinSet::new(),
                failed: None,
                record: None,
                looked: false,
                noted: Vec::new(),
            })),
            Way::Staged => Self::Staged,
        }
    }

    fn parts(&mut self) -> Option<&mut Parts> {
        match self {
            Self::Parts(parts) => Some(parts),
            Self::Whole(_) | Self::Staged => None,
        }
    }
}

impl Parts {
    /// Takes in what became of a part.
    fn learn(&mut self, ended: Result<Result<(), Failure>, tokio::task::JoinError>) {
        let ended = ended.unwrap_or_else(|stopped| {
            Err(Failure::Fatal(format!("sending was cut short: {stopped}")))
        });
        if let Err(why) = ended {
            self.failed.get_or_insert(why);
        }
    }

    fn add(&mut self, line: &Line) -> Result<(), Failure> {
        self.record
            .as_mut()
            .map_or(Ok(()), |record| record.add(line))
    }
}

/// What it takes to send a part of a file.
struct Sending {
    place: Weak<Inner>,
    file: usize,
    bucket: Arc<Multipart>,
    key: String,
    /// What the object is to be kept with.
    kept: Option<String>,
    upload: Arc<OnceCell<String>>,
    turns: Arc<Semaphore>,
}

impl Sending {
    /// Sends part `part` once it is its turn, and writes down that it is
    /// there.
    async fn send(self, part: u64, filling: Arc<Filling>) -> Result<(), Failure> {
        let sent = loop {
            let turn = self.turns.acquire().await;
            filling.has_its_turn();
            // The store is told of the file when the first part of it
            // leaves.
            let upload = self.upload.get_or_try_init(|| self.begin()).await?;
            let bytes = filling.bytes();
            let sent = self.bucket.part(&self.key, upload, part, bytes).await;
            drop(turn);
            match filling.given_up() {
                Some(Failure::Unreachable(_)) if sent.is_err() => filling.is_whole().await,
                Some(why) if sent.is_err() => return Err(why),
                _ => break sent,
            }
        };
        drop(filling);
        let place = self.place()?;
        let tag = sent.map_err(|e| place.not_taken(self.file, &e))?;
        place.is_sent(self.file, part, tag)
    }

    async fn begin(&self) -> Result<String, Failure> {
        let kept = self.kept.as_deref().map(|kept| (TIME, kept));
        let begun = self.bucket.begin(&self.key, kept).await;
        let place = self.place()?;
        let id = begun.map_err(|e| place.not_taken(self.file, &e))?;
        place.is_begun(self.file, id.clone())?;
        Ok(id)
    }

    fn place(&self) -> Result<Stored, Failure> {
        let place = self.place.upgrade().map(Stored);
        place.ok_or_else(|| Failure::Fatal("the copy was given up".into()))
    }
}

/// The tag S3 gives an object that was put together from parts with these
/// tags: the MD5 of theirs, and how many they are. `None` if they are not
/// all what an MD5 is written as.
fn tag_of_parts(tags: &[String]) -> Option<String> {
    let mut all = Hasher::new(DigestKind::Md5);
    for tag in tags {
        let md5 = model::hex::decode(tag.trim_matches('"'))?;
        (md5.len() == 16).then(|| all.update(&md5))?;
    }
    let digest = all.finish();
    let md5 = model::hex::encode(digest.bytes());
    Some(format!("{md5}-{}", tags.len()))
}

impl Stored {
    /// Has files sent to the bucket as they arrive, and not made whole on
    /// this machine first. It is for a copy that nobody else reads from
    /// while it goes on: what has been sent is not here any more. Drives and
    /// `WebDAV` take a file only whole and in order, and are left as they
    /// are. It has to be the first thing that is done with a place.
    #[must_use]
    pub fn directly(mut self) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.0)
            && inner.store.native.is_none()
            && inner.store.dav.is_none()
        {
            inner.direct = Some(Direct::new(&inner.store, &inner.tree, &inner.staging));
        }
        self
    }

    /// The same, with no more than this in memory at a time.
    #[cfg(test)]
    pub(crate) fn with_room_for(mut self, most: u64) -> Self {
        let inner = Arc::get_mut(&mut self.0).unwrap();
        let beside = inner.staging.with_file_name("beside");
        let room = Room::new(most, inner.tree.chunk_size(), beside);
        inner.direct.as_mut().unwrap().room = room;
        self
    }

    /// Whether `file` is made whole on this machine before it is sent.
    pub(super) fn is_staged(&self, file: usize) -> bool {
        self.0.direct.is_none()
            || matches!(self.coming(file).as_deref(), Ok(Coming::Staged) | Err(_))
    }

    fn direct(&self) -> Result<&Direct, Failure> {
        let direct = self.0.direct.as_ref();
        direct.ok_or_else(|| Failure::Fatal("files are not sent as they arrive here".into()))
    }

    fn coming(&self, file: usize) -> Result<MutexGuard<'_, Coming>, Failure> {
        let coming = self.direct()?.files.get(file);
        let coming = coming.ok_or_else(|| Failure::Fatal(format!("there is no file {file}")))?;
        Ok(coming.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn bucket(&self) -> Result<Arc<Multipart>, Failure> {
        let bucket = self.direct()?.bucket.clone();
        bucket.ok_or_else(|| Failure::Fatal("this store takes no parts".into()))
    }

    /// What the object of `file` is to be kept with.
    fn kept_with(&self, file: usize) -> Option<String> {
        let recorded = self.0.tree.metadata(file)?.modified?;
        self.0.keeps_times.then(|| Self::time_kept(recorded))
    }

    /// The bytes of `file` are wanted again before it may have its name.
    pub(super) fn is_wanted_again(&self, file: usize) {
        if let Ok(mut coming) = self.coming(file) {
            let cut = cut_of(&self.0.tree, file);
            let any_order = self.0.store.parts.is_some();
            *coming = Coming::new(parts::way(cut.count(), any_order, true), cut);
        }
    }

    /// How many chunks of `file` leave together.
    pub(super) fn chunks_in_a_part(&self, file: usize) -> u64 {
        match self.coming(file).as_deref() {
            Ok(Coming::Parts(parts)) => parts.cut.each(),
            Ok(Coming::Whole(_) | Coming::Staged) | Err(_) => 1,
        }
    }

    /// The path of the record of what was sent of `file`.
    fn record_of(&self, file: usize) -> Result<std::path::PathBuf, Failure> {
        let bucket = self.bucket()?;
        let place = self.named(file);
        Ok(Record::path(&self.0.staging, bucket.address(), &place))
    }

    /// Takes a chunk of `file`, and sends the part it is of if that can go.
    pub(super) fn take(&self, file: usize, offset: u64, data: &[u8]) -> Result<(), Failure> {
        let direct = self.direct()?;
        let chunk = offset / u64::from(self.0.tree.chunk_size());
        let kept = direct.room.keep(data)?;
        let mut coming = self.coming(file)?;
        let parts = match &mut *coming {
            Coming::Whole(chunks) => {
                chunks.insert(chunk, Arc::new(kept));
                return Ok(());
            }
            Coming::Parts(parts) => parts,
            Coming::Staged => return Ok(()),
        };
        while let Some(ended) = parts.sending.try_join_next() {
            parts.learn(ended);
        }
        if let Some(why) = &parts.failed {
            return Err(why.clone());
        }
        let part = parts.cut.part_of(chunk);
        let filling = Arc::clone(parts.here.entry(part).or_insert_with(|| {
            let (first, end) = parts.cut.chunks_of(part);
            let size = u64::from(self.0.tree.chunk_size());
            let bytes = (end * size).min(self.size(file)) - first * size;
            Filling::new(&direct.room, (first, end), bytes)
        }));
        let pace = direct.pace.get_or_init(|| {
            let first = direct.since.elapsed().as_millis();
            AtomicU64::new(u64::try_from(first).unwrap_or(u64::MAX))
        });
        let came = filling.take(chunk, kept, pace.load(Ordering::Relaxed));
        pace.store(came.pace, Ordering::Relaxed);
        if came.whole {
            parts.here.remove(&part);
        }
        if !came.begin {
            return Ok(());
        }
        let way = Sending {
            // The parts on their way do not keep the copy alive. If it is
            // given up they are, too.
            place: Arc::downgrade(&self.0),
            file,
            bucket: self.bucket()?,
            key: self.key(file),
            kept: self.kept_with(file),
            upload: Arc::clone(&parts.upload),
            turns: Arc::clone(&direct.turns),
        };
        let sending = way.send(part, filling);
        parts.sending.spawn_on(sending, &self.0.runtime);
        Ok(())
    }

    /// Writes down that part `part` of `file` is in the store.
    fn is_sent(&self, file: usize, part: u64, tag: String) -> Result<(), Failure> {
        let mut coming = self.coming(file)?;
        let Some(parts) = coming.parts() else {
            return Ok(());
        };
        parts.there.insert(part, tag.clone());
        parts.add(&Line::Part(part, Some(tag)))
    }

    /// Writes down what the store calls the upload of `file`.
    fn is_begun(&self, file: usize, id: String) -> Result<(), Failure> {
        let (path, kept) = (self.record_of(file)?, self.kept_with(file));
        let mut coming = self.coming(file)?;
        let Some(parts) = coming.parts() else {
            return Ok(());
        };
        if parts.record.is_none() {
            parts.record = Some(Record::create(&path)?);
        }
        let each = parts.cut.each();
        parts.add(&Line::Upload(Upload { id, each, kept }))
    }

    /// What it means that the store did not take something of `file`.
    fn not_taken(&self, file: usize, error: &opendal::Error) -> Failure {
        let place = self.named(file);
        if error.kind() != ErrorKind::NotFound {
            return failure(error, &place, "written", self.0.store.refused);
        }
        // What was written down of it is of no use, to nobody.
        let record = self
            .coming(file)
            .ok()
            .and_then(|mut coming| coming.parts().and_then(|parts| parts.record.take()));
        let removed = record.map_or(Ok(()), Record::remove);
        removed.err().unwrap_or_else(|| {
            Failure::Unreachable(format!(
                "{place} cannot be written: the store does not have the parts any more that it \
                 was sent. Run the command again."
            ))
        })
    }

    /// Sends what is left of `file`, which is whole, and has the store give
    /// it its name.
    pub(super) async fn send_directly(self, file: usize) -> Result<(), Failure> {
        let chunks = match &mut *self.coming(file)? {
            Coming::Whole(chunks) => Some(std::mem::take(chunks)),
            Coming::Parts(_) => None,
            Coming::Staged => return Err(Failure::Fatal("this file is not here".into())),
        };
        let tag = match chunks {
            Some(chunks) => self.send_whole(file, chunks).await?,
            None => self.put_together(file).await?,
        };
        if let Some(tag) = tag {
            self.set_validator(file, &tag);
        }
        self.set_there(file);
        Ok(())
    }

    async fn send_whole(&self, file: usize, chunks: Chunks) -> Result<Option<String>, Failure> {
        let leaving = self.direct()?.room.leaving();
        let bytes = Buffer::from(read(chunks.values().cloned().collect()).await?);
        let key = self.key(file);
        let mut writing = self.0.store.operator.write_with(&key, bytes);
        if let Some(kept) = self.kept_with(file) {
            writing = writing.user_metadata([(TIME.to_owned(), kept)]);
        }
        let done = writing.await;
        drop((chunks, leaving));
        let wrong = |e| failure(&e, &self.named(file), "written", self.0.store.refused);
        Ok(done.map_err(wrong)?.etag().map(str::to_owned))
    }

    /// Has the store put `file` together once every part of it is there.
    async fn put_together(&self, file: usize) -> Result<Option<String>, Failure> {
        let mut sending = match self.coming(file)?.parts() {
            Some(parts) => std::mem::take(&mut parts.sending),
            None => JoinSet::new(),
        };
        while let Some(ended) = sending.join_next().await {
            if let Some(parts) = self.coming(file)?.parts() {
                parts.learn(ended);
            }
        }
        let (upload, tags) = match self.coming(file)?.parts() {
            Some(parts) => match &parts.failed {
                Some(why) => return Err(why.clone()),
                None => (
                    parts.upload.get().cloned(),
                    parts.there.values().cloned().collect::<Vec<String>>(),
                ),
            },
            None => (None, Vec::new()),
        };
        let all = tags.len() as u64 == cut_of(&self.0.tree, file).count();
        let Some(upload) = upload.filter(|_| all) else {
            return Err(Failure::Fatal(format!(
                "not every part of {} was sent",
                self.named(file)
            )));
        };
        let (bucket, key) = (self.bucket()?, self.key(file));
        let tag = match bucket.finish(&key, &upload, &tags).await {
            Ok(tag) => tag,
            // It may have done so, and the answer that said it was lost.
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let tag = self.is_made_of(file, &tags).await?;
                if tag.is_none() {
                    self.forget(file).await?;
                    return Err(self.not_taken(file, &e));
                }
                tag
            }
            Err(e) => return Err(self.not_taken(file, &e)),
        };
        let record = self.coming(file)?.parts().and_then(|p| p.record.take());
        record.map_or(Ok(()), Record::remove)?;
        Ok(tag)
    }

    /// The tag of the object of `file`, if it is one that was put together
    /// from parts with these tags.
    async fn is_made_of(&self, file: usize, tags: &[String]) -> Result<Option<String>, Failure> {
        let found = match self.0.store.operator.stat(&self.key(file)).await {
            Ok(found) => found,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(self.not_taken(file, &e)),
        };
        let tag = found.etag().map(|tag| tag.trim_matches('"'));
        let is_ours = found.content_length() == self.size(file)
            && tag.is_some_and(|tag| Some(tag) == tag_of_parts(tags).as_deref());
        Ok(found.etag().filter(|_| is_ours).map(str::to_owned))
    }

    /// Finds what an earlier run sent of `file` and wrote down, if the store
    /// still has it. That is done once.
    pub(super) fn look_for_parts(&self, file: usize) -> Result<(), Failure> {
        let (upload, there, each) = {
            let mut coming = self.coming(file)?;
            let Some(parts) = coming.parts().filter(|parts| !parts.looked) else {
                return Ok(());
            };
            parts.looked = true;
            let Some((record, earlier)) = Record::open(&self.record_of(file)?)? else {
                return Ok(());
            };
            parts.record = Some(record);
            parts.noted = earlier.notes;
            (earlier.upload, earlier.parts, parts.cut.each())
        };
        let Some(upload) = upload else {
            return Ok(());
        };
        let same = upload.each == each && upload.kept == self.kept_with(file);
        let (this, id) = (self.clone(), upload.id.clone());
        let has = same
            && self.wait(async move {
                match this.bucket()?.has(&this.key(file), &id).await {
                    // It may let parts be sent and not be listed.
                    Err(e) if e.kind() == ErrorKind::PermissionDenied => Ok(true),
                    has => has.map_err(|e| this.not_taken(file, &e)),
                }
            })?;
        if let Some(parts) = self.coming(file)?.parts() {
            parts.upload = Arc::new(OnceCell::new_with(Some(upload.id)));
            if has {
                parts.there = there;
                return Ok(());
            }
        }
        self.throw_away(file)
    }

    /// What the engine noted of `file` in an earlier run, `most` bytes of
    /// it, if what that run sent is there to go with it.
    pub(super) fn noted(&self, file: usize, most: usize) -> Result<Vec<u8>, Failure> {
        self.look_for_parts(file)?;
        let mut coming = self.coming(file)?;
        let mut noted = coming
            .parts()
            .map_or(Vec::new(), |parts| parts.noted.clone());
        noted.truncate(most);
        Ok(noted)
    }

    /// Writes down what the engine notes of `file`.
    pub(super) fn write_down(&self, file: usize, at: u64, data: &[u8]) -> Result<(), Failure> {
        let mut coming = self.coming(file)?;
        // A file that is sent in one request is never carried on with.
        let Some(parts) = coming.parts() else {
            return Ok(());
        };
        if parts.record.is_none() {
            parts.record = Some(Record::create(&self.record_of(file)?)?);
        }
        parts.add(&Line::note(at, data))
    }

    /// How much of `file` the store has from an earlier run. The chunks of a
    /// part count as held if each was noted with the digest that is
    /// `expected` of it. A part of which that is not so is sent again.
    pub(super) fn carry_on(
        &self,
        file: usize,
        expected: &Expected<'_>,
        held: &mut Bitfield,
    ) -> Result<Here, Failure> {
        self.look_for_parts(file)?;
        let start = self.0.tree.file_chunks(file).start;
        let mut coming = self.coming(file)?;
        let Some(parts) = coming.parts() else {
            return Ok(Here::Nothing);
        };
        let noted = Notes::read(&std::mem::take(&mut parts.noted));
        let is_right = |chunk: u64| {
            let digest = noted.as_ref().and_then(|noted| noted.digest(chunk));
            digest.is_some() && digest == expected(start + chunk)
        };
        for part in parts.there.keys().copied().collect::<Vec<_>>() {
            let (first, end) = parts.cut.chunks_of(part);
            if first < end && (first..end).all(is_right) {
                (first..end).for_each(|chunk| held.set(start + chunk));
            } else {
                parts.there.remove(&part);
                parts.add(&Line::Part(part, None))?;
            }
        }
        Ok(match parts.there.len() as u64 {
            0 => Here::Nothing,
            some if some < parts.cut.count() => Here::Part,
            _ => Here::Whole,
        })
    }

    /// Throws away what has come of `file`, here and in the store.
    pub(super) fn throw_away(&self, file: usize) -> Result<(), Failure> {
        if self.is_staged(file) {
            return Ok(());
        }
        {
            let mut coming = self.coming(file)?;
            let parts = match &mut *coming {
                Coming::Whole(chunks) => {
                    chunks.clear();
                    return Ok(());
                }
                Coming::Parts(parts) => parts,
                Coming::Staged => return Ok(()),
            };
            // Nothing has: there is no reason to ask for anything.
            if parts.here.is_empty() && parts.sending.is_empty() && parts.record.is_none() {
                return Ok(());
            }
        }
        let this = self.clone();
        self.wait(async move { this.forget(file).await })
    }

    async fn forget(&self, file: usize) -> Result<(), Failure> {
        let (mut sending, upload) = match self.coming(file)?.parts() {
            Some(parts) => (
                std::mem::take(&mut parts.sending),
                std::mem::take(&mut parts.upload),
            ),
            None => return Ok(()),
        };
        sending.shutdown().await;
        if let Some(upload) = upload.get() {
            // The store may have thrown it away itself, or not let it be
            // done. Either is no reason to stop.
            let _ = self.bucket()?.abort(&self.key(file), upload).await;
        }
        let mut coming = self.coming(file)?;
        let Some(parts) = coming.parts() else {
            return Ok(());
        };
        let fresh = Coming::new(Way::Parts, parts.cut);
        let record = parts.record.take();
        *coming = fresh;
        if let Some(parts) = coming.parts() {
            parts.looked = true;
        }
        record.map_or(Ok(()), Record::remove)
    }

    /// Reads back a chunk of `file` that is here.
    pub(super) fn read_here(&self, file: usize, offset: u64, len: u32) -> Result<Vec<u8>, Failure> {
        let chunk = offset / u64::from(self.0.tree.chunk_size());
        let coming = self.coming(file)?;
        let kept = match &*coming {
            Coming::Whole(chunks) => chunks.get(&chunk),
            Coming::Parts(_) | Coming::Staged => None,
        };
        let bytes = kept.map(|kept| kept.bytes()).transpose()?;
        let bytes = bytes.filter(|bytes| bytes.len() == len as usize);
        let bytes =
            bytes.ok_or_else(|| Failure::Absent(format!("{} is sent", self.named(file))))?;
        Ok(bytes.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `md5sum` has it of the 32 bytes that two digests are.
    #[test]
    fn an_object_made_of_parts_has_the_tag_s3_gives_it() {
        let tags = [
            "\"d41d8cd98f00b204e9800998ecf8427e\"".to_owned(),
            "f96b697d7cb7938d525a2f31aaf161d0".to_owned(),
        ];
        let expected = "0bf0e653084bd289e69ee4a069dcee6f-2";
        assert_eq!(tag_of_parts(&tags).as_deref(), Some(expected));
        assert_eq!(tag_of_parts(&["\"part-1\"".to_owned()]), None);
        assert_eq!(tag_of_parts(&["\"00ff\"".to_owned()]), None);
    }
}
