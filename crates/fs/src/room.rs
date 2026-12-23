//! How much room there is on a disk.

use crate::Result;
use model::place::Room;
use std::path::Path;

/// How much room the disk has that `path` is on.
///
/// # Errors
///
/// Fails if nothing is at `path`, or the system does not say.
pub fn room(path: &Path) -> Result<Room> {
    // Windows says it of the disk, whether or not the path is there.
    std::fs::metadata(path)?;
    Ok(said(path)?)
}

#[cfg(target_vendor = "apple")]
fn said(path: &Path) -> std::io::Result<Room> {
    let said = nix::sys::statfs::statfs(path)?;
    Ok(Room::of_blocks(
        said.block_size().into(),
        said.blocks(),
        said.blocks_free(),
        said.blocks_available(),
    ))
}

#[cfg(not(target_vendor = "apple"))]
fn said(path: &Path) -> std::io::Result<Room> {
    let said = fs4::statvfs(path)?;
    // These are counted in bytes already.
    Ok(Room::of_blocks(
        1,
        said.total_space(),
        said.free_space(),
        said.available_space(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_says_how_much_room_it_has() {
        let folder = tempfile::tempdir().unwrap();
        let here = room(folder.path()).unwrap();
        let (total, used, free) = (here.total.unwrap(), here.used.unwrap(), here.free.unwrap());
        assert!(total > 0 && used <= total && free <= total, "{here:?}");
        std::fs::write(folder.path().join("file"), b"abc").unwrap();
        let at_a_file = room(&folder.path().join("file")).unwrap();
        assert_eq!(at_a_file.total, here.total);

        let nowhere = room(&folder.path().join("nowhere")).unwrap_err();
        let crate::Error::Io(why) = nowhere else {
            panic!("{nowhere}");
        };
        assert_eq!(why.kind(), std::io::ErrorKind::NotFound);
    }

    /// What `df` says, in units of 1024 bytes.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_disk_is_as_large_as_df_says() {
        let folder = tempfile::tempdir().unwrap();
        let mut df = std::process::Command::new("df");
        let said = df.arg("-Pk").arg(folder.path()).output().unwrap();
        let said = String::from_utf8(said.stdout).unwrap();
        let line = said.lines().nth(1).unwrap();
        // The name of the disk is first, and may have spaces in it.
        let numbers = line.split_whitespace().filter_map(|word| word.parse().ok());
        let largest: u64 = numbers.max().unwrap();
        assert_eq!(room(folder.path()).unwrap().total.unwrap() / 1024, largest);
    }
}
