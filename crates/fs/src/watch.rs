//! Native filesystem notifications are hints to scan again, never an
//! instruction to mutate a particular destination path.
use notify::{Config, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use std::io;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Notify;

/// Signal a change to a canonical local file or directory. Keep the
/// returned subscription alive while syncing. A file's parent is watched
/// so replacing a file by rename does not end the subscription.
///
/// # Errors
///
/// Returns an error if the source cannot be inspected or watched.
pub fn watch(root: &Path, changed: Arc<Notify>) -> io::Result<impl Send> {
    let (path, mode, file) = if root.metadata()?.is_dir() {
        (root, RecursiveMode::Recursive, None)
    } else {
        let parent = root.parent().ok_or(io::ErrorKind::InvalidInput)?;
        (parent, RecursiveMode::NonRecursive, Some(root.to_owned()))
    };
    // Ignore reads from our own scans. An overflow or backend error can
    // mean arbitrary changes, so even without a path request a full scan.
    let config = Config::default()
        .with_follow_symlinks(false)
        .with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE);
    let mut watcher = RecommendedWatcher::new(
        move |event: notify::Result<notify::Event>| {
            if let (Some(file), Ok(event)) = (&file, &event)
                && !event.need_rescan()
                && !event.paths.is_empty()
                && !event.paths.contains(file)
            {
                return;
            }
            changed.notify_one();
        },
        config,
    )
    .map_err(io::Error::other)?;
    watcher.watch(path, mode).map_err(io::Error::other)?;
    Ok(watcher)
}
