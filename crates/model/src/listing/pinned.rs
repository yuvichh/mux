//! The files of one fixed version, and which of them a place names.
//!
//! A registry lists every file of a revision at once, with a size and
//! something that vouches for each. A place names all of them, a folder of
//! them, or one. [`pick`] says which that is, and refuses a list that no
//! tree could come of: half of a revision is not a revision.

use super::{FILE_MODE, Listed, folder};
use crate::artifact::{Entry, EntryKind, EntryMetadata, FileDigest, is_safe_component};
use crate::filter::Selection;
use crate::place::{Description, Foreknown};
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;

/// One file of a fixed version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pinned {
    /// Its path from the top of the version.
    pub path: String,
    /// Its size in bytes.
    pub size: u64,
    /// What vouches for it.
    pub known: Foreknown,
}

/// What a place names in a fixed version.
#[derive(Debug, Clone, Copy)]
pub struct Named<'a> {
    /// The path, with no slash at either end. Empty for all of it.
    pub path: &'a str,
    /// Whether the path is written as a folder.
    pub folder: bool,
    /// What a copy of it is called.
    pub name: &'a str,
}

/// Why nothing was picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unpicked {
    /// The list is not one of a tree: a path is unsafe, there twice, or
    /// both a file and a folder.
    NotATree,
    /// The path is written as a folder and is a file.
    AFile,
    /// Nothing is at the path.
    Absent,
    /// A digest was given, and the path is a folder.
    DigestOfAFolder,
}

/// Describes the part of `files` that `named` names. `digest` is what the
/// user says one file must have, and goes before what the list says.
///
/// # Errors
///
/// Says why nothing could be picked.
pub fn pick(
    files: &[Pinned],
    named: Named<'_>,
    digest: Option<FileDigest>,
    selection: &mut Selection,
) -> Result<Description, Unpicked> {
    let mut seen = BTreeSet::new();
    let mut exact = None;
    let mut below = false;
    let mut listed = Vec::new();
    let mut versions = Vec::new();
    for file in files {
        let path = file.path.as_str();
        if !seen.insert(path)
            || !path.split('/').all(is_safe_component)
            || path.chars().any(char::is_control)
        {
            return Err(Unpicked::NotATree);
        }
        if path == named.path {
            exact = Some(file);
            continue;
        }
        let relative = if named.path.is_empty() {
            path
        } else if let Some(rest) = path
            .strip_prefix(named.path)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            rest
        } else {
            continue;
        };
        below = true;
        if selection.skip_key(relative, false) || selection.skip_file(relative, file.size, None) {
            continue;
        }
        listed.push(Listed {
            path: relative.into(),
            size: file.size,
            modified: None,
        });
        versions.push(&file.known);
    }
    if let Some(file) = exact {
        if below {
            return Err(Unpicked::NotATree);
        }
        if named.folder {
            return Err(Unpicked::AFile);
        }
        let entry = Entry {
            path: String::new(),
            kind: EntryKind::File { size: file.size },
        };
        let recorded = EntryMetadata {
            mode: FILE_MODE,
            modified: None,
        };
        let mut known = file.known.clone();
        known.digest = digest.or(known.digest);
        return Ok(Description {
            name: named.name.into(),
            entries: [(entry, recorded)].into(),
            known: [known].into(),
        });
    }
    if !below {
        return Err(Unpicked::Absent);
    }
    if digest.is_some() {
        return Err(Unpicked::DigestOfAFolder);
    }
    let made = folder(&listed);
    if made.left_out != 0 {
        return Err(Unpicked::NotATree);
    }
    let known = made.from.into_iter().map(|index| {
        let version = index.and_then(|index| versions.get(index).copied());
        version.cloned().unwrap_or_default()
    });
    Ok(Description {
        name: named.name.into(),
        known: known.collect(),
        entries: made.entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::borrow::ToOwned;

    fn picked(
        paths: &[&str],
        path: &str,
        folder: bool,
        digest: Option<FileDigest>,
    ) -> Result<Vec<String>, Unpicked> {
        let files: Vec<Pinned> = paths
            .iter()
            .map(|path| Pinned {
                path: (*path).to_owned(),
                size: path.len() as u64,
                known: Foreknown {
                    validator: path.as_bytes().to_vec(),
                    digest: None,
                    hint: None,
                },
            })
            .collect();
        let name = "copy";
        let named = Named { path, folder, name };
        let made = pick(&files, named, digest, &mut Selection::default())?;
        assert_eq!(
            (made.name.as_str(), made.known.len()),
            ("copy", made.entries.len())
        );
        for ((entry, _), known) in made.entries.iter().zip(&made.known) {
            // Each file goes with what vouches for it.
            let whole = [path, &entry.path];
            let whole = whole.into_iter().filter(|part| !part.is_empty());
            let whole = whole.collect::<Vec<_>>().join("/");
            let vouched = if entry.is_file() {
                whole.as_bytes()
            } else {
                b""
            };
            assert_eq!(known.validator, vouched);
        }
        Ok(made
            .entries
            .into_iter()
            .map(|(entry, _)| entry.path)
            .collect())
    }

    #[test]
    fn a_place_names_all_a_folder_or_one_file() {
        let files = ["b/c", "a", "b/d/e", "bc"];
        assert_eq!(
            picked(&files, "", true, None).unwrap(),
            ["", "a", "b", "b/c", "b/d", "b/d/e", "bc"]
        );
        assert_eq!(
            picked(&files, "b", false, None).unwrap(),
            ["", "c", "d", "d/e"]
        );
        assert_eq!(picked(&files, "a", false, None).unwrap(), [""]);
        assert_eq!(picked(&files, "a", true, None), Err(Unpicked::AFile));
        assert_eq!(picked(&files, "c", false, None), Err(Unpicked::Absent));
        assert_eq!(picked(&[], "", true, None), Err(Unpicked::Absent));
        let digest = Some(FileDigest::Sha256([7; 32]));
        assert_eq!(
            picked(&files, "b", false, digest),
            Err(Unpicked::DigestOfAFolder)
        );
        assert!(picked(&files, "a", false, digest).is_ok());
    }

    #[test]
    fn a_list_that_is_no_tree_is_refused_whole() {
        for files in [
            &["../a", "b"][..],
            &["b", "b"],
            &["b", "b/c"],
            &["b", "a//c"],
            &["b", "a\nc"],
        ] {
            assert_eq!(
                picked(files, "", true, None),
                Err(Unpicked::NotATree),
                "{files:?}"
            );
            // Also when what is wrong is not in what was named.
            let named = picked(files, "b", false, None);
            assert_eq!(named, Err(Unpicked::NotATree), "{files:?}");
        }
    }
}
