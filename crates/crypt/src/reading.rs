//! Reading a file through its encryption, the one way or the other.

use crate::blocks::{self, BLOCK_LEN, Nonce, SEALED_LEN};
use crate::keys::Keys;
use model::place::{Arrived, Failure, Pending, Reader};
use std::future::poll_fn;
use std::sync::Arc;

/// The most bytes that are encrypted or decrypted on the thread that waits
/// for the network. More of them would keep it from its other work.
const AT_ONCE: usize = 2 * SEALED_LEN;

/// What is done with what is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    /// It is encrypted.
    Seal,
    /// It is decrypted.
    Open,
}

impl Way {
    /// How many bytes of a block go in.
    fn takes(self) -> usize {
        match self {
            Self::Seal => BLOCK_LEN,
            Self::Open => SEALED_LEN,
        }
    }

    /// How many bytes of a block come out.
    fn gives(self) -> usize {
        match self {
            Self::Seal => SEALED_LEN,
            Self::Open => BLOCK_LEN,
        }
    }
}

/// A file being read through its encryption.
#[derive(Debug)]
pub(crate) struct Reading {
    pub(crate) keys: Arc<Keys>,
    pub(crate) way: Way,
    pub(crate) nonce: Nonce,
    /// The file, as a message names it.
    pub(crate) named: Arc<str>,
    /// The blocks of the file, from `next` on. None if none are needed.
    pub(crate) reader: Option<Box<dyn Reader>>,
    /// The number of the block that comes next from the reader.
    pub(crate) next: u64,
    /// How many bytes are still to come from the reader.
    pub(crate) left: u64,
    /// Bytes that are done, and how many of them were handed over.
    pub(crate) ready: Vec<u8>,
    /// How many bytes at the start of what comes next are not wanted.
    pub(crate) skip: usize,
    /// How many bytes this was opened for and has not yet given.
    pub(crate) owed: u64,
}

impl Reader for Reading {
    fn read<'a>(&'a mut self, len: u32, arrived: &'a Arrived) -> Pending<'a, Vec<u8>> {
        Box::pin(async move {
            self.owed = self.owed.checked_sub(u64::from(len)).ok_or_else(|| {
                Failure::Fatal(format!("{} was not opened for so many bytes", self.named))
            })?;
            let len = usize::try_from(len).unwrap_or(usize::MAX);
            let mut told = Told {
                arrived,
                so_far: 0,
                most: len,
            };
            while self.ready.len() < len {
                self.fill(len - self.ready.len(), &mut told).await?;
            }
            told.at_least(len);
            // What is left over is usually nothing, and never more than a
            // few blocks.
            let rest = self.ready.split_off(len);
            Ok(std::mem::replace(&mut self.ready, rest))
        })
    }
}

impl Reading {
    /// Reads at least `wanted` bytes more, if that many are still to come.
    async fn fill(&mut self, wanted: usize, told: &mut Told<'_>) -> Result<(), Failure> {
        let blocks = (self.skip + wanted).div_ceil(self.way.gives());
        let take = u64::try_from(blocks * self.way.takes()).map_or(self.left, |n| n.min(self.left));
        let Some(reader) = self.reader.as_mut().filter(|_| take > 0) else {
            return Err(Failure::Fatal(format!(
                "{} ended before it should have",
                self.named
            )));
        };
        let take = u32::try_from(take)
            .map_err(|_| Failure::Fatal(format!("too much of {} is read at once", self.named)))?;
        let coming = Arrived::default();
        let before = told.so_far;
        let mut read = reader.read(take, &coming);
        let bytes = poll_fn(|context| {
            let polled = read.as_mut().poll(context);
            told.at_least(before + usize::try_from(coming.so_far()).unwrap_or(usize::MAX));
            polled
        })
        .await?;
        drop(read);
        let blocks = bytes.len().div_ceil(self.way.takes()) as u64;
        let (keys, way, nonce) = (self.keys.clone(), self.way, self.nonce);
        let (first, named) = (self.next, self.named.clone());
        let small = bytes.len() <= AT_ONCE;
        let work = move || {
            match way {
            Way::Seal => blocks::seal(&keys, nonce, first, &bytes),
            Way::Open => blocks::open(&keys, nonce, first, &bytes).ok_or_else(|| {
                Failure::Corrupt(format!(
                    "{named} is damaged, or parts of it were changed: what is there is not what was encrypted. Copy it to the encrypted place again."
                ))
            }),
        }
        };
        let done = if small {
            work()?
        } else {
            tokio::task::spawn_blocking(work).await.map_err(|why| {
                Failure::Fatal(format!("the encryption of {} stopped: {why}", self.named))
            })??
        };
        self.next += blocks;
        self.left -= u64::from(take);
        if self.skip == 0 && self.ready.is_empty() {
            self.ready = done;
        } else {
            let wanted = done.get(self.skip..).unwrap_or_default();
            self.ready.extend_from_slice(wanted);
            self.skip = 0;
        }
        Ok(())
    }
}

/// Passes on what arrives, as it arrives, up to the number of bytes that
/// were asked for. The two are not the same: a block has to be read whole.
struct Told<'a> {
    arrived: &'a Arrived,
    so_far: usize,
    most: usize,
}

impl Told<'_> {
    fn at_least(&mut self, bytes: usize) {
        let more = bytes.min(self.most).saturating_sub(self.so_far);
        self.arrived.add(more);
        self.so_far += more;
    }
}
