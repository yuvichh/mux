//! A part of a file that may leave before all of it is here.
//!
//! Several parts of a file arrive at the same time, each as slowly as a
//! share of the link makes it. If every one was held until it is whole, the
//! way to the store would stand idle for as long. So a request for a part is
//! begun with its first chunk, if they come quickly, and carries each as it
//! arrives. If they stop coming the request is given up, since no store
//! waits for long, and the part goes in another one when it is whole.

use super::room::{Kept, Leaving, Room};
use crate::sent::Following;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use model::parts;
use model::place::Failure;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// How long a request waits for the next chunk: three times as long as one
/// may take on average ([`parts::PACE_MILLIS`]), and less than a store waits.
const PATIENCE: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 15_000 });

/// Chunks that are here, by their number in the file.
pub(super) type Chunks = BTreeMap<u64, Arc<Kept>>;

#[derive(Debug)]
pub(super) struct Filling {
    room: Arc<Room>,
    /// Its first chunk, and the one after its last.
    first: u64,
    end: u64,
    /// How many bytes it has when it is whole.
    size: u64,
    state: Mutex<State>,
    /// Told when a chunk has come.
    more: Notify,
}

#[derive(Debug, Default)]
struct State {
    chunks: Chunks,
    /// How many chunks are here from the first on, without a gap.
    in_a_row: u64,
    /// When the first of them came.
    since: Option<Instant>,
    /// Whether it was said that the part is to be sent.
    begun: bool,
    /// Whether it is its turn.
    turn: bool,
    /// Set once nothing keeps the part any more from being gone soon.
    leaving: Option<Leaving>,
    /// Why a request that carried the part had to be given up.
    given_up: Option<Failure>,
}

/// What a chunk that has come means for its part.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Came {
    /// The part is to be sent from now on. That is said once.
    pub(super) begin: bool,
    /// The part is whole.
    pub(super) whole: bool,
    /// How long a chunk takes to come, in milliseconds.
    pub(super) pace: u64,
}

