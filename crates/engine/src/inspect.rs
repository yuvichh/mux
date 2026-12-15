//! Streaming inspection of a source without a destination.

use crate::store::Hasher;
use model::artifact::{DEFAULT_CHUNK_SIZE, FileDigest, Tree};
use model::mirror;
use model::place::{Arrived, Failure, Foreknown, Source};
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
    mut consume: impl FnMut(&[u8]) -> Result<(), Failure>,
) -> Result<FileDigest, Failure> {
    let mut remaining = tree
        .entries()
        .get(file)
        .filter(|e| e.is_file())
        .ok_or_else(|| Failure::Fatal("Choose one regular file to read.".to_owned()))?
        .size();
    let mut digest = Hasher::new(&FileDigest::Sha256([0; 32]));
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
/// `known` when available instead of downloading the file bytes.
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
    stream(source, tree, file, |_| Ok(())).await
}

/// Computes the SHA-256 of `size` bytes obtained in bounded ranges from `read`.
///
/// # Errors
///
/// Stops if any range read fails or returns fewer bytes than requested.
pub async fn digest_chunks<F, Fut>(size: u64, mut read: F) -> Result<FileDigest, Failure>
where
    F: FnMut(u64, u32) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, Failure>>,
{
    let mut hasher = Hasher::new(&FileDigest::Sha256([0; 32]));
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

/// Compares two trees by whole-file SHA-256 (reusing provider-supplied
/// SHA-256 digests when present) or by entry kind and file size alone when
/// `size_only` is set.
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
                    let (ours, theirs) = tokio::try_join!(
                        digest(left.0, left.1, left.2, i),
                        digest(right.0, right.1, right.2, j)
                    )?;
                    ours == theirs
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
