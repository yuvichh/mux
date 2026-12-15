//! Read and restore only the native ACL dialect. Never invoke a shell or
//! write arbitrary system attributes supplied by a peer.
use model::artifact::{Acl, AclKind};
use std::fs::File;
use std::io;
use std::path::Path;

/// The ACL kind this filesystem adapter understands.
pub const fn native_acl() -> Option<AclKind> {
    if cfg!(target_os = "linux") {
        Some(AclKind::Posix)
    } else if cfg!(target_os = "macos") {
        Some(AclKind::Darwin)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
const ACCESS: &str = "system.posix_acl_access";
#[cfg(target_os = "linux")]
const DEFAULT: &str = "system.posix_acl_default";

#[cfg(target_os = "linux")]
pub(crate) fn read(path: &Path, directory: bool) -> io::Result<Acl> {
    let get = |name: &str| match xattr::get(path, name) {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(Vec::new()),
        result => result.map(Option::unwrap_or_default),
    };
    Ok(Acl {
        access: get(ACCESS)?,
        defaults: if directory { get(DEFAULT)? } else { Vec::new() },
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn restore(file: &File, _: &Path, wanted: &Acl) -> io::Result<()> {
    use xattr::FileExt;
    let set = |key: &str, value: &[u8]| {
        let old = file.get_xattr(key)?;
        if old.as_deref().unwrap_or_default() == value {
            return Ok(());
        }
        if value.is_empty() {
            file.remove_xattr(key)
        } else {
            file.set_xattr(key, value)
        }
    };
    set(ACCESS, &wanted.access)?;
    if file.metadata()?.is_dir() {
        set(DEFAULT, &wanted.defaults)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn read(path: &Path, _: bool) -> io::Result<Acl> {
    let entries = exacl::getfacl(path, exacl::AclOption::SYMLINK_ACL)?;
    let access = exacl::to_string(&entries)?;
    if exacl::from_str(&access)? != entries {
        return Err(io::Error::other(format!(
            "Cannot represent the ACL on {}. Omit --preserve acls.",
            path.display()
        )));
    }
    Ok(Acl {
        access: access.into_bytes(),
        defaults: Vec::new(),
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn restore(file: &File, path: &Path, wanted: &Acl) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let opened = file.metadata()?;
    let current = path.symlink_metadata()?;
    if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) || current.is_symlink() {
        return Err(io::Error::other(
            "Destination changed before applying ACL. Retry the copy.",
        ));
    }
    if read(path, opened.is_dir())? == *wanted {
        return Ok(());
    }
    let entries = exacl::from_reader(wanted.access.as_slice())?;
    if exacl::to_string(&entries)?.as_bytes() != wanted.access {
        return Err(io::Error::other(
            "Invalid macOS ACL. Check the source and try again.",
        ));
    }
    exacl::setfacl(&[path], &entries, exacl::AclOption::SYMLINK_ACL)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn read(_: &Path, _: bool) -> io::Result<Acl> {
    Err(io::Error::other(
        "Use Linux or macOS to read access control lists.",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn restore(_: &File, _: &Path, _: &Acl) -> io::Result<()> {
    Err(io::Error::other(
        "Use Linux or macOS to restore access control lists.",
    ))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::Folder;
    use model::artifact::{Acls, MIN_CHUNK_SIZE};
    use model::place::Sink;
    use std::sync::Arc;

    #[test]
    fn foreign_acls_are_counted_without_applying_or_erasing_local_rules() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("data");
        File::create(&path).unwrap();
        let before = read(&path, false).unwrap();
        let (kind, access) = if cfg!(target_os = "macos") {
            let mut data = 2u32.to_le_bytes().to_vec();
            for tag in [1u16, 4, 32] {
                data.extend(tag.to_le_bytes());
                data.extend(4u16.to_le_bytes());
                data.extend(u32::MAX.to_le_bytes());
            }
            (AclKind::Posix, data)
        } else {
            (AclKind::Darwin, b"allow::group:staff:read\n".to_vec())
        };
        let mut table = Acls::new(kind);
        table
            .push(
                0,
                Acl {
                    access,
                    defaults: vec![],
                },
            )
            .unwrap();
        let tree = crate::scan(&path, MIN_CHUNK_SIZE)
            .unwrap()
            .tree
            .with_acls(Some(table))
            .unwrap();
        let folder = Folder::inside(Arc::new(tree), root.path()).access_lists(true);
        folder.begin(&|_| None, &|_| {}).unwrap();
        folder.finish().unwrap();
        assert_eq!(folder.skipped_acls(), 1);
        assert_eq!(read(&path, false).unwrap(), before);
    }
}
