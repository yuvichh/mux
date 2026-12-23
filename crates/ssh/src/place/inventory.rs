//! SFTP operations on a previously listed sync destination.
use super::{Machine, done};
use crate::Remote;
use crate::wire::{Kind, Request};
use model::artifact::{DEFAULT_CHUNK_SIZE, EntryKind, Tree, is_safe_component};
use model::filter::Selection;
use model::place::{Failure, Source};
use std::sync::atomic::{AtomicU64, Ordering};

/// Tells the names apart that files have before they replace another.
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// A snapshot of the destination, with the connection used to inspect it.
#[derive(Debug)]
pub struct Inventory {
    machine: Machine,
    root: String,
    tree: Option<Tree>,
    remote: Option<Remote>,
}

impl Machine {
    /// Inspect an exact destination without following a final symbolic link.
    ///
    /// # Errors
    ///
    /// Rejects incomplete listings, a link at the root, or unsupported files.
    pub async fn inventory(&self, path: &str) -> Result<Inventory, Failure> {
        self.inventory_filtered(path, &mut Selection::default())
            .await
    }

    /// Inspect selected paths for a sync.
    ///
    /// # Errors
    ///
    /// As for [`Self::inventory`] on the selected paths.
    pub async fn inventory_filtered(
        &self,
        path: &str,
        selection: &mut Selection,
    ) -> Result<Inventory, Failure> {
        let root = path.trim_end_matches('/');
        let name = root.rsplit('/').next().unwrap_or_default();
        if !is_safe_component(name) || root.split('/').any(|p| p == "..") {
            return Err(Failure::Fatal(
                "Give a named SSH destination without parent traversal.".into(),
            ));
        }
        let (tree, remote) = match self.lstat_opt(root).await? {
            None => (None, None),
            Some(attrs)
                if selection.leftovers.is_some()
                    && matches!(attrs.kind(), Kind::Link | Kind::Other) =>
            {
                selection.leave_over("");
                (None, None)
            }
            Some(attrs) if matches!(attrs.kind(), Kind::Directory | Kind::File) => {
                let remote =
                    Remote::over_filtered(self.session.clone(), &self.host, root, selection)
                        .await?;
                if remote.skipped() != remote.unfinished() && selection.leftovers.is_none() {
                    return Err(Failure::Fatal(
                        "The SSH destination contains unsupported entries. Resolve them before syncing.".into(),
                    ));
                }
                let description = remote.describe().await?;
                let tree =
                    Tree::new(name, DEFAULT_CHUNK_SIZE, description.entries).map_err(|_| {
                        Failure::Fatal("Check the names in the SSH destination and retry.".into())
                    })?;
                (Some(tree), Some(remote))
            }
            Some(_) => {
                return Err(Failure::Fatal(
                    "Name a regular file or directory as SSH destination. Links are refused."
                        .into(),
                ));
            }
        };
        Ok(Inventory {
            machine: self.clone(),
            root: root.to_owned(),
            tree,
            remote,
        })
    }
}

impl Inventory {
    /// The exact file or directory, if present.
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    /// How many files the other machine is asked to do something with at a
    /// time. As many requests are on their way with `sftp` of OpenSSH.
    pub fn at_once(&self) -> usize {
        64
    }

    /// Readable source over the same snapshot, for checksum verification.
    pub fn source(&self) -> Option<&dyn Source> {
        self.remote.as_ref().map(|r| r as &dyn Source)
    }

    /// Recheck the entry against the listing before linking or removing it.
    async fn checked(&self, path: &str) -> Result<(String, Kind), Failure> {
        let changed = || {
            Failure::Changed(format!(
                "SSH destination {path:?} changed. Check it and retry."
            ))
        };
        let tree = self.tree.as_ref().ok_or_else(changed)?;
        let i = tree
            .entries()
            .binary_search_by(|entry| entry.path.as_str().cmp(path))
            .map_err(|_| changed())?;
        let entry = &tree.entries()[i];
        let target = self.target(path);
        let now = self.machine.lstat_opt(&target).await?.ok_or_else(changed)?;
        let is_still = match (&entry.kind, now.kind()) {
            (EntryKind::Directory, Kind::Directory) | (EntryKind::Symlink { .. }, Kind::Link) => {
                true
            }
            (EntryKind::File { size }, Kind::File) => {
                let listed = tree.metadata(i).and_then(|found| found.modified);
                now.size == Some(*size)
                    && now.modified.map(i64::from) == listed.map(|at| at.seconds)
            }
            _ => false,
        };
        if !is_still {
            return Err(changed());
        }
        Ok((target, now.kind()))
    }

