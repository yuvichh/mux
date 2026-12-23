//! A file on its way to a drive, whole on this machine, and what is noted
//! of how far it has got.

use crate::stored::PART;
use engine::digest::Hasher;
use fs::Folder;
use model::artifact::{DigestKind, FileDigest, Hash, Timestamp};
use model::place::{Arrived, Failure};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) struct Upload<'a> {
    pub(crate) key: &'a str,
    /// How it is written, for a message: `gdrive://a/b`.
    pub(crate) place: &'a str,
    /// None for one that has no bytes.
    pub(crate) folder: Option<&'a Folder>,
    pub(crate) file: usize,
    pub(crate) size: u64,
    pub(crate) modified: Option<Timestamp>,
    pub(crate) staging: &'a Path,
    pub(crate) progress: &'a Arc<Arrived>,
}

impl Upload<'_> {
    /// The bytes from `from`, `most` of them or as many as are left.
    pub(crate) async fn piece(&self, from: u64, most: usize) -> Result<Vec<u8>, Failure> {
        let cannot = |why: &dyn std::fmt::Display| {
            Failure::Fatal(format!("Cannot read the file for {}: {why}", self.place))
        };
        let len = u32::try_from((self.size - from).min(most as u64)).map_err(|e| cannot(&e))?;
        let Some(source) = self.folder.cloned() else {
            return Ok(Vec::new());
        };
        let file = self.file;
        let read = tokio::task::spawn_blocking(move || source.read_at(file, from, len)).await;
        read.map_err(|e| cannot(&e))?.map_err(|e| cannot(&e))
    }

    /// The digest of the file, of the kind the drive has of its files.
    pub(crate) async fn digest(&self, kind: DigestKind) -> Result<FileDigest, Failure> {
        let mut hasher = Hasher::new(kind);
        let mut at = 0;
        while at < self.size {
            let piece = self.piece(at, PART).await?;
            hasher.update(&piece);
            self.progress.add(piece.len());
            at += piece.len() as u64;
        }
        Ok(hasher.finish())
    }

    /// Where it is noted how far this upload has got. `binding` is what
    /// makes it this one: where it goes, what it replaces and what it
    /// holds. Another has another note.
    pub(crate) fn note(&self, service: &str, binding: &Value) -> PathBuf {
        let id = Hash::of(binding.to_string().as_bytes());
        // Outside the staged tree. A source filename must never alias a note.
        self.staging.with_file_name(format!(".mux-{service}-{id}"))
    }
}

/// Notes `text` at `path`, in one step.
pub(crate) fn remember(path: &Path, text: &str) -> Result<(), Failure> {
    let failed = |e: std::io::Error| {
        Failure::Fatal(format!(
            "Cannot save upload progress. Check MUX_STAGING and free space: {e}"
        ))
    };
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(failed)?;
    file.write_all(text.as_bytes()).map_err(failed)?;
    file.persist(path).map_err(|e| failed(e.error))?;
    Ok(())
}
