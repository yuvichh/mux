//! Only portable user attributes are part of this transfer. Work through
//! open descriptors on the destination, never through a symbolic link.
use model::artifact::{Attribute, Attributes};
use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use supported::*;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod supported {
    use super::{Attribute, Attributes, File, Path, io};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use xattr::FileExt;

    fn user(name: &OsStr) -> bool {
        name.as_bytes().starts_with(b"user.")
    }

    pub(crate) fn read(path: &Path, entry: u32, table: &mut Attributes) -> crate::Result<()> {
        let mut names: Vec<_> = xattr::list_deref(path)?.filter(|n| user(n)).collect();
        names.sort_unstable();
        for name in names {
            let value = xattr::get_deref(path, &name)?.ok_or_else(|| {
                io::Error::other(format!(
                    "An extended attribute on {} changed. Retry the copy.",
                    path.display()
                ))
            })?;
            table.push(entry, name.as_bytes(), &value)?;
        }
        Ok(())
    }

    pub(crate) fn matches(file: &File, attrs: &[Attribute]) -> io::Result<bool> {
        if file.list_xattr()?.filter(|n| user(n)).count() != attrs.len() {
            return Ok(false);
        }
        for a in attrs {
            if file.get_xattr(OsStr::from_bytes(&a.name))?.as_ref() != Some(&a.value) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn restore(file: &File, attrs: &[Attribute]) -> io::Result<()> {
        for name in file.list_xattr()?.filter(|n| user(n)) {
            if attrs
                .binary_search_by(|a| a.name.as_slice().cmp(name.as_bytes()))
                .is_err()
            {
                file.remove_xattr(&name)?;
            }
        }
        for a in attrs {
            let name = OsStr::from_bytes(&a.name);
            if file.get_xattr(name)?.as_ref() != Some(&a.value) {
                file.set_xattr(name, &a.value)?;
            }
        }
        Ok(())
    }

    pub(crate) fn copy(from: &File, to: &File) -> io::Result<()> {
        for name in from.list_xattr()?.filter(|n| user(n)) {
            if let Some(value) = from.get_xattr(&name)? {
                to.set_xattr(&name, &value)?;
            }
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) use unsupported::*;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod unsupported {
    use super::{Attribute, Attributes, File, Path, io};
    fn error() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Use Linux or macOS to preserve extended attributes.",
        )
    }
    pub(crate) fn read(_: &Path, _: u32, _: &mut Attributes) -> crate::Result<()> {
        Err(error().into())
    }
    pub(crate) fn matches(_: &File, _: &[Attribute]) -> io::Result<bool> {
        Err(error())
    }
    pub(crate) fn restore(_: &File, _: &[Attribute]) -> io::Result<()> {
        Err(error())
    }
}
