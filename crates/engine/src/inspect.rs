//! Streaming inspection of a source without a destination.

use crate::store::Hasher;
use model::artifact::{DEFAULT_CHUNK_SIZE, FileDigest, Tree};
use model::mirror;
use model::place::{Arrived, Failure, Source};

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

/// Compares paths, entry kinds, link targets and whole-file digests.
/// A timestamp is never sufficient for this check.
///
/// # Errors
///
/// Stops on a read failure, a changed source or an error reporting a path.
pub async fn compare(
    left: (&dyn Source, &Tree),
    right: (&dyn Source, &Tree),
    mut report: impl FnMut(&str, bool) -> Result<(), Failure>,
) -> Result<bool, Failure> {
    let plan = mirror::plan(left.1, Some(right.1), true);
    let mut equal = true;
    for pair in plan.steps {
        let first = pair.source.map(|i| (i, &left.1.entries()[i]));
        let second = pair.destination.map(|i| (i, &right.1.entries()[i]));
        let matched = match (first, second) {
            (Some((i, entry)), Some((j, other))) if entry.kind == other.kind && entry.is_file() => {
                let (ours, theirs) = tokio::try_join!(
                    stream(left.0, left.1, i, |_| Ok(())),
                    stream(right.0, right.1, j, |_| Ok(()))
                )?;
                ours == theirs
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
