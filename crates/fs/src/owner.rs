//! Resolve accounts against this machine. Use file descriptors for all
//! ownership changes; never chown a path supplied by another machine.
use model::artifact::{Owner, Owners};
use std::fs::{File, Metadata};
use std::io;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use unix::*;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix {
    use super::{File, Metadata, Owner, Owners, io};
    use model::artifact::Account;
    use nix::errno::Errno;
    use nix::unistd::{Gid, Group, Uid, User, fchown};
    use std::os::unix::fs::MetadataExt;

    pub(crate) fn directory(path: &std::path::Path) -> io::Result<File> {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        File::options()
            .read(true)
            .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW).bits())
            .open(path)
    }

    pub(crate) fn record(meta: &Metadata, names: bool) -> io::Result<Owner> {
        let (uid, gid) = (meta.uid(), meta.gid());
        let user = if names {
            User::from_uid(Uid::from_raw(uid))?.map(|u| u.name)
        } else {
            None
        };
        let group = if names {
            Group::from_gid(Gid::from_raw(gid))?.map(|g| g.name)
        } else {
            None
        };
        Ok(Owner {
            user: Account {
                id: uid,
                name: user,
            },
            group: Account {
                id: gid,
                name: group,
            },
        })
    }

    fn resolve(owner: &Owner) -> io::Result<(u32, u32)> {
        let user = owner
            .user
            .name
            .as_deref()
            .map(User::from_name)
            .transpose()?
            .flatten();
        let group = owner
            .group
            .name
            .as_deref()
            .map(Group::from_name)
            .transpose()?
            .flatten();
        let uid = owner.user.resolve(user.map(|u| u.uid.as_raw()));
        let gid = owner.group.resolve(group.map(|g| g.gid.as_raw()));
        if uid == u32::MAX || gid == u32::MAX {
            return Err(io::Error::other(
                "Invalid local account ID. Check the account database.",
            ));
        }
        Ok((uid, gid))
    }

    pub(crate) fn local(mut owners: Owners) -> io::Result<Owners> {
        for owner in owners.0.iter_mut().flatten() {
            (owner.user.id, owner.group.id) = resolve(owner)?;
            owner.user.name = None;
            owner.group.name = None;
        }
        Ok(owners)
    }

    pub(crate) fn matches(meta: &Metadata, owner: &Owner) -> io::Result<bool> {
        Ok((meta.uid(), meta.gid()) == resolve(owner)?)
    }

    pub(crate) fn restore(file: &File, owner: &Owner) -> io::Result<bool> {
        let meta = file.metadata()?;
        if meta.is_file() && meta.nlink() != 1 {
            return Err(io::Error::other(
                "The staged file has another name. Move the part file aside and retry.",
            ));
        }
        let (uid, gid) = resolve(owner)?;
        let user = (uid != meta.uid()).then(|| Uid::from_raw(uid));
        let group = (gid != meta.gid()).then(|| Gid::from_raw(gid));
        if user.is_none() && group.is_none() {
            return Ok(true);
        }
        match fchown(file, user, group) {
            Ok(()) => Ok(true),
            Err(Errno::EPERM | Errno::EACCES | Errno::EINVAL) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn names_take_precedence_over_foreign_numbers() {
            let meta = tempfile::tempfile().unwrap().metadata().unwrap();
            let mut owner = record(&meta, true).unwrap();
            if owner.user.name.is_some() {
                owner.user.id ^= 1;
            }
            if owner.group.name.is_some() {
                owner.group.id ^= 1;
            }
            assert!(matches(&meta, &owner).unwrap());
            owner.user.name = Some("mux-no-such-user-917345".into());
            owner.group.name = None;
            assert_eq!(resolve(&owner).unwrap(), (owner.user.id, owner.group.id));
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) use unsupported::*;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod unsupported {
    use super::{File, Metadata, Owner, Owners, io};
    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Use Linux or macOS to preserve ownership.",
        )
    }
    pub(crate) fn record(_: &Metadata, _: bool) -> io::Result<Owner> {
        Err(unsupported())
    }
    pub(crate) fn local(_: Owners) -> io::Result<Owners> {
        Err(unsupported())
    }
    pub(crate) fn matches(_: &Metadata, _: &Owner) -> io::Result<bool> {
        Err(unsupported())
    }
    pub(crate) fn restore(_: &File, _: &Owner) -> io::Result<bool> {
        Err(unsupported())
    }
    #[cfg(unix)]
    pub(crate) fn directory(path: &std::path::Path) -> io::Result<File> {
        File::open(path)
    }
}
