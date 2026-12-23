//! Encrypted places, `crypt:FOLDER//path`, on a command line.
//!
//! What is encrypted, and how, is known to the `crypt` crate. Here a place
//! that is written with plain names is turned into the place where the
//! encrypted ones are, and what a command says of that is said with the
//! plain ones again.

use super::cp::{self, Listing};
use super::exit::{Exit, misuse};
use super::ui;
use anyhow::Context;
use mux::artifact::{FileDigest, PART_SUFFIX};
use mux::crypt::{Keys, Kind, Opened, Sealed};
use mux::filter::{Rules, Selection};
use mux::place::{Failure, Source};
use mux::{Crypt, Location};
use std::collections::BTreeSet;
use std::path::{MAIN_SEPARATOR, Path};
use std::sync::{Arc, OnceLock};

/// Where the password is read from. An argument would show it to every
/// user of this machine.
const PASSWORD: &str = "MUX_CRYPT_PASSWORD";
/// Where the second one is read from, if there is one.
const SECOND: &str = "MUX_CRYPT_PASSWORD2";

/// How many names in an encrypted folder are looked at to see whether the
/// password is the one it was encrypted with.
const ENOUGH: usize = 100;

/// An encrypted folder with the keys to it, and the place in it that a
/// command names.
#[derive(Clone, Debug)]
pub(super) struct Vault {
    keys: Arc<Keys>,
    place: Crypt,
}

/// The keys the passwords in the environment give. They are made once: that
/// takes a while, and is meant to.
fn keys() -> anyhow::Result<Arc<Keys>> {
    static KEYS: OnceLock<Arc<Keys>> = OnceLock::new();
    if let Some(keys) = KEYS.get() {
        return Ok(keys.clone());
    }
    let said = |name| match std::env::var(name) {
        Err(std::env::VarError::NotUnicode(_)) => misuse(format!("{name} is not text.")),
        said => Ok(said.unwrap_or_default()),
    };
    let (password, second) = (said(PASSWORD)?, said(SECOND)?);
    if password.is_empty() {
        return misuse(format!(
            "Set {PASSWORD} to the password of the encrypted folder. A new folder is encrypted \
             with the one you choose, and cannot be read again without it. If it has a second \
             password, set {SECOND} to that."
        ));
    }
    let made = Arc::new(Keys::from_password(&password, &second)?);
    Ok(KEYS.get_or_init(|| made).clone())
}

/// Whether a name is one that a system puts in a folder of its own accord,
/// or mux itself. No encrypted name begins with a dot.
fn is_beside_the_point(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with('.'))
}

/// What a listing of the encrypted names left out.
#[derive(Default)]
pub(super) struct LeftOut {
    /// What the rules left out, by its plain names.
    pub(super) by_the_rules: BTreeSet<String>,
    /// What was not encrypted with this password.
    pub(super) strange: Vec<String>,
    /// What copies that were cut off left behind.
    pub(super) unfinished: Vec<String>,
}

impl Vault {
    /// Where on disk, on another machine or in a store `place` is. What is
    /// in an encrypted folder is there under its encrypted name, and comes
    /// with the vault that turns it back.
    pub(super) fn behind(place: &Location) -> anyhow::Result<(Location, Option<Self>)> {
        let Location::Crypt(place) = place else {
            return Ok((place.clone(), None));
        };
        let vault = Self {
            keys: keys()?,
            place: place.clone(),
        };
        let kind = if place.folder {
            Kind::Folder
        } else {
            Kind::File
        };
        let Some(path) = vault.keys.seal_path(&place.path, kind) else {
            return misuse(format!(
                "A name in {place} is too long to be encrypted. There is room for 143 bytes."
            ));
        };
        Ok((place.stored_at(&path), Some(vault)))
    }

