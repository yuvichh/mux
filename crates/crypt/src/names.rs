//! Names, encrypted and back.
//!
//! Each name of a path is encrypted by itself, so a folder can be listed
//! without the rest and a file keeps its name when the folder it is in gets
//! another. A name is filled up to whole blocks, encrypted, and written in
//! letters and digits that every store takes: base32, in small letters.

use crate::eme::{self, BLOCK, Way};
use crate::keys::Keys;
use data_encoding::BASE32HEX_NOPAD;
use model::artifact::is_safe_component;
use model::filter;
use model::sealed;

/// The length of `-v2001-02-03-040506-123`.
const VERSION: usize = 23;

/// Whether a path names a folder or a file: rclone keeps the time that
/// marks an old version of a file readable, and does so for files only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A folder.
    Folder,
    /// A file.
    File,
}

impl Keys {
    /// The path that `path` is stored under. `None` if a name in it is too
    /// long to be encrypted.
    pub fn seal_path(&self, path: &str, kind: Kind) -> Option<String> {
        each_name(path, kind, |name, kind| self.seal_name(name, kind))
    }

    /// The path that is stored under `path`. `None` if some name in it is
    /// not one that was encrypted with these keys.
    pub fn open_path(&self, path: &str, kind: Kind) -> Option<String> {
        each_name(path, kind, |name, kind| self.open_name(name, kind))
    }

    /// The name that `name` is stored under. `None` if that would be longer
    /// than a name can be: 143 bytes are the most there is room for.
    pub fn seal_name(&self, name: &str, kind: Kind) -> Option<String> {
        let sealed = match old_version(name).filter(|_| kind == Kind::File) {
            Some((name, version)) => format!("{}{version}", self.seal(&name)?),
            None => self.seal(name)?,
        };
        is_safe_component(&sealed).then_some(sealed)
    }

    /// The name that is stored under `name`. `None` if it was not encrypted
    /// with these keys.
    pub fn open_name(&self, name: &str, kind: Kind) -> Option<String> {
        let opened = match old_version(name).filter(|_| kind == Kind::File) {
            Some((name, version)) => {
                let opened = self.open(&name)?;
                let (stem, extension) = opened.split_at(extension_at(&opened));
                format!("{stem}{version}{extension}")
            }
            None => self.open(name)?,
        };
        is_safe_component(&opened).then_some(opened)
    }

    fn seal(&self, name: &str) -> Option<String> {
        let fill = BLOCK - name.len() % BLOCK;
        let mut filled = name.as_bytes().to_vec();
        filled.resize(name.len() + fill, u8::try_from(fill).ok()?);
        let sealed = eme::transform(&self.names, self.tweak, &filled, Way::Encrypt)?;
        Some(BASE32HEX_NOPAD.encode(&sealed).to_ascii_lowercase())
    }

    fn open(&self, name: &str) -> Option<String> {
        // Some stores do not keep the difference between large and small
        // letters.
        let sealed = BASE32HEX_NOPAD.decode(name.to_ascii_uppercase().as_bytes());
        let mut opened = eme::transform(&self.names, self.tweak, &sealed.ok()?, Way::Decrypt)?;
        let fill = usize::from(*opened.last()?);
        if fill == 0 || fill > BLOCK {
            return None;
        }
        let end = opened.len().checked_sub(fill)?;
        if opened[end..].iter().any(|byte| usize::from(*byte) != fill) {
            return None;
        }
        opened.truncate(end);
        String::from_utf8(opened).ok()
    }
}

/// Rules are written with the names and the sizes that are encrypted.
impl filter::Names for Keys {
    fn path(&self, path: &str, directory: bool) -> Option<String> {
        self.open_path(path, if directory { Kind::Folder } else { Kind::File })
    }

    fn size(&self, size: u64) -> Option<u64> {
        sealed::opened_size(size)
    }
}

