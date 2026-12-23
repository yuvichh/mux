//! Reads ahead of whoever reads a file in order.
//!
//! How far is decided in [`model::ahead`]. Here it is fetched, and kept
//! until the system asks for it.

use super::files::locked;
use model::ahead::{self, Stretch};
use model::place::{Arrived, Failure, Source};
use std::collections::BTreeMap;
use std::fmt;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Notify, OnceCell};

/// How far one reader is read ahead of.
const MOST: u64 = 32 << 20;

/// What all of them may have in memory together, but for the little that
/// each has just read.
const ALL: u64 = 128 << 20;

/// How much of an answer that comes in order is handed on at once: as much
/// as a system asks for.
const PIECE: u64 = 128 << 10;

/// How much is asked for with one request where a request more costs
/// nothing, and an answer waits for a round trip each time.
const REQUEST: u64 = 1 << 20;

/// How far behind the reading something is still kept, for a system that
/// does not ask in order.
const BEHIND: u64 = 1 << 20;

/// In how many places one file is read ahead of at once.
const PLACES: usize = 8;

/// When nobody wants the rest of an answer any more, this much is still
/// read. A connection that is cut in the middle is of no use for the next
/// request, and a new one takes longer than that.
const LITTLE: u64 = 256 << 10;

/// How many readers there are to share what may be in memory.
#[derive(Debug, Default)]
pub(super) struct Readers(AtomicU64);

/// One of them, until this is dropped.
struct Counted(Arc<Readers>);

impl Counted {
    fn new(readers: &Arc<Readers>) -> Self {
        readers.0.fetch_add(1, Ordering::Relaxed);
        Self(readers.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A file that is open to be read.
pub(super) struct Ahead {
    source: Arc<dyn Source>,
    entry: usize,
    size: u64,
    readers: Arc<Readers>,
    /// What is read in order, the last that somebody went on with last.
    runs: Mutex<Vec<Arc<Run>>>,
    /// The last that was read of it, by whoever has some of it already.
    last: Mutex<Option<Piece>>,
    /// What was read of it before it became longer, and whether that is in it
    /// still.
    before: Option<Piece>,
    goes_on: OnceCell<bool>,
}

/// Some bytes of a file, by where they begin.
#[derive(Debug, Clone)]
pub(super) struct Piece {
    at: u64,
    bytes: Vec<u8>,
}

/// How many bytes are kept to see whether a file is another one by now.
const ENOUGH: usize = 256;

/// Somebody who reads in order.
struct Run {
    now: Mutex<Now>,
    came: Notify,
}

struct Now {
    at: Stretch,
    /// What is there or on its way and was not read yet, by where it begins.
    pieces: BTreeMap<u64, Part>,
    /// Something did not arrive, and nothing more will.
    is_broken: bool,
    counted: Option<Counted>,
}

struct Part {
    len: u64,
    /// How much of it nobody has read yet.
    unread: u64,
    /// How many wait for it. As long as somebody does it is kept.
    wanted: usize,
    bytes: Option<Vec<u8>>,
}

/// What came of looking for some bytes.
enum Found {
    All(Vec<u8>),
    OnTheirWay,
    Nowhere,
}

impl fmt::Debug for Ahead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let runs = locked(&self.runs);
        let at = runs.iter().map(|run| locked(&run.now).at);
        f.debug_list().entries(at).finish()
    }
}

impl Ahead {
    /// The file `entry` of a place, which has `size` bytes.
    pub(super) fn of(
        source: Arc<dyn Source>,
        entry: usize,
        size: u64,
        readers: Arc<Readers>,
    ) -> Self {
        Self {
            source,
            entry,
            size,
            readers,
            runs: Mutex::default(),
            last: Mutex::default(),
            before: None,
            goes_on: OnceCell::new(),
        }
    }

    /// The same for whoever has read `before` of it, when it was shorter.
    pub(super) fn after(mut self, before: Option<Piece>) -> Self {
        self.before = before;
        self
    }