    /// The name that the folder at `path` below the place has there.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn sealed(&self, path: &str) -> anyhow::Result<String> {
        let sealed = self.keys.seal_path(path, Kind::Folder);
        sealed.with_context(|| format!("A name in {path} is too long to be encrypted."))
    }

    /// What `source` holds, decrypted. What was not encrypted with this
    /// password is left out of it.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) async fn open(&self, source: Arc<dyn Source>) -> anyhow::Result<Arc<dyn Source>> {
        let name = place_name(&self.place);
        let (opened, _) = Opened::new(source, self.keys.clone(), name).await?;
        Ok(Arc::new(opened))
    }

    /// Whether this is the encrypted folder itself, and nothing in it.
    pub(super) fn is_all_of_it(&self) -> bool {
        self.place.path.is_empty()
    }

    /// `rules` for a listing of the encrypted names. What was not encrypted
    /// with this password is left out of it.
    pub(super) fn rules(&self, rules: &Rules) -> Rules {
        rules.clone().through(self.keys.clone())
    }

    /// The path that is stored under `path`, if it was encrypted with this
    /// password.
    pub(super) fn plain(&self, path: &str) -> Option<String> {
        let open = |kind| self.keys.open_path(path, kind);
        open(Kind::File).or_else(|| open(Kind::Folder))
    }

    /// Whether `path` is that of a file which is not whole yet, and will be
    /// one that is encrypted with this password.
    fn is_unfinished(&self, path: &str) -> bool {
        path.strip_suffix(PART_SUFFIX)
            .is_some_and(|path| self.plain(path).is_some())
    }

    /// What the paths are that a listing of the encrypted names left out.
    pub(super) fn sort(&self, paths: &BTreeSet<String>) -> LeftOut {
        let mut left_out = LeftOut::default();
        for path in paths {
            if let Some(plain) = self.plain(path) {
                left_out.by_the_rules.insert(plain);
            } else if self.is_unfinished(path) {
                left_out.unfinished.push(path.clone());
            } else {
                left_out.strange.push(path.clone());
            }
        }
        left_out
    }

    /// The place of `path` in the encrypted folder, as it is written. Its
    /// names are plain ones.
    fn at(&self, path: &str) -> String {
        Crypt {
            path: path.to_owned(),
            folder: path.is_empty(),
            ..self.place.clone()
        }
        .to_string()
    }

    /// `path`, whose names are encrypted, below the place the command
    /// names, as it is written with plain ones.
    pub(super) fn below(&self, path: &str) -> String {
        let Some(plain) = self.plain(path) else {
            return format!("{path} in {}", self.place);
        };
        let names = [self.place.path.as_str(), plain.as_str()];
        let names: Vec<&str> = names.into_iter().filter(|name| !name.is_empty()).collect();
        self.at(&names.join("/"))
    }

    /// `real`, which is a place on disk, on another machine or in a store,
    /// as it is written with plain names. It is given back as it is if it
    /// is not in the encrypted folder.
    pub(super) fn shown(&self, real: &str) -> String {
        let (folder, local) = match &*self.place.root {
            Location::Local(path) => (path.clone(), true),
            other => (other.to_string(), false),
        };
        let between = |c: char| c == '/' || (local && c == MAIN_SEPARATOR);
        let Some(below) = real.strip_prefix(folder.trim_end_matches(between)) else {
            return real.to_owned();
        };
        // What follows a host is marked if it is in the home folder.
        let below = below.trim_start_matches(between);
        let below = below.strip_prefix("~/").unwrap_or(below);
        let names: Vec<&str> = below.split(between).filter(|n| !n.is_empty()).collect();
        match self.plain(&names.join("/")) {
            Some(plain) => self.at(&plain),
            None => real.to_owned(),
        }
    }

    /// Up to [`ENOUGH`] names in the encrypted folder.
    async fn some_names(&self) -> anyhow::Result<Vec<String>> {
        match &*self.place.root {
            Location::Local(path) => {
                if Path::new(path).is_file() {
                    return self.is_a_file();
                }
                let listed = match std::fs::read_dir(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                    listed => listed.with_context(|| format!("Cannot list {path}")),
                };
                let mut names = Vec::new();
                for entry in listed?.take(ENOUGH) {
                    names.push(entry?.file_name().to_string_lossy().into_owned());
                }
                Ok(names)
            }
            #[cfg(feature = "ssh")]
            Location::Remote(remote) => {
                let machine = super::reached::machine(remote).await?;
                match machine.names(&remote.path).await? {
                    Some(names) => Ok(names),
                    None => self.is_a_file(),
                }
            }
            #[cfg(feature = "cloud")]
            Location::Cloud(cloud) => {
                let store = super::reached::store(cloud).await?;
                Ok(store.some_names(&cloud.path, ENOUGH).await?)
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Refuses a folder that holds something, and nothing that was
    /// encrypted with this password. Whatever was written there could not
    /// be read together with the rest.
    pub(super) async fn fits(&self) -> anyhow::Result<()> {
        let names = self.some_names().await?;
        let names = names.iter().filter(|name| !is_beside_the_point(name));
        let mut fit = names.map(|name| self.plain(name).is_some() || self.is_unfinished(name));
        match fit.next() {
            Some(false) if !fit.any(|fits| fits) => self.another_password(),
            _ => Ok(()),
        }
    }

    fn is_a_file<T>(&self) -> anyhow::Result<T> {
        misuse(format!(
            "{} is a file. Name the folder that is encrypted, and the file in it after `//`.",
            self.place.root
        ))
    }

    fn another_password<T>(&self) -> anyhow::Result<T> {
        misuse(format!(
            "Nothing in {} was encrypted with this password. Check {PASSWORD} and {SECOND}, and \
             that this is the encrypted folder. A new one begins empty, or is not there yet.",
            self.place.root
        ))
    }

    /// What `sources` hold, encrypted. Symbolic links have no encrypted
    /// form: they are left out and that is said, or refused if `all` of it
    /// is wanted.
    pub(super) async fn seal(
        &self,
        sources: Vec<Arc<dyn Source>>,
        all: bool,
    ) -> anyhow::Result<Vec<Arc<dyn Source>>> {
        let mut encrypted: Vec<Arc<dyn Source>> = Vec::with_capacity(sources.len());
        for source in sources {
            let (sealed, links) = Sealed::new(source, self.keys.clone()).await?;
            if !links.is_empty() {
                let links = ui::plural(links.len(), "link");
                if all {
                    return misuse(format!(
                        "The source has {links}, and an encrypted place cannot hold one. Pass \
                         --copy-links to copy what a link names, or leave links out with \
                         --exclude."
                    ));
                }
                eprintln!(
                    "note: left out {links}, which an encrypted place cannot hold. --copy-links \
                     copies what a link names."
                );
            }
            encrypted.push(Arc::new(sealed));
        }
        Ok(encrypted)
    }
}

/// What an encrypted place holds, decrypted, as [`cp::read_sources`] gives
/// what any other place holds.
pub(super) async fn read(
    place: &Location,
    to: Option<&str>,
    hash: Option<FileDigest>,
    mirrors: &[String],
    mode: Listing,
    selection: &mut Selection,
) -> anyhow::Result<Vec<Arc<dyn Source>>> {
    if hash.is_some() || !mirrors.is_empty() {
        return misuse(format!(
            "--hash and --mirror are for a source on the web, and {place} is not"
        ));
    }
    let (real, Some(vault)) = Vault::behind(place)? else {
        return misuse(format!("{place} is not an encrypted place."));
    };
    let rules = selection.rules.clone();
    selection.rules = vault.rules(&rules);
    let listed = Box::pin(cp::read_sources(&real, to, None, &[], mode, selection)).await;
    selection.rules = rules;
    let LeftOut {
        by_the_rules,
        mut strange,
        unfinished,
    } = vault.sort(&selection.excluded);
    selection.excluded = by_the_rules;
    let listed = match listed {
        // Under another password everything has another name. And a file in
        // place of the folder is absent to one system and an error to
        // another, since its path is given with a slash at the end.
        Err(error) => {
            let absent = Exit::of(&error) == Exit::Absent;
            if absent || matches!(*vault.place.root, Location::Local(_)) {
                vault.fits().await?;
            }
            if absent {
                return Err(Failure::Absent(format!("Nothing is at {place}.")).into());
            }
            return Err(error);
        }
        Ok(listed) => listed,
    };
    let name = place_name(&vault.place);
    let mut sources: Vec<Arc<dyn Source>> = Vec::with_capacity(listed.len());
    let mut cut_off = Vec::new();
    for source in listed {
        let (opened, left_out) = Opened::new(source, vault.keys.clone(), name).await?;
        strange.extend(left_out.strange);
        cut_off.extend(left_out.cut_off);
        let entries = opened.entries();
        if vault.is_all_of_it() && entries.first().is_none_or(|(root, _)| root.is_file()) {
            return vault.is_a_file();
        }
        if entries.is_empty() {
            return Err(Failure::Corrupt(format!(
                "{place} cannot be decrypted: the end of the file is missing. Copy it there again."
            ))
            .into());
        }
        let nothing = entries.len() <= 1 && selection.excluded.is_empty() && unfinished.is_empty();
        strange.retain(|path| !is_beside_the_point(path));
        if vault.is_all_of_it() && nothing && !strange.is_empty() {
            return vault.another_password();
        }
        sources.push(Arc::new(opened));
    }
    for (left_out, unfinished, why) in [
        (&strange, 0, "not encrypted with this password"),
        (&cut_off, 0, "the end of the file is missing"),
        (&unfinished, unfinished.len(), "a copy that was cut off"),
    ] {
        let Some(first) = left_out.first() else {
            continue;
        };
        if mode.refuses(left_out.len(), unfinished) {
            return misuse(format!(
                "{} in {place} cannot be decrypted, {first} for one: {why}. Move them elsewhere \
                 or copy them again before comparing folders or using --delete.",
                ui::plural(left_out.len(), "thing"),
            ));
        }
        mode.note(left_out.len(), &format!("{first} for one: {why}"));
    }
    Ok(sources)
}

/// The name of what `place` names, if it is something in the folder.
fn place_name(place: &Crypt) -> Option<&str> {
    place
        .path
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
}
