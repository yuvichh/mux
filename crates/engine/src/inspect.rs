//! Streaming inspection of a source without a destination.

use crate::store::Hasher;
use model::artifact::{DEFAULT_CHUNK_SIZE, FileDigest, Tree};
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