    /// The last that was read of it, if anything was.
    pub(super) fn last_read(&self) -> Option<Piece> {
        locked(&self.last).clone().or_else(|| self.before.clone())
    }

    /// Whether anything was read of it.
    pub(super) fn has_begun(&self) -> bool {
        self.last_read().is_some()
    }

    /// Whether another file has taken the place of the one that somebody has
    /// begun to read.
    pub(super) fn is_another(&self) -> bool {
        self.goes_on.get() == Some(&false)
    }

    /// Sees whether what was read before the file became longer is in it
    /// still. Something may have been written to its end, or it is another.
    async fn go_on(&self) -> Result<(), Failure> {
        let Some(before) = &self.before else {
            return Ok(());
        };
        let still = async || {
            let len = u32::try_from(before.bytes.len()).unwrap_or(u32::MAX);
            let now = self.source.read(self.entry, before.at, len).await?;
            Ok(now == before.bytes)
        };
        if *self.goes_on.get_or_try_init(still).await? {
            return Ok(());
        }
        Err(Failure::Changed("another file has taken its place".into()))
    }

    /// The `len` bytes from `offset`, which lie within the file.
    pub(super) async fn read(&self, offset: u64, len: u32) -> Result<Vec<u8>, Failure> {
        self.go_on().await?;
        let end = offset + u64::from(len);
        let bytes = if let Some(run) = self.join(offset, end)
            && let Some(bytes) = run.wait_for(offset, end).await
        {
            bytes
        } else {
            self.source.read(self.entry, offset, len).await?
        };
        let kept = bytes.len().saturating_sub(ENOUGH);
        *locked(&self.last) = Some(Piece {
            at: offset + kept as u64,
            bytes: bytes[kept..].to_vec(),
        });
        Ok(bytes)
    }

    /// Whoever reads in order there, once it is on its way what they read
    /// and what they will read next. `None` if they read nothing next.
    fn join(&self, offset: u64, end: u64) -> Option<Arc<Run>> {
        if offset == 0 && end >= self.size {
            return None;
        }
        let run = {
            let mut runs = locked(&self.runs);
            // What is fetched ahead of one may reach past where another is.
            let nearest = runs.iter().enumerate().filter_map(|(at, run)| {
                let now = locked(&run.now);
                let away = now.at.next.abs_diff(offset);
                now.goes_on(offset, end).then_some((away, at))
            });
            let run = match nearest.min() {
                Some((_, at)) => runs.remove(at),
                None => Arc::new(Run::begin(offset)),
            };
            if runs.len() == PLACES {
                runs.remove(0);
            }
            runs.push(run.clone());
            run
        };
        let mut now = locked(&run.now);
        let before = now.at;
        let share = ahead::share(self.readers.0.load(Ordering::Relaxed), ALL, MOST);
        now.at = ahead::read(before, offset, end - offset, self.size, share);
        let till = now.at.till;
        if offset == before.till && till <= end {
            return None;
        }
        if till > before.till {
            let readers = &self.readers;
            now.counted.get_or_insert_with(|| Counted::new(readers));
            self.fetch(&run, &mut now, before.till, till);
        }
        now.want(offset, end);
        drop(now);
        Some(run)
    }