    /// Where `path` is on the other machine.
    fn target(&self, path: &str) -> String {
        if path.is_empty() {
            return self.root.clone();
        }
        format!("{}/{path}", self.root)
    }

    /// Compare the server's absolute destination with a user-supplied backup directory.
    ///
    /// # Errors
    ///
    /// Refuses overlapping paths, including home-relative aliases.
    pub async fn check_backup_dir(&self, dir: &str) -> Result<(), Failure> {
        let Some(remote) = &self.remote else {
            return Ok(());
        };
        let absolute = if dir.starts_with('/') {
            dir.to_owned()
        } else {
            let home =
                crate::remote::realpath(&self.machine.session, ".", &self.machine.host).await?;
            format!("{}/{dir}", home.trim_end_matches('/'))
        };
        if model::mirror::overlap(remote.root(), &absolute) {
            return Err(Failure::Fatal(
                "Choose a --backup-dir outside the SSH destination.".into(),
            ));
        }
        Ok(())
    }

    /// Make the folder `dir` that what is taken away is saved in, and those it
    /// lies in. No link may be on the way: from the trash on, or from the top
    /// if the folder is a `custom` one.
    ///
    /// # Errors
    ///
    /// Refuses links and parent traversal, and fails if the server does.
    pub async fn begin_backup(&self, dir: &str, custom: bool) -> Result<(), Failure> {
        let mut names = dir.split('/');
        let is_valid = if custom {
            names.all(|name| name != "..")
        } else {
            names.any(|name| name == model::mirror::TRASH)
        };
        if !is_valid {
            return Err(Failure::Fatal("Choose a valid sync backup path.".into()));
        }
        let mut part = String::new();
        // The way to the destination was gone already, whatever links it has.
        let mut is_below = custom;
        for (i, name) in dir.split('/').enumerate() {
            if i != 0 {
                part.push('/');
            }
            part.push_str(name);
            is_below |= name == model::mirror::TRASH;
            if name.is_empty() || name == "." || !is_below {
                continue;
            }
            self.make_folder_at(&part).await?;
        }
        Ok(())
    }

    /// Link the old file to `to` on the same host before replacing or removing
    /// it, in a folder that is there. If the folder is a `custom` one, an older
    /// file there may be replaced.
    ///
    /// # Errors
    ///
    /// Refuses links, changed files and servers lacking hard links.
    pub async fn backup(&self, path: &str, to: &str, custom: bool) -> Result<(), Failure> {
        let (from, kind) = self.checked(path).await?;
        if kind != Kind::File || to.split('/').any(|name| name == "..") {
            return Err(Failure::Fatal(
                "Choose a regular file and a valid sync backup path.".into(),
            ));
        }
        if custom && let Some(existing) = self.machine.lstat_opt(to).await? {
            if existing.kind() != Kind::File {
                return Err(Failure::Fatal(format!(
                    "SSH backup target {to:?} already exists and is not a regular file."
                )));
            }
            // Only replace an older backup after the new link succeeds.
            let (dir, _) = to.rsplit_once('/').unwrap_or((".", to));
            let number = TEMPORARY.fetch_add(1, Ordering::Relaxed);
            let temp = format!("{dir}/.mux-backup-{}-{number}", std::process::id());
            self.link(&from, &temp).await?;
            let result = self.machine.rename(&temp, to).await;
            if result.is_err() {
                let _ = self
                    .machine
                    .session
                    .ask(&Request::Remove(temp.as_bytes()))
                    .answer()
                    .await;
            }
            return result;
        }
        self.link(&from, to).await
    }

