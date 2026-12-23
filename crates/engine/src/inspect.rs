//! Streaming inspection of a source without a destination.

use crate::digest::{Beside, Hasher};
use futures_util::TryFutureExt;
use futures_util::stream::{self, StreamExt};
use model::alike;
use model::artifact::{DEFAULT_CHUNK_SIZE, DigestKind, FileDigest, Tree};
use model::mirror::{self, pairing};
use model::place::{Arrived, Failure, Foreknown, Pending, Reader, Said, Source};
use std::future::Future;
use std::pin::pin;

/// How many files are compared or read for their digests at a time. Most of
/// what a small file takes is the way there and back.
const AT_ONCE: usize = 16;

/// Has several files worked on at a time, and takes what comes of each in the
/// order they were given in.
///
/// # Errors
///
/// Stops at the first that fails, or that is not taken.
pub async fn in_order<T, E, W>(
    works: impl IntoIterator<Item = W>,
    take: impl FnMut(T) -> Result<(), E>,
) -> Result<(), E>
where
    W: Future<Output = Result<T, E>>,
{
    at_once(AT_ONCE, works, take).await
}

/// As [`in_order`], with up to `most` worked on at a time.
///
/// # Errors
///
/// As for [`in_order`].
pub async fn at_once<T, E, W>(
    most: usize,
    works: impl IntoIterator<Item = W>,
    mut take: impl FnMut(T) -> Result<(), E>,
) -> Result<(), E>
where
    W: Future<Output = Result<T, E>>,
{
    let mut going_on = pin!(stream::iter(works).buffered(most));
    while let Some(done) = going_on.next().await {
        take(done?)?;
    }
    Ok(())
}

/// How many bytes `file` has.
fn size_of(tree: &Tree, file: usize) -> Result<u64, Failure> {
    let entry = tree.entries().get(file).filter(|entry| entry.is_file());
    let entry =
        entry.ok_or_else(|| Failure::Fatal("Choose one regular file to read.".to_owned()))?;
    Ok(entry.size())
}

/// Reads the next piece of a file of which `left` bytes are left.
async fn next(
    reader: &mut Box<dyn Reader>,
    arrived: &Arrived,
    left: u64,
) -> Result<Vec<u8>, Failure> {
    let len = DEFAULT_CHUNK_SIZE.min(u32::try_from(left).unwrap_or(u32::MAX));
    whole(reader.read(len, arrived).await?, len)
}

fn whole(bytes: Vec<u8>, len: u32) -> Result<Vec<u8>, Failure> {
    if bytes.len() == len as usize {
        return Ok(bytes);
    }
    Err(Failure::Corrupt(
        "The file ended early. Check the source and retry.".into(),
    ))
}

/// Reads a file in bounded pieces and returns its SHA-256.
///
/// # Errors
///
/// Stops if the source or the consumer fails.
pub async fn stream(
    source: &dyn Source,
    tree: &Tree,
    file: usize,
    mut consume: impl FnMut(&[u8]) -> Result<(), Failure>,
) -> Result<FileDigest, Failure> {
    let mut left = size_of(tree, file)?;
    let mut digest = Hasher::new(DigestKind::Sha256);
    if left > 0 {
        let mut reader = source.open(file, 0, left).await?;
        let arrived = Arrived::default();
        while left > 0 {
            let bytes = next(&mut reader, &arrived, left).await?;
            consume(&bytes)?;
            digest.update(&bytes);
            left -= bytes.len() as u64;
        }
    }
    Ok(digest.finish())
}

/// Returns the SHA-256 of `file`, reusing a provider-supplied SHA-256 from
/// `known` when available, or one that the place works out itself, instead of
/// downloading the file bytes.
///
/// # Errors
///
/// Stops if the source cannot be read.
pub async fn digest(
    source: &dyn Source,
    tree: &Tree,
    known: &[Foreknown],
    file: usize,
) -> Result<FileDigest, Failure> {
    if let Some(FileDigest::Sha256(bytes)) = known.get(file).and_then(|k| k.digest) {
        return Ok(FileDigest::Sha256(bytes));
    }
    worked_out(DigestKind::Sha256, source, tree, file).await
}

/// The digest of `file` that its place works out, or else what reading it
/// gives.
async fn worked_out(
    kind: DigestKind,
    source: &dyn Source,
    tree: &Tree,
    file: usize,
) -> Result<FileDigest, Failure> {
    let said = source.digest(file, kind).await?;
    match said.filter(|digest| digest.kind() == kind) {
        Some(digest) => Ok(digest),
        None => read(kind, source, tree, file).await,
    }
}

/// The digest of `file`, of which every byte is read.
async fn read(
    kind: DigestKind,
    source: &dyn Source,
    tree: &Tree,
    file: usize,
) -> Result<FileDigest, Failure> {
    let mut left = size_of(tree, file)?;
    let mut digest = Beside::new(kind);
    if left > 0 {
        let mut reader = source.open(file, 0, left).await?;
        let arrived = Arrived::default();
        while left > 0 {
            let bytes = next(&mut reader, &arrived, left).await?;
            left -= bytes.len() as u64;
            digest = digest.update(bytes).await?;
        }
    }
    digest.finish().await
}