/// `path` with `change` made to each name in it. Every name but the last
/// is that of a folder.
fn each_name(
    path: &str,
    kind: Kind,
    change: impl Fn(&str, Kind) -> Option<String>,
) -> Option<String> {
    if path.is_empty() {
        return Some(String::new());
    }
    let (folder, last) = match path.rsplit_once('/') {
        Some((folder, last)) => (Some(folder), last),
        None => (None, path),
    };
    let mut changed = String::with_capacity(path.len() * 2);
    for name in folder.into_iter().flat_map(|folder| folder.split('/')) {
        changed.push_str(&change(name, Kind::Folder)?);
        changed.push('/');
    }
    changed.push_str(&change(last, kind)?);
    Some(changed)
}

/// Where the extension of `name` begins: at its last dot, or at its end if
/// it has none.
fn extension_at(name: &str) -> usize {
    name.rfind('.').unwrap_or(name.len())
}

/// Takes apart the name of an old version of a file, as in
/// `report-v2001-02-03-040506-123.txt`: the name without the version, and
/// the version. `None` if `name` is not one.
fn old_version(name: &str) -> Option<(String, &str)> {
    let (stem, extension) = name.split_at(extension_at(name));
    let (stem, version) = stem.split_at_checked(stem.len().checked_sub(VERSION)?)?;
    // A digit where `0` is, and the character itself anywhere else.
    let shaped =
        version
            .bytes()
            .zip(*b"-v0000-00-00-000000-000")
            .all(|(byte, shape)| match shape {
                b'0' => byte.is_ascii_digit(),
                shape => byte == shape,
            });
    if !shaped {
        return None;
    }
    let number = |from: usize, len: usize| version.get(from..from + len)?.parse::<u32>().ok();
    let (year, month, day) = (number(2, 4)?, number(7, 2)?, number(10, 2)?);
    let (hour, minute, second) = (number(13, 2)?, number(15, 2)?, number(17, 2)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    let is_a_time = (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60;
    is_a_time.then(|| (format!("{stem}{extension}"), version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// From `TestEncryptSegmentBase32` and `TestStandardEncryptFileNameBase32`
    /// of rclone, whose keys are all zeros.
    #[test]
    fn names_are_encrypted_as_rclone_encrypts_them() {
        let keys = Keys::zero();
        for (name, sealed) in [
            ("1", "p0e52nreeaj0a5ea7s64m4j72s"),
            ("12", "l42g6771hnv3an9cgc8cr2n1ng"),
            ("123", "qgm4avr35m5loi1th53ato71v0"),
            ("1234567890", "ot8d91eplaglb62k2b1trm2qv0"),
            ("123456789012345", "eeam3li4rnommi3a762h5n7meg"),
            (
                "1234567890123456",
                "mijbj0frqf6ms7frcr6bd9h0env53jv96pjaaoirk7forcgpt70g",
            ),
            (
                "1/12/123",
                "p0e52nreeaj0a5ea7s64m4j72s/l42g6771hnv3an9cgc8cr2n1ng/qgm4avr35m5loi1th53ato71v0",
            ),
            (
                "1-v2001-02-03-040506-123",
                "p0e52nreeaj0a5ea7s64m4j72s-v2001-02-03-040506-123",
            ),
            (
                "1/12-v2001-02-03-040506-123",
                "p0e52nreeaj0a5ea7s64m4j72s/l42g6771hnv3an9cgc8cr2n1ng-v2001-02-03-040506-123",
            ),
        ] {
            assert_eq!(keys.seal_path(name, Kind::File).unwrap(), sealed);
            assert_eq!(keys.open_path(sealed, Kind::File).unwrap(), name);
            let shouted = sealed.replace("-v", "?").to_uppercase().replace('?', "-v");
            assert_eq!(keys.open_path(&shouted, Kind::File).unwrap(), name);
        }
        assert_eq!(keys.seal_path("", Kind::Folder).unwrap(), "");
        assert_eq!(keys.open_path("", Kind::Folder).unwrap(), "");
    }

    /// As `TestEncryptDirNameVersion` has it: the time stays readable in
    /// the name of a file, and is encrypted with the rest in the name of a
    /// folder.
    #[test]
    fn only_a_file_has_an_old_version() {
        let keys = Keys::zero();
        let name = "report-v2001-02-03-040506-123.txt";
        let file = keys.seal_name(name, Kind::File).unwrap();
        assert!(file.ends_with("-v2001-02-03-040506-123"), "{file}");
        assert_eq!(keys.open_name(&file, Kind::File).unwrap(), name);
        assert_eq!(keys.open_name(&file, Kind::Folder), None);
        let folder = keys.seal_name(name, Kind::Folder).unwrap();
        assert!(!folder.contains('-'), "{folder}");
        assert_eq!(keys.open_name(&folder, Kind::Folder).unwrap(), name);
        // What only looks like a time is part of the name.
        for name in [
            "a-v2001-02-30-040506-123",
            "a-v2001-13-03-040506-123",
            "a-v2001-02-03-250506-123",
            "a-v2001-02-03-040506.123",
            "v2001-02-03-040506-123",
        ] {
            let sealed = keys.seal_name(name, Kind::File).unwrap();
            assert!(!sealed.contains('-'), "{name}");
            assert_eq!(keys.open_name(&sealed, Kind::File).unwrap(), name);
        }
    }

    #[test]
    fn a_name_that_was_not_encrypted_with_these_keys_is_not_opened() {
        let keys = Keys::zero();
        let sealed = keys.seal_name("beach.jpg", Kind::File).unwrap();
        for name in [
            "",
            "beach.jpg",
            ".mux-trash",
            ".DS_Store",
            "p0e52nreeaj0a5ea7s64m4j72",
            "p0e52nreeaj0a5ea7s64m4j72t",
        ] {
            assert_eq!(keys.open_name(name, Kind::File), None, "{name}");
        }
        let others = Keys::from_password("potato", "").unwrap();
        assert_eq!(others.open_name(&sealed, Kind::File), None);
    }

    /// A name that would lead out of the folder it is in is not one mux or
    /// rclone encrypted, and is not given to anything that would follow it.
    #[test]
    fn a_name_that_is_a_path_is_not_opened() {
        let keys = Keys::zero();
        for name in ["..", "a/b", "../../etc"] {
            let sealed = keys.seal(name).unwrap();
            assert_eq!(keys.open_name(&sealed, Kind::File), None, "{name}");
        }
    }

    #[test]
    fn a_name_can_have_143_bytes() {
        let keys = Keys::zero();
        let longest = "é".repeat(71) + "a";
        assert_eq!(longest.len(), 143);
        let sealed = keys.seal_name(&longest, Kind::File).unwrap();
        assert_eq!(keys.open_name(&sealed, Kind::File).unwrap(), longest);
        assert_eq!(keys.seal_name(&"a".repeat(144), Kind::File), None);
    }

    proptest! {
        #[test]
        fn a_path_comes_back_as_it_was(
            names in proptest::collection::vec("[^/\\\\:\0]{1,30}", 1..4),
            file: bool,
        ) {
            prop_assume!(names.iter().all(|name| is_safe_component(name)));
            let keys = Keys::zero();
            let path = names.join("/");
            let kind = if file { Kind::File } else { Kind::Folder };
            let sealed = keys.seal_path(&path, kind).unwrap();
            prop_assert_eq!(keys.open_path(&sealed, kind), Some(path));
        }

        #[test]
        fn no_name_makes_it_fail(name in "\\PC{0,60}") {
            let keys = Keys::zero();
            for kind in [Kind::File, Kind::Folder] {
                let _ = keys.open_path(&name, kind);
                let _ = keys.seal_path(&name, kind);
            }
        }
    }
}