    async fn link(&self, from: &str, to: &str) -> Result<(), Failure> {
        let result = self
            .machine
            .session
            .ask(&Request::Hardlink {
                from: from.as_bytes(),
                to: to.as_bytes(),
            })
            .answer()
            .await?;
        done(&result, "save in trash", to).map_err(|why| Failure::Fatal(format!(
            "{why}. Check permissions and hard-link support on the server. Use --no-trash only if no backup is needed."
        )))
    }

    /// Make a folder that files are moved into. The one it lies in is there.
    ///
    /// # Errors
    ///
    /// Fails if the server refuses, unless the folder is there already.
    pub async fn make_folder(&self, path: &str) -> Result<(), Failure> {
        self.make_folder_at(&self.target(path)).await
    }

    /// As [`Self::make_folder`], of a path on the other machine.
    ///
    /// # Errors
    ///
    /// Fails if the server refuses, or if something else is there, also a link.
    pub async fn make_folder_at(&self, target: &str) -> Result<(), Failure> {
        let asked = self.machine.session.ask(&Request::Mkdir(target.as_bytes()));
        let made = done(&asked.answer().await?, "create directory", target);
        let Err(why) = made else { return Ok(()) };
        match self.machine.lstat_opt(target).await? {
            Some(there) if there.kind() == Kind::Directory => Ok(()),
            Some(_) => Err(Failure::Fatal(format!(
                "SSH path {target:?} is not a directory. Move it aside and retry."
            ))),
            None => Err(why),
        }
    }

    /// Move a listed file to `to`, where nothing was listed.
    ///
    /// # Errors
    ///
    /// Refuses links, changed files and a path where something is by now.
    pub async fn move_file(&self, path: &str, to: &str) -> Result<(), Failure> {
        let target = format!("{}/{to}", self.root);
        let ((from, kind), there) =
            tokio::try_join!(self.checked(path), self.machine.lstat_opt(&target))?;
        if kind != Kind::File {
            return Err(Failure::Changed(format!(
                "SSH destination {path:?} is not a file any more. Check it and retry."
            )));
        }
        // Where `a` and `A` are one name, the file is there under both.
        let is_itself = path.to_lowercase() == to.to_lowercase();
        if there.is_some() && !is_itself {
            return Err(Failure::Changed(format!(
                "Something was put at SSH destination {to:?} during sync. Check it and retry."
            )));
        }
        self.machine.rename_found(&from, &target).await
    }

    /// Remove exactly one previously listed entry, never a whole subtree.
    ///
    /// # Errors
    ///
    /// Refuses changed files and nonempty directories.
    pub async fn remove(&self, path: &str) -> Result<(), Failure> {
        if path.is_empty() {
            return Err(Failure::Fatal(
                "Cannot remove the sync root. Choose a path inside it.".into(),
            ));
        }
        self.remove_checked(path).await
    }

    /// Remove the listed root itself (a single file, or a now-empty root
    /// directory). Used by `mux rm`.
    ///
    /// # Errors
    ///
    /// Refuses changed files and nonempty directories.
    pub async fn remove_root(&self) -> Result<(), Failure> {
        self.remove_checked("").await
    }

    /// Remove what no copy can hold: a link, a pipe or the like that the
    /// listing left over at `path`.
    ///
    /// # Errors
    ///
    /// Refuses a folder, and fails if the server does.
    pub async fn remove_leftover(&self, path: &str) -> Result<(), Failure> {
        let target = self.target(path);
        let there = self.machine.lstat_opt(&target).await?;
        if there.is_none_or(|there| there.kind() == Kind::Directory) {
            return Err(Failure::Changed(format!(
                "SSH destination {path:?} changed. Check it and retry."
            )));
        }
        let request = Request::Remove(target.as_bytes());
        let reply = self.machine.session.ask(&request).answer().await?;
        done(&reply, "remove", &target)
    }

    async fn remove_checked(&self, path: &str) -> Result<(), Failure> {
        let (target, kind) = self.checked(path).await?;
        let request = if kind == Kind::Directory {
            Request::Rmdir(target.as_bytes())
        } else {
            Request::Remove(target.as_bytes())
        };
        let reply = self.machine.session.ask(&request).answer().await?;
        done(&reply, "remove", &target)
    }
}