/// Computes the digest of `size` bytes obtained in bounded ranges from
/// `read`.
///
/// # Errors
///
/// Stops if any range read fails or returns fewer bytes than requested.
pub async fn digest_chunks<F, Fut>(
    kind: DigestKind,
    size: u64,
    mut read: F,
) -> Result<FileDigest, Failure>
where
    F: FnMut(u64, u32) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, Failure>>,
{
    let mut digest = Beside::new(kind);
    let mut offset = 0;
    while offset < size {
        let len = DEFAULT_CHUNK_SIZE.min(u32::try_from(size - offset).unwrap_or(u32::MAX));
        digest = digest.update(whole(read(offset, len).await?, len)?).await?;
        offset += u64::from(len);
    }
    digest.finish().await
}

/// One of two files of the same size that are compared: what its place says
/// of its bytes, and how to read them for a digest of the kind asked for.
pub struct Side<F> {
    /// What is known without reading.
    pub said: Said,
    /// Reads the file.
    pub read: F,
}

impl<F> std::fmt::Debug for Side<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Side")
            .field("said", &self.said)
            .finish_non_exhaustive()
    }
}

/// Why nothing came of a comparison.
enum Untold {
    /// The digest of one of the two is not to be had.
    Unread,
    /// One of the two cannot be read.
    Failed(Failure),
}

impl<F, Fut> Side<F>
where
    F: Fn(DigestKind) -> Fut,
    Fut: Future<Output = Result<Option<FileDigest>, Failure>>,
{
    fn kind(&self) -> alike::Said {
        match self.said {
            Said::Nothing => alike::Said::Nothing,
            Said::Digest(digest) => alike::Said::Digest(digest.kind()),
            Said::Hint(hint) => alike::Said::Hint(hint.kind()),
        }
    }

    /// The digest to compare: what is known, or else what reading gives. A
    /// hint is good enough only where a difference does not settle anything.
    async fn digest(&self, look: alike::Look) -> Result<FileDigest, Untold> {
        match self.said {
            Said::Digest(known) if known.kind() == look.kind => Ok(known),
            Said::Hint(hint) if hint.kind() == look.kind && !look.settles => Ok(hint),
            _ => {
                let read = (self.read)(look.kind).await.map_err(Untold::Failed)?;
                read.ok_or(Untold::Unread)
            }
        }
    }
}

/// A file of a source, as one side of a comparison.
pub fn side<'a>(
    source: &'a dyn Source,
    tree: &'a Tree,
    known: &[Foreknown],
    file: usize,
) -> Side<impl Fn(DigestKind) -> Digesting<'a>> {
    Side {
        said: known.get(file).map(Foreknown::said).unwrap_or_default(),
        read: move |kind| -> Digesting<'a> { Box::pin(worked_out(kind, source, tree, file)) },
    }
}

/// The digest of a file, while it is worked out.
pub type Digesting<'a> = Pending<'a, FileDigest>;

/// As [`side`], of a file that is not read if that takes as long as copying
/// it: a large one on another machine, if that does not say its digest.
pub fn side_at_hand<'a>(
    source: &'a dyn Source,
    tree: &'a Tree,
    known: &[Foreknown],
    file: usize,
) -> Side<impl Fn(DigestKind) -> Pending<'a, Option<FileDigest>>> {
    let near = source.capabilities().near;
    Side {
        said: known.get(file).map(Foreknown::said).unwrap_or_default(),
        read: move |kind| -> Pending<'a, Option<FileDigest>> {
            Box::pin(async move {
                let said = source.digest(file, kind).await?;
                if let Some(digest) = said.filter(|digest| digest.kind() == kind) {
                    return Ok(Some(digest));
                }
                if !pairing::may_read(near, size_of(tree, file)?) {
                    return Ok(None);
                }
                read(kind, source, tree, file).await.map(Some)
            })
        },
    }
}

/// Whether two files of the same size have the same bytes. As little is
/// read as will tell: `model::alike`, which is proven, says by what kind of
/// digest they are compared.
///
/// # Errors
///
/// Stops if a file that has to be read cannot be.
pub async fn same<L, R, LFut, RFut>(ours: Side<L>, theirs: Side<R>) -> Result<bool, Failure>
where
    L: Fn(DigestKind) -> LFut,
    R: Fn(DigestKind) -> RFut,
    LFut: Future<Output = Result<FileDigest, Failure>>,
    RFut: Future<Output = Result<FileDigest, Failure>>,
{
    let ours = Side {
        said: ours.said,
        read: |kind| (ours.read)(kind).map_ok(Some),
    };
    let theirs = Side {
        said: theirs.said,
        read: |kind| (theirs.read)(kind).map_ok(Some),
    };
    let same = same_if_told(ours, theirs).await?;
    same.ok_or_else(|| Failure::Fatal("A digest was not worked out.".into()))
}