    fn fetch(&self, run: &Arc<Run>, now: &mut Now, from: u64, till: u64) {
        let is_shared = self.source.capabilities().multiplexed;
        let (each, request) = if is_shared {
            (REQUEST, REQUEST)
        } else {
            (PIECE, till - from)
        };
        let mut at = from;
        while at < till {
            let len = each.min(till - at);
            let piece = Part {
                len,
                unread: len,
                wanted: 0,
                bytes: None,
            };
            now.pieces.insert(at, piece);
            at += len;
        }
        let mut at = from;
        while at < till {
            let end = till.min(at + request);
            let (source, run) = (self.source.clone(), Arc::downgrade(run));
            tokio::spawn(bring(source, self.entry, run, (at, end), each));
            at = end;
        }
    }
}

/// Fetches a part of a file with one request, and hands on `each` so many
/// bytes as they come.
async fn bring(
    source: Arc<dyn Source>,
    entry: usize,
    run: Weak<Run>,
    (mut at, till): (u64, u64),
    each: u64,
) {
    let arrived = Arrived::default();
    let brought = async {
        let mut reader = source.open(entry, at, till - at).await?;
        while at < till {
            let len = u32::try_from(each.min(till - at)).unwrap_or(u32::MAX);
            let bytes = reader.read(len, &arrived).await?;
            match run.upgrade() {
                Some(run) => run.put(at, bytes),
                None if till - at > LITTLE => break,
                None => {}
            }
            at += u64::from(len);
        }
        Ok::<_, Failure>(())
    };
    // Whoever waits for it asks for it themselves then, and hears why not.
    if let Err(failure) = brought.await
        && let Some(run) = run.upgrade()
    {
        tracing::debug!("reading ahead has stopped: {failure}");
        run.give_up();
    }
}

impl Run {
    fn begin(offset: u64) -> Self {
        Self {
            now: Mutex::new(Now {
                at: ahead::begin(offset),
                pieces: BTreeMap::new(),
                is_broken: false,
                counted: None,
            }),
            came: Notify::new(),
        }
    }

    fn put(&self, at: u64, bytes: Vec<u8>) {
        if let Some(piece) = locked(&self.now).pieces.get_mut(&at) {
            piece.bytes = Some(bytes);
        }
        self.came.notify_waiters();
    }

    fn give_up(&self) {
        let mut now = locked(&self.now);
        now.is_broken = true;
        now.pieces.retain(|_, piece| piece.bytes.is_some());
        drop(now);
        self.came.notify_waiters();
    }

    /// The bytes there, once they have come. `None` if they will not.
    async fn wait_for(&self, offset: u64, end: u64) -> Option<Vec<u8>> {
        loop {
            let mut came = pin!(self.came.notified());
            came.as_mut().enable();
            match locked(&self.now).take(offset, end) {
                Found::All(bytes) => return Some(bytes),
                Found::Nowhere => return None,
                Found::OnTheirWay => {}
            }
            came.await;
        }
    }
}

impl Now {
    fn goes_on(&self, offset: u64, end: u64) -> bool {
        !self.is_broken
            && ahead::goes_on(self.at, offset, BEHIND)
            && self.has(offset, end.min(self.at.till))
    }

    /// Where the piece begins that has the byte at `offset`.
    fn piece_at(&self, offset: u64) -> Option<u64> {
        let (&at, piece) = self.pieces.range(..=offset).next_back()?;
        (offset < at + piece.len).then_some(at)
    }

    /// Whether all of it is there or on its way.
    fn has(&self, mut offset: u64, end: u64) -> bool {
        while offset < end {
            let Some(at) = self.piece_at(offset) else {
                return false;
            };
            offset = at + self.pieces[&at].len;
        }
        true
    }

    /// Notes that somebody waits for what is there from `offset` to `end`.
    fn want(&mut self, offset: u64, end: u64) {
        let first = self.piece_at(offset).unwrap_or(offset);
        for (_, piece) in self.pieces.range_mut(first..end) {
            piece.wanted += 1;
        }
    }

