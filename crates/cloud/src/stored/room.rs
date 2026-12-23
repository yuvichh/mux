//! Where the chunks of files are until they are sent.
//!
//! They are held in memory, up to a limit. When it is reached, whoever has
//! another waits for one that is leaving to be gone. If none is leaving,
//! waiting would not help: the chunk goes to a file of this machine. The
//! system removes that file when mux ends, however it ends.

use bytes::Bytes;
use model::parts;
use model::place::Failure;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

#[derive(Debug)]
pub(super) struct Room {
    /// The most bytes that are held in memory.
    most: u64,
    /// The size of a chunk, which is that of a place in the file.
    chunk: u64,
    /// The folder the file is made in, if it is.
    folder: PathBuf,
    state: Mutex<State>,
    /// Told when something has left.
    freed: Condvar,
    file: Mutex<Option<File>>,
}

#[derive(Debug, Default)]
struct State {
    /// How many bytes are held in memory.
    held: u64,
    /// How many requests are on their way, or about to be, that something
    /// held here goes with.
    leaving: usize,
    /// The places in the file that are free, and how many there are in all.
    free: Vec<u64>,
    places: u64,
}

/// A chunk that is held until it is sent. Dropping it makes room.
#[derive(Debug)]
pub(super) struct Kept {
    room: Arc<Room>,
    len: usize,
    at: At,
}

#[derive(Debug)]
enum At {
    Memory(Bytes),
    File(u64),
}

/// Says that something that is held is being sent, until it is dropped.
#[derive(Debug)]
pub(super) struct Leaving(Arc<Room>);

impl Room {
    pub(super) fn new(most: u64, chunk: u32, folder: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            most,
            chunk: u64::from(chunk),
            folder,
            state: Mutex::default(),
            freed: Condvar::new(),
            file: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Holds a chunk. This may wait, so it is called on a thread that can.
    pub(super) fn keep(self: &Arc<Self>, data: &[u8]) -> Result<Kept, Failure> {
        let size = data.len() as u64;
        let mut state = self.state();
        while !parts::fits(state.held, size, self.most) && state.leaving > 0 {
            state = self
                .freed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        let in_memory = parts::fits(state.held, size, self.most);
        let at = if in_memory {
            state.held += size;
            drop(state);
            At::Memory(Bytes::copy_from_slice(data))
        } else {
            let place = state.free.pop().unwrap_or_else(|| {
                state.places += 1;
                state.places - 1
            });
            drop(state);
            At::File(place)
        };
        let kept = Kept {
            room: Arc::clone(self),
            len: data.len(),
            at,
        };
        if let At::File(place) = kept.at {
            self.in_file(place, |file| file.write_all(data))?;
        }
        Ok(kept)
    }

    /// Says that something held here is about to be sent.
    pub(super) fn leaving(self: &Arc<Self>) -> Leaving {
        self.state().leaving += 1;
        Leaving(Arc::clone(self))
    }

    fn in_file(
        &self,
        place: u64,
        act: impl FnOnce(&mut File) -> std::io::Result<()>,
    ) -> Result<(), Failure> {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        let act = || {
            if file.is_none() {
                std::fs::create_dir_all(&self.folder)?;
                *file = Some(tempfile::tempfile_in(&self.folder)?);
            }
            let Some(file) = file.as_mut() else {
                return Ok(());
            };
            file.seek(SeekFrom::Start(place * self.chunk))?;
            act(file)
        };
        act().map_err(|e| {
            Failure::Fatal(format!(
                "Cannot hold what is waiting to be sent in {}. Check MUX_STAGING and free \
                 space: {e}",
                self.folder.display()
            ))
        })
    }
}

impl Kept {
    /// Whether the bytes have to be read from the file.
    pub(super) fn is_in_file(&self) -> bool {
        matches!(self.at, At::File(_))
    }

    pub(super) fn bytes(&self) -> Result<Bytes, Failure> {
        match &self.at {
            At::Memory(bytes) => Ok(bytes.clone()),
            At::File(place) => {
                let mut bytes = vec![0; self.len];
                self.room
                    .in_file(*place, |file| file.read_exact(&mut bytes))?;
                Ok(bytes.into())
            }
        }
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let mut state = self.room.state();
        match self.at {
            At::Memory(_) => state.held -= self.len as u64,
            At::File(place) => state.free.push(place),
        }
        drop(state);
        self.room.freed.notify_all();
    }
}

impl Drop for Leaving {
    fn drop(&mut self) {
        self.0.state().leaving -= 1;
        self.0.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn room(most: u64) -> (Arc<Room>, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        (Room::new(most, 4, folder.path().join("in")), folder)
    }

    /// What does not fit goes to the file, and a place in it is used again.
    #[test]
    fn chunks_are_held_in_memory_as_far_as_they_fit() {
        let (room, folder) = room(8);
        let first = room.keep(b"1111").unwrap();
        let second = room.keep(b"222").unwrap();
        assert!(!first.is_in_file() && !second.is_in_file());
        assert!(!folder.path().join("in").exists());

        let third = room.keep(b"3333").unwrap();
        let fourth = room.keep(b"44").unwrap();
        assert!(third.is_in_file() && fourth.is_in_file());
        for (kept, bytes) in [
            (&first, "1111"),
            (&second, "222"),
            (&third, "3333"),
            (&fourth, "44"),
        ] {
            assert_eq!(kept.bytes().unwrap(), bytes);
        }
        drop(third);
        let fifth = room.keep(b"5555").unwrap();
        assert_eq!(fifth.bytes().unwrap(), "5555");
        assert_eq!(fourth.bytes().unwrap(), "44");
        assert_eq!(room.state().places, 2);
        drop((first, second));
        assert!(!room.keep(b"6666").unwrap().is_in_file());
        drop((fourth, fifth));
        let state = room.state();
        assert_eq!((state.held, state.free.len()), (0, 2));
        drop(state);
        // The file is gone with the room.
        drop(room);
        let left = std::fs::read_dir(folder.path().join("in")).unwrap();
        assert_eq!(left.count(), 0);
    }

    #[test]
    fn a_chunk_that_does_not_fit_waits_for_one_that_is_leaving() {
        let (room, _folder) = room(4);
        let first = room.keep(b"1111").unwrap();
        let leaving = room.leaving();
        let waiting = std::thread::spawn({
            let room = Arc::clone(&room);
            move || room.keep(b"2222").unwrap().is_in_file()
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiting.is_finished());
        drop(first);
        assert!(!waiting.join().unwrap());

        // Nothing that is leaving makes room, and then nothing is leaving.
        let _first = room.keep(b"1111").unwrap();
        let waiting = std::thread::spawn({
            let room = Arc::clone(&room);
            move || room.keep(b"2222").unwrap().is_in_file()
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiting.is_finished());
        drop(leaving);
        assert!(waiting.join().unwrap());
    }
}
