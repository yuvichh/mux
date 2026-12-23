//! Streaming inspection of a source without a destination.

use crate::digest::Hasher;
use model::alike;
use model::artifact::{DEFAULT_CHUNK_SIZE, DigestKind, FileDigest, Tree};
use model::mirror;
use model::place::{Arrived, Failure, Foreknown, Said, Source};
use std::future::Future;

/// Reads a file in bounded pieces and returns its SHA-256.
///
/// # Errors
///
/// Stops if the source or the consumer fails.
pub async fn stream(
    source: &dyn Source,
    tree: &Tree,
    file: usize,
    consume: impl FnMut(&[u8]) -> Result<(), Failure>,
) -> Result<FileDigest, Failure> {
    stream_as(DigestKind::Sha256, source, tree, file, consume).await
}

async fn stream_as(
    kind: DigestKind,
    source: &dyn Source,
    tree: &Tree,
    file: usize,
    mut consume: impl FnMut(&[u8]) -> Result<(), Failure>,
) -> Result<FileDigest, Failure> {
    let mut remaining = tree
        .entries()
        .get(file)
        .filter(|e| e.is_file())
        .ok_or_else(|| Failure::Fatal("Choose one regular file to read.".to_owned()))?
        .size();
    let mut digest = Hasher::new(kind);
    if remaining > 0 {
        let mut reader = source.open(file, 0, remaining).await?;
        let arrived = Arrived::default();
        while remaining > 0 {
            let len = DEFAULT_CHUNK_SIZE.min(u32::try_from(remaining).unwrap_or(u32::MAX));
            let bytes = reader.read(len, &arrived).await?;
            if bytes.len() != len as usize {
                return Err(Failure::Corrupt(
                    "The file ended early. Check the source and retry.".into(),
                ));
            }
            consume(&bytes)?;
            digest.update(&bytes);
            remaining -= u64::from(len);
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
        None => stream_as(kind, source, tree, file, |_| Ok(())).await,
    }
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
    let mut hasher = Hasher::new(kind);
    let mut offset = 0;
    while offset < size {
        let len = DEFAULT_CHUNK_SIZE.min(u32::try_from(size - offset).unwrap_or(u32::MAX));
        let bytes = read(offset, len).await?;
        if bytes.len() != len as usize {
            return Err(Failure::Corrupt(
                "The file ended early. Check the source and retry.".into(),
            ));
        }
        hasher.update(&bytes);
        offset += u64::from(len);
    }
    Ok(hasher.finish())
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

impl<F, Fut> Side<F>
where
    F: Fn(DigestKind) -> Fut,
    Fut: Future<Output = Result<FileDigest, Failure>>,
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
    async fn digest(&self, look: alike::Look) -> Result<FileDigest, Failure> {
        match self.said {
            Said::Digest(known) if known.kind() == look.kind => Ok(known),
            Said::Hint(hint) if hint.kind() == look.kind && !look.settles => Ok(hint),
            _ => (self.read)(look.kind).await,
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
pub type Digesting<'a> = model::place::Pending<'a, FileDigest>;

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
    let mut look = alike::first(ours.kind(), theirs.kind());
    loop {
        let (left, right) = tokio::try_join!(ours.digest(look), theirs.digest(look))?;
        if let Some(same) = alike::verdict(look, left == right) {
            return Ok(same);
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
    let mut equal = true;
    for pair in plan.steps {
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
        if let Some((_, entry)) = first.or(second) {
            report(&entry.path, matched)?;
        }
        equal &= matched;
    }
    Ok(equal)
}