    /// Takes what is there of a file from `offset` to `end`, for somebody
    /// who waited for it. What was read is not kept: the system does that.
    fn take(&mut self, offset: u64, end: u64) -> Found {
        if !self.has(offset, end) {
            return Found::Nowhere;
        }
        let first = self.piece_at(offset).unwrap_or(offset);
        let mut pieces = self.pieces.range(first..end);
        if pieces.any(|(_, piece)| piece.bytes.is_none()) {
            return Found::OnTheirWay;
        }
        // Most often it is just one piece.
        if first == offset
            && self
                .pieces
                .get(&first)
                .is_some_and(|it| it.len == end - offset && it.wanted == 1)
        {
            let bytes = self.pieces.remove(&first).and_then(|piece| piece.bytes);
            self.tidy();
            return bytes.map_or(Found::Nowhere, Found::All);
        }
        let mut all = Vec::with_capacity(usize::try_from(end - offset).unwrap_or(0));
        for (&at, piece) in self.pieces.range_mut(first..end) {
            let from = offset.max(at) - at;
            let till = end.min(at + piece.len) - at;
            piece.unread = piece.unread.saturating_sub(till - from);
            piece.wanted = piece.wanted.saturating_sub(1);
            let range = usize::try_from(from).ok().zip(usize::try_from(till).ok());
            let bytes = piece.bytes.as_deref().zip(range);
            let Some(bytes) = bytes.and_then(|(bytes, (from, till))| bytes.get(from..till)) else {
                return Found::Nowhere;
            };
            all.extend_from_slice(bytes);
        }
        self.tidy();
        Found::All(all)
    }

    /// Drops what was read, and what was passed by.
    fn tidy(&mut self) {
        let kept = self.at.next.saturating_sub(BEHIND);
        let is_of_use = |at: &u64, piece: &Part| piece.unread > 0 && at + piece.len > kept;
        self.pieces
            .retain(|at, piece| piece.wanted > 0 || is_of_use(at, piece));
        if self.pieces.is_empty() {
            self.counted = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::place::{Capabilities, Description, Pending, Reader};
    use proptest::prelude::*;
    use std::time::Duration;

    const KIB: u64 = 1 << 10;

    /// A place with one large file that notes what is asked of it.
    #[derive(Debug)]
    struct Noted {
        is_shared: bool,
        asked: Mutex<Vec<(u64, u64)>>,
        /// How many bytes were taken from it.
        gave: AtomicU64,
        /// From here on nothing is given, for so many requests.
        breaks_at: u64,
        broken: AtomicU64,
    }

    #[derive(Debug)]
    struct Giving {
        of: Arc<Noted>,
        at: u64,
    }

    fn byte(at: u64) -> u8 {
        u8::try_from((at ^ (at >> 8) ^ (at >> 16)) & 0xff).unwrap()
    }

    fn bytes(offset: u64, len: u64) -> Vec<u8> {
        (offset..offset + len).map(byte).collect()
    }

    #[derive(Debug)]
    struct Shared(Arc<Noted>);

    impl Source for Shared {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                random_access: true,
                multiplexed: self.0.is_shared,
                near: false,
            }
        }

        fn describe(&self) -> Pending<'_, Description> {
            let why = Failure::Fatal("nobody asks what is there".into());
            Box::pin(std::future::ready(Err(why)))
        }

