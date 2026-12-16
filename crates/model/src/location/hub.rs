use super::{Result, invalid};
use crate::artifact::is_safe_component;
use alloc::borrow::ToOwned;
use alloc::string::String;
use core::fmt;

/// A read-only Hub repository, optionally narrowed to a folder or file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hub {
    kind: &'static str,
    repo: String,
    revision: Option<String>,
    path: String,
    folder: bool,
}

impl Hub {
    pub(super) fn parse(rest: &str) -> Result<Self> {
        let wrong = || {
            invalid(
                "Write `hf://owner/repo@revision/path` or `hf://datasets/owner/repo/path`. Omit @revision for main and set credentials in HF_TOKEN.",
            )
        };
        let after = rest.strip_prefix("//").ok_or_else(wrong)?;
        let (kind, after) = match after.split_once('/') {
            Some(("datasets", tail)) => ("datasets", tail),
            Some(("spaces", tail)) => ("spaces", tail),
            Some(("models", tail)) => ("models", tail),
            _ => ("models", after),
        };
        // For a repository with no owner, an explicit @revision marks
        // where the repository name ends and the path begins.
        let mut parts = after.splitn(3, '/');
        let first = parts.next().unwrap_or_default();
        let (id, path) = match parts.next() {
            Some(_) if first.contains('@') => after.split_once('/').ok_or_else(wrong)?,
            Some(second) => (
                &after[..first.len() + 1 + second.len()],
                parts.next().unwrap_or_default(),
            ),
            None => (first, ""),
        };
        let (repo, revision) = match id.split_once('@') {
            Some((repo, rev)) => (repo, Some(super::percent_decode(rev).ok_or_else(wrong)?)),
            None => (id, None),
        };
        let valid = |word: &str| {
            is_safe_component(word)
                && word
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        };
        if !repo.split('/').all(valid)
            || revision
                .as_deref()
                .is_some_and(|r| !r.split('/').all(valid))
            || after.contains("//")
            || after.chars().any(char::is_control)
        {
            return Err(wrong());
        }
        let folder = path.is_empty() || path.ends_with('/');
        let path = path.trim_end_matches('/');
        if !path.is_empty() && !path.split('/').all(is_safe_component) {
            return Err(wrong());
        }
        Ok(Self {
            kind,
            repo: repo.to_owned(),
            revision,
            path: path.to_owned(),
            folder,
        })
    }

    /// Hub API collection: `models`, `datasets` or `spaces`.
    pub fn kind(&self) -> &'static str {
        self.kind
    }
    /// Repository ID, including its owner when present.
    pub fn repo(&self) -> &str {
        &self.repo
    }
    /// Branch, tag or commit to resolve.
    pub fn revision(&self) -> &str {
        self.revision.as_deref().unwrap_or("main")
    }
    /// Literal repository path, without a leading or trailing slash.
    pub fn path(&self) -> &str {
        &self.path
    }
    /// Whether the location explicitly requests a directory.
    pub fn folder(&self) -> bool {
        self.folder
    }
    /// Name to use when copying this place into a directory.
    pub fn name(&self) -> &str {
        let path = if self.path.is_empty() {
            &self.repo
        } else {
            &self.path
        };
        path.rsplit('/').next().unwrap_or(path)
    }
}

impl fmt::Display for Hub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("hf://")?;
        if self.kind != "models"
            || matches!(
                self.repo.split('/').next(),
                Some("datasets" | "spaces" | "models")
            )
        {
            write!(f, "{}/", self.kind)?;
        }
        f.write_str(&self.repo)?;
        if let Some(revision) = &self.revision {
            write!(f, "@{}", revision.replace('/', "%2F"))?;
        }
        if !self.path.is_empty() {
            write!(f, "/{}", self.path)?;
            if self.folder {
                f.write_str("/")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_paths_round_trip_and_stay_below_the_repository() {
        for (text, kind, repo, rev, path) in [
            ("//org/repo", "models", "org/repo", "main", ""),
            ("//org/repo@v1/a b/", "models", "org/repo", "v1", "a b"),
            (
                "//org/repo@refs%2Fpr%2F8/a",
                "models",
                "org/repo",
                "refs/pr/8",
                "a",
            ),
            (
                "//datasets/me/data/test.csv",
                "datasets",
                "me/data",
                "main",
                "test.csv",
            ),
            (
                "//spaces/me/demo@branch/app.py",
                "spaces",
                "me/demo",
                "branch",
                "app.py",
            ),
            (
                "//gpt2@main/config.json",
                "models",
                "gpt2",
                "main",
                "config.json",
            ),
            (
                "//models/datasets/weights",
                "models",
                "datasets/weights",
                "main",
                "",
            ),
        ] {
            let hub = Hub::parse(text).unwrap();
            assert_eq!(
                (hub.kind(), hub.repo(), hub.revision(), hub.path()),
                (kind, repo, rev, path)
            );
            assert_eq!(hub.folder(), path.is_empty() || text.ends_with('/'));
            assert_eq!(Hub::parse(&alloc::format!("{hub}")[3..]).unwrap(), hub);
        }
        for bad in [
            "//",
            "//org//x",
            "//org/repo@",
            "//org/repo@..",
            "//org/repo@branch%2F..",
            "//user:password@host/repo",
            "//org/repo/../x",
            "//org/repo/x\\file",
        ] {
            assert!(Hub::parse(bad).is_err(), "{bad}");
        }
    }
}
