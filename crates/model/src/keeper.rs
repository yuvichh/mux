//! Whoever changes a place while it is shown, over the web or as a mount.
//!
//! A [`Sink`](crate::place::Sink) is opened for one tree and filled by a
//! transfer. This is for the changes that people and their programs make,
//! one at a time and in no order that is known beforehand.

use crate::artifact::{EntryMetadata, Tree};
use crate::place::{Failure, Foreknown, Pending, Source};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// What is shown: a place, as it was when it was listed.
#[derive(Debug, Clone)]
pub struct Shown {
    /// What is there.
    pub tree: Arc<Tree>,
    /// Where the bytes come from.
    pub source: Arc<dyn Source>,
    /// What is known beforehand of each entry.
    pub known: Vec<Foreknown>,
}

/// Changes a place.
///
/// A path is given with `/` between its names. It is one that was listed, or
/// a new name in a folder that was, and no link has to be followed on the
/// way to it. A room is a file of this machine, by its whole path. The rooms
/// for all that lies in one folder are in one folder.
pub trait Keeper: Send + Sync {
    /// Where on this machine a file is written to that is to be saved at
    /// `path` when it is whole. Nothing is there yet.
    ///
    /// # Errors
    ///
    /// Returns a failure if there is no room for one.
    fn room(&self, path: &str) -> Result<String, Failure>;

    /// Keeps what is in `room` for whoever wrote it: it could not be saved
    /// at `path`. Gives where it is from then on.
    fn put_aside(&self, room: &str, path: &str) -> String;

    /// Copies the file at `path` to `room`.
    fn fetch<'a>(&'a self, path: &'a str, room: &'a str) -> Pending<'a, ()>;

    /// Saves the file in `room` at `path`, over one that is there. Whoever
    /// reads that gets the one or the other, whole. The room may be empty
    /// afterwards.
    fn save<'a>(&'a self, room: &'a str, path: &'a str) -> Pending<'a, ()>;

    /// Makes a folder where nothing is.
    fn make_folder<'a>(&'a self, path: &'a str) -> Pending<'a, ()>;

    /// Removes a file, a link, or a folder with all that lies in it.
    fn remove<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, ()>;

    /// Removes a folder, and fails if anything lies in it.
    fn remove_empty<'a>(&'a self, path: &'a str) -> Pending<'a, ()>;

    /// Moves what is at `from` to `to`, where nothing is, or a file that a
    /// file is to replace.
    fn rename<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()>;

    /// Copies what is at `from` to `to`, likewise.
    fn copy<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()>;

    /// Gives what is at `path` this mode and time, as far as the place keeps
    /// either. A place that keeps neither does nothing.
    fn record<'a>(&'a self, path: &'a str, metadata: EntryMetadata) -> Pending<'a, ()>;

    /// Finds out what is at `path` after something was put there. It is no
    /// link.
    fn look<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, Shown>;
}