        fn open(&self, _: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
            self.0.asked.lock().unwrap().push((offset, len));
            let reader = Giving {
                of: self.0.clone(),
                at: offset,
            };
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok(Box::new(reader) as Box<dyn Reader>)
            })
        }
    }

    impl Reader for Giving {
        fn read<'a>(&'a mut self, len: u32, _: &'a Arrived) -> Pending<'a, Vec<u8>> {
            Box::pin(async move {
                let end = self.at + u64::from(len);
                if end > self.of.breaks_at && self.of.broken.load(Ordering::Relaxed) > 0 {
                    self.of.broken.fetch_sub(1, Ordering::Relaxed);
                    return Err(Failure::Unreachable("the line was cut".into()));
                }
                let given = bytes(self.at, u64::from(len));
                self.of.gave.fetch_add(u64::from(len), Ordering::Relaxed);
                self.at = end;
                Ok(given)
            })
        }
    }

    fn place(is_shared: bool, breaks_at: u64, broken: u64) -> Arc<Noted> {
        Arc::new(Noted {
            is_shared,
            asked: Mutex::default(),
            gave: AtomicU64::new(0),
            breaks_at,
            broken: AtomicU64::new(broken),
        })
    }

    fn open(place: &Arc<Noted>, size: u64) -> (Ahead, Arc<Readers>) {
        let readers = Arc::<Readers>::default();
        let source = Arc::new(Shared(place.clone()));
        (Ahead::of(source, 0, size, readers.clone()), readers)
    }

    async fn is_read(ahead: &Ahead, offset: u64, len: u64) {
        let read = ahead.read(offset, u32::try_from(len).unwrap()).await;
        assert!(read.unwrap() == bytes(offset, len), "{offset} {len}");
    }

    /// Reads all of a file as a system does: two requests at once.
    async fn read_all(ahead: &Ahead, from: u64, till: u64) {
        let mut at = from;
        while at < till {
            let one = PIECE.min(till - at);
            let other = PIECE.min(till - at - one);
            let both = async {
                if other > 0 {
                    is_read(ahead, at + one, other).await;
                }
            };
            tokio::join!(is_read(ahead, at, one), both);
            at += one + other;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_that_is_read_in_order_is_there_before_it_is_asked_for() {
        const SIZE: u64 = (40 << 20) + 5;
        for is_shared in [false, true] {
            let place = place(is_shared, SIZE, 0);
            let (ahead, readers) = open(&place, SIZE);
            let began = tokio::time::Instant::now();
            read_all(&ahead, 0, SIZE).await;
            // 160 times 20 ms, if it was fetched as it is asked for.
            let took = began.elapsed();
            assert!(took < Duration::from_millis(320), "{took:?}");
            let mut asked = place.asked.lock().unwrap().clone();
            asked.sort_unstable();
            let ends = asked.iter().map(|(offset, len)| offset + len);
            let begins = asked.iter().skip(1).map(|(offset, _)| *offset);
            assert!(ends.clone().take(asked.len() - 1).eq(begins), "{asked:?}");
            assert_eq!(ends.max(), Some(SIZE));
            assert!(asked.len() < 80, "{asked:?}");
            // Nothing is kept of it, and nobody is counted.
            let runs = ahead.runs.lock().unwrap();
            assert!(runs.iter().all(|run| locked(&run.now).pieces.is_empty()));
            assert_eq!(readers.0.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_jumps_about_fetches_only_what_they_read() {
        const SIZE: u64 = 40 << 20;
        let place = place(false, SIZE, 0);
        let (ahead, _) = open(&place, SIZE);
        let places = [30, 3, 17, 39, 0, 8, 25, 12, 34, 21, 5, 28].map(|it| it << 20);
        for offset in places {
            is_read(&ahead, offset, 16 * KIB).await;
        }
        let asked = place.asked.lock().unwrap();
        assert_eq!(*asked, places.map(|offset| (offset, 16 * KIB)));
        assert_eq!(ahead.runs.lock().unwrap().len(), PLACES);
    }

    #[tokio::test(start_paused = true)]
    async fn two_who_read_in_order_do_not_disturb_each_other() {
        const SIZE: u64 = 20 << 20;
        let place = place(false, SIZE, 0);
        let (ahead, _) = open(&place, SIZE);
        let half = SIZE / 2;
        tokio::join!(read_all(&ahead, 0, half), read_all(&ahead, half, SIZE));
        // Each began once, and went on from there.
        let asked = place.asked.lock().unwrap();
        let goes_on = |from: u64| asked.iter().any(|(offset, len)| offset + len == from);
        let mut begun = asked.iter().map(|(offset, _)| *offset);
        let begun: Vec<_> = begun.by_ref().filter(|&from| !goes_on(from)).collect();
        assert_eq!(begun, [0, half], "{asked:?}");
    }

    /// A program that reads much at once has a system ask for all of it
    /// before the first of it has come.
    #[tokio::test(start_paused = true)]
    async fn what_somebody_waits_for_is_not_fetched_twice() {
        const SIZE: u64 = 64 << 20;
        const EACH: u64 = 1 << 20;
        for is_shared in [false, true] {
            let place = place(is_shared, SIZE, 0);
            let (ahead, _) = open(&place, SIZE);
            let ahead = Arc::new(ahead);
            for first in (0..SIZE).step_by(16 << 20) {
                let mut at_once = tokio::task::JoinSet::new();
                for offset in (first..first + (16 << 20)).step_by(1 << 20) {
                    let ahead = ahead.clone();
                    at_once.spawn(async move { is_read(&ahead, offset, EACH).await });
                }
                while let Some(read) = at_once.join_next().await {
                    read.unwrap();
                }
            }
            let asked = place.asked.lock().unwrap();
            let all: u64 = asked.iter().map(|(_, len)| len).sum();
            assert_eq!(all, SIZE, "{asked:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_did_not_arrive_is_asked_for_again() {
        const SIZE: u64 = 20 << 20;
        for is_shared in [false, true] {
            let place = place(is_shared, 5 << 20, 2);
            let (ahead, _) = open(&place, SIZE);
            read_all(&ahead, 0, SIZE).await;
            // And if it cannot be had, whoever reads it hears why.
            place.broken.store(u64::MAX, Ordering::Relaxed);
            let (ahead, _) = open(&place, SIZE);
            read_all(&ahead, 0, 4 << 20).await;
            let len = u32::try_from(PIECE).unwrap();
            let failure = ahead.read(5 << 20, len).await.unwrap_err();
            assert!(matches!(failure, Failure::Unreachable(_)), "{failure}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_more_is_fetched_once_nobody_reads() {
        const SIZE: u64 = 200 << 20;
        let place = place(false, SIZE, 0);
        let (ahead, readers) = open(&place, SIZE);
        read_all(&ahead, 0, 8 << 20).await;
        assert_eq!(readers.0.load(Ordering::Relaxed), 1);
        let before = place.gave.load(Ordering::Relaxed);
        drop(ahead);
        assert_eq!(readers.0.load(Ordering::Relaxed), 0);
        tokio::time::sleep(Duration::from_secs(9)).await;
        let after = place.gave.load(Ordering::Relaxed);
        assert!(after - before <= 2 * (PIECE + LITTLE), "{before} {after}");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// However a file is read, what is read is what is in it.
        #[test]
        fn what_is_read_is_what_is_there(
            is_shared: bool,
            broken in 0_u64..3,
            reads in proptest::collection::vec((0_u64..3 << 20, 1_u64..300 * KIB, 0_u8..4), 1..60),
        ) {
            const SIZE: u64 = (3 << 20) - 7;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap();
            runtime.block_on(async {
                let place = place(is_shared, 1 << 20, broken);
                let (ahead, _) = open(&place, SIZE);
                let mut next = 0;
                let all = reads.into_iter().map(|(jump, len, how)| {
                    // Most go on where the one before has ended.
                    let offset = if how == 0 || next >= SIZE { jump.min(SIZE - 1) } else { next };
                    let len = len.min(SIZE - offset);
                    next = offset + len;
                    (offset, len)
                });
                let all: Vec<_> = all.collect();
                let ahead = Arc::new(ahead);
                for some in all.chunks(3) {
                    let mut at_once = tokio::task::JoinSet::new();
                    for &(offset, len) in some {
                        let (ahead, len) = (ahead.clone(), u32::try_from(len).unwrap());
                        at_once.spawn(async move { (offset, len, ahead.read(offset, len).await) });
                    }
                    while let Some(read) = at_once.join_next().await {
                        let (offset, len, read) = read.unwrap();
                        match read {
                            Ok(read) => assert!(read == bytes(offset, u64::from(len))),
                            Err(_) => assert!(broken > 0),
                        }
                    }
                }
            });
        }
    }
}