impl Filling {
    pub(super) fn new(room: &Arc<Room>, (first, end): (u64, u64), size: u64) -> Arc<Self> {
        Arc::new(Self {
            room: Arc::clone(room),
            first,
            end,
            size,
            state: Mutex::default(),
            more: Notify::new(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a chunk, when one takes `usual` milliseconds to come as far as
    /// other parts show it.
    pub(super) fn take(&self, chunk: u64, kept: Kept, usual: u64) -> Came {
        let mut state = self.state();
        state.chunks.insert(chunk, Arc::new(kept));
        while state.chunks.contains_key(&(self.first + state.in_a_row)) {
            state.in_a_row += 1;
        }
        if state.in_a_row > 0 && state.since.is_none() {
            state.since = Some(Instant::now());
        }
        let taken = state.since.map_or(0, |since| since.elapsed().as_millis());
        let taken = u64::try_from(taken).unwrap_or(u64::MAX);
        let all = self.end - self.first;
        let pace = parts::pace(state.in_a_row, taken, usual);
        let leaves = parts::leaves(state.in_a_row, all, pace);
        let came = Came {
            begin: leaves && !state.begun,
            whole: state.in_a_row == all,
            pace,
        };
        state.begun |= leaves;
        self.may_be_gone_soon(&mut state);
        drop(state);
        self.more.notify_waiters();
        came
    }

    /// A part makes room if it is whole and it is its turn. Whoever waits
    /// for room may be the one that has the chunk another part waits for.
    fn may_be_gone_soon(&self, state: &mut State) {
        let soon = state.turn && state.in_a_row == self.end - self.first;
        if soon && state.leaving.is_none() {
            state.leaving = Some(self.room.leaving());
        }
    }

    pub(super) fn has_its_turn(&self) {
        let mut state = self.state();
        state.turn = true;
        self.may_be_gone_soon(&mut state);
    }

    /// Why a request had to be given up, if it was because of what it was
    /// to carry. The part has lost its turn then.
    pub(super) fn given_up(&self) -> Option<Failure> {
        let mut state = self.state();
        let why = state.given_up.take()?;
        state.turn = false;
        Some(why)
    }

    /// Waits until every chunk is here.
    pub(super) async fn is_whole(&self) {
        loop {
            let more = self.more.notified();
            if self.state().in_a_row == self.end - self.first {
                return;
            }
            more.await;
        }
    }

    /// The bytes of the part, for a request that carries them as they come.
    pub(super) fn bytes(self: &Arc<Self>) -> Following {
        let this = Arc::clone(self);
        let pieces = move || {
            let from = (Arc::clone(&this), this.first);
            stream::try_unfold(from, move |(this, at): (Arc<Self>, u64)| async move {
                if at == this.end {
                    return Ok(None);
                }
                let bytes = this.chunk(at).await;
                if let Err(why) = &bytes {
                    this.state().given_up = Some(why.clone());
                }
                Ok(Some((bytes?, (this, at + 1))))
            })
            .boxed()
        };
        Following::new(self.size, pieces)
    }

    async fn chunk(&self, chunk: u64) -> Result<Bytes, Failure> {
        let until = Instant::now() + PATIENCE;
        loop {
            let more = self.more.notified();
            let kept = self.state().chunks.get(&chunk).cloned();
            if let Some(kept) = kept {
                return read(vec![kept]).await.map(|mut bytes| bytes.remove(0));
            }
            if tokio::time::timeout_at(until, more).await.is_err() {
                return Err(Failure::Unreachable("the rest is not here yet".into()));
            }
        }
    }
}

/// The bytes of chunks, in the same order.
pub(super) async fn read(chunks: Vec<Arc<Kept>>) -> Result<Vec<Bytes>, Failure> {
    let all = |chunks: Vec<Arc<Kept>>| chunks.iter().map(|kept| kept.bytes()).collect();
    if !chunks.iter().any(|kept| kept.is_in_file()) {
        return all(chunks);
    }
    // Read where a thread may wait on the disk.
    let read = tokio::task::spawn_blocking(move || all(chunks));
    read.await.unwrap_or_else(|stopped| {
        Err(Failure::Fatal(format!(
            "reading for the store was cut short: {stopped}"
        )))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::TryStreamExt;

    /// A part of the chunks 3 to 6, each of two bytes but the last, and what
    /// they are held in.
    fn part() -> (Arc<Filling>, Arc<Room>, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let room = Room::new(8, 2, folder.path().to_owned());
        (Filling::new(&room, (3, 7), 7), room, folder)
    }

    impl Filling {
        /// Takes chunk `chunk`. Says whether the part is to be sent from
        /// then on, and whether it is whole.
        fn is_given(&self, chunk: u64, usual: u64) -> (bool, bool) {
            let bytes: &[u8] = match chunk {
                3 => b"aa",
                4 => b"bb",
                5 => b"cc",
                _ => b"d",
            };
            let came = self.take(chunk, self.room.keep(bytes).unwrap(), usual);
            (came.begin, came.whole)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_goes_with_its_first_chunk_if_they_come_quickly() {
        let (quick, ..) = part();
        assert_eq!(quick.is_given(4, 10), (false, false));
        assert_eq!(quick.is_given(3, 10), (true, false));
        assert_eq!(quick.is_given(5, 10), (false, false));
        assert_eq!(quick.is_given(6, 10), (false, true));

        // Nothing is known of the pace, and then it shows.
        let (slow, ..) = part();
        assert_eq!(slow.is_given(3, u64::MAX), (false, false));
        tokio::time::advance(Duration::from_secs(11)).await;
        assert_eq!(slow.is_given(4, u64::MAX), (false, false));
        tokio::time::advance(Duration::from_secs(11)).await;
        assert_eq!(slow.is_given(6, u64::MAX), (false, false));
        assert_eq!(slow.is_given(5, u64::MAX), (true, true));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_carries_chunks_as_they_come() {
        let (part, ..) = part();
        part.is_given(3, 0);
        let following = part.bytes();
        assert_eq!(following.size(), 7);
        let mut coming = following.pieces();
        assert_eq!(coming.try_next().await.unwrap().unwrap(), "aa");
        let rest = tokio::spawn(coming.try_collect::<Vec<Bytes>>());
        for chunk in [5, 4, 6] {
            tokio::time::sleep(PATIENCE * 2 / 3).await;
            part.is_given(chunk, 0);
        }
        // The fourth chunk came later than one is waited for, and with it
        // the fifth, which was here already.
        let why = rest.await.unwrap().unwrap_err();
        assert_eq!(part.given_up(), Some(why));
        assert_eq!(part.given_up(), None);

        // Another request begins at the start again.
        part.is_whole().await;
        let all: Vec<Bytes> = part.bytes().pieces().try_collect().await.unwrap();
        assert_eq!(all, ["aa", "bb", "cc", "d"]);
        assert_eq!(part.given_up(), None);
    }

    /// Whoever has a chunk that does not fit waits for a part to be gone. It
    /// must not wait for one that waits for that chunk.
    #[test]
    fn a_part_makes_room_only_when_it_is_whole_and_its_turn() {
        let (part, room, _folder) = part();
        part.has_its_turn();
        for chunk in 3..6 {
            part.is_given(chunk, 0);
        }
        // Six bytes of eight are held. This does not fit, and goes to the
        // file at once.
        assert!(room.keep(b"333").unwrap().is_in_file());
        part.is_given(6, 0);
        let waiting = std::thread::spawn({
            let room = Arc::clone(&room);
            move || room.keep(b"333").unwrap().is_in_file()
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiting.is_finished());
        drop(part);
        assert!(!waiting.join().unwrap());
    }
}