/// As [`same`], of files whose digests may not be to be had. `None` if it
/// does not come out.
///
/// # Errors
///
/// Stops if a file that has to be read cannot be.
pub async fn same_if_told<L, R, LFut, RFut>(
    ours: Side<L>,
    theirs: Side<R>,
) -> Result<Option<bool>, Failure>
where
    L: Fn(DigestKind) -> LFut,
    R: Fn(DigestKind) -> RFut,
    LFut: Future<Output = Result<Option<FileDigest>, Failure>>,
    RFut: Future<Output = Result<Option<FileDigest>, Failure>>,
{
    let mut look = alike::first(ours.kind(), theirs.kind());
    loop {
        // Once the one is not to be had, the other is not read any further.
        let (left, right) = match tokio::try_join!(ours.digest(look), theirs.digest(look)) {
            Ok(both) => both,
            Err(Untold::Unread) => return Ok(None),
            Err(Untold::Failed(why)) => return Err(why),
        };
        if let Some(same) = alike::verdict(look, left == right) {
            return Ok(Some(same));
        }
        look = alike::READ;
    }
}

/// Compares paths, entry kinds, link targets and whole-file digests.
/// A timestamp is never sufficient for this check.
///
/// # Errors
///
/// Stops on a read failure, a changed source or an error reporting a path.
pub async fn compare(
    left: (&dyn Source, &Tree),
    right: (&dyn Source, &Tree),
    report: impl FnMut(&str, bool) -> Result<(), Failure>,
) -> Result<bool, Failure> {
    compare_with(
        (left.0, left.1, &[]),
        (right.0, right.1, &[]),
        false,
        report,
    )
    .await
}

/// Compares two trees by whole-file digests, reading only what the places
/// give no digest for (see [`same`]), or by entry kind and file size alone
/// when `size_only` is set.
///
/// # Errors
///
/// Stops on a read failure, a changed source or an error reporting a path.
pub async fn compare_with(
    left: (&dyn Source, &Tree, &[Foreknown]),
    right: (&dyn Source, &Tree, &[Foreknown]),
    size_only: bool,
    mut report: impl FnMut(&str, bool) -> Result<(), Failure>,
) -> Result<bool, Failure> {
    let plan = mirror::plan(left.1, Some(right.1), true);
    let compared = plan.steps.iter().map(|pair| async move {
        let first = pair.source.map(|i| (i, &left.1.entries()[i]));
        let second = pair.destination.map(|i| (i, &right.1.entries()[i]));
        let matched = match (first, second) {
            (Some((i, entry)), Some((j, other))) if entry.kind == other.kind && entry.is_file() => {
                if size_only {
                    true
                } else {
                    same(
                        side(left.0, left.1, left.2, i),
                        side(right.0, right.1, right.2, j),
                    )
                    .await?
                }
            }
            (Some((_, entry)), Some((_, other))) => entry.kind == other.kind,
            _ => false,
        };
        Ok((first.or(second), matched))
    });
    let mut equal = true;
    in_order(compared, |(entry, matched)| {
        equal &= matched;
        entry.map_or(Ok(()), |(_, entry)| report(&entry.path, matched))
    })
    .await?;
    Ok(equal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Duration;
    use tokio::time::{Instant, sleep};

    #[tokio::test(start_paused = true)]
    async fn many_are_worked_on_at_a_time_and_told_in_order() {
        let (now, most) = (Cell::new(0), Cell::new(0));
        let works = (0..160_u64).map(|number| {
            let (now, most) = (&now, &most);
            async move {
                now.set(now.get() + 1);
                most.set(most.get().max(now.get()));
                sleep(Duration::from_millis(1000 - number % 16)).await;
                now.set(now.get() - 1);
                Ok::<_, Failure>(number)
            }
        });
        let begun = Instant::now();
        let mut told = Vec::new();
        let done = in_order(works, |number| {
            told.push(number);
            Ok(())
        });
        done.await.unwrap();
        assert_eq!(told, (0..160).collect::<Vec<_>>());
        assert_eq!(most.get(), AT_ONCE);
        assert!(begun.elapsed() <= Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_that_fails_ends_it() {
        let works = (0..100_u64).map(|number| async move {
            sleep(Duration::from_secs(1)).await;
            if number == 3 {
                return Err(Failure::Fatal("no".into()));
            }
            Ok(number)
        });
        let mut told = Vec::new();
        let done = in_order(works, |number| {
            told.push(number);
            Ok(())
        });
        assert!(matches!(done.await, Err(Failure::Fatal(why)) if why == "no"));
        assert_eq!(told, [0, 1, 2]);
    }

    #[tokio::test]
    async fn a_digest_is_the_same_however_the_bytes_arrive() {
        let bytes: Vec<u8> = (0..=250).cycle().take(300_000).collect();
        for kind in [DigestKind::Sha256, DigestKind::Md5, DigestKind::QuickXor] {
            let mut right = Hasher::new(kind);
            right.update(&bytes);
            let right = right.finish();
            for len in [1000, 64 << 10, 299_999, 300_000] {
                let mut digest = Beside::new(kind);
                for piece in bytes.chunks(len) {
                    digest = digest.update(piece.to_vec()).await.unwrap();
                }
                assert_eq!(digest.finish().await.unwrap(), right);
            }
        }
    }
}
