use super::{Result, invalid};
use crate::artifact::is_safe_component;
use crate::hex;
use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use core::fmt;

/// Docker's own registry, which a name with no registry is in.
const DOCKER: &str = "docker.io";

/// An image or an artifact in a container registry, optionally narrowed to
/// one platform of it, or to a folder or file of what it is copied as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    registry: String,
    repo: String,
    tag: Option<String>,
    digest: Option<[u8; 32]>,
    path: String,
    folder: bool,
    platform: Option<String>,
}

fn wrong() -> crate::Error {
    invalid(
        "Write `oci://registry/repository:tag`, or `@sha256:` and 64 hex characters in place of the tag. Add `/path` for one file of it and `?platform=linux/arm64` for one platform.",
    )
}

/// A name with a registry before it, as Docker tells them apart: the first
/// part is a registry if it has a dot or a port, or is `localhost`.
fn registry_of(text: &str) -> Option<(&str, &str)> {
    let (first, rest) = text.split_once('/')?;
    let v6 = first.starts_with('[');
    let (host, port) = match first.rsplit_once(':') {
        Some((host, port)) if !v6 || host.ends_with(']') => (host, Some(port)),
        _ => (first, None),
    };
    // `alpine:3.20/index.json` has a tag there and not a port.
    let port = port.is_some_and(is_port);
    (v6 || port || host == "localhost" || host.contains('.')).then_some((first, rest))
}

fn is_port(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit()) && text.parse::<u16>().is_ok()
}

/// Whether `text` can be the host and the port of a registry.
fn is_registry(text: &str) -> bool {
    if let Some(v6) = text.strip_prefix('[') {
        return v6.split_once(']').is_some_and(|(address, port)| {
            !address.is_empty()
                && address.bytes().all(|b| b.is_ascii_hexdigit() || b == b':')
                && (port.is_empty() || port.strip_prefix(':').is_some_and(is_port))
        });
    }
    let (host, port) = match text.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (text, None),
    };
    port.is_none_or(is_port)
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn is_repo_part(part: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    is_safe_component(part)
        && part.bytes().next().is_some_and(plain)
        && part.bytes().last().is_some_and(plain)
        && part
            .bytes()
            .all(|b| plain(b) || matches!(b, b'.' | b'_' | b'-'))
}

fn is_tag(tag: &str) -> bool {
    tag.len() <= 128
        && !tag.starts_with(['.', '-'])
        && !tag.is_empty()
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_platform(text: &str) -> bool {
    matches!(text.split('/').count(), 2 | 3)
        && text.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

impl Image {
    pub(super) fn parse(rest: &str) -> Result<Self> {
        let text = rest.strip_prefix("//").ok_or_else(wrong)?;
        let (text, platform) = match text.split_once('?') {
            Some((text, query)) => {
                let platform = query.strip_prefix("platform=").ok_or_else(wrong)?;
                if !is_platform(platform) {
                    return Err(wrong());
                }
                (text, Some(platform.to_owned()))
            }
            None => (text, None),
        };
        let (registry, after) = registry_of(text).unwrap_or((DOCKER, text));
        // A repository has no colon and no `@` in it, so the first of
        // either ends it. Only then can a path begin.
        let end = after.find([':', '@']).unwrap_or(after.len());
        let (repo, mut after) = after.split_at(end);
        let mut take = |mark: char| {
            let named = after.strip_prefix(mark)?;
            let (named, left) = named.split_at(
                // A digest has a colon of its own.
                named
                    .find(|c| c == '/' || (mark == ':' && c == '@'))
                    .unwrap_or(named.len()),
            );
            after = left;
            Some(named)
        };
        let tag = take(':');
        let digest = take('@');
        let repo = if tag.is_none() && digest.is_none() {
            repo.strip_suffix('/').unwrap_or(repo)
        } else {
            repo
        };
        let digest = digest
            .map(|text| {
                let hex = text.strip_prefix("sha256:").ok_or_else(wrong)?;
                hex::decode_32(hex).ok_or_else(wrong)
            })
            .transpose()?;
        let folder = after.is_empty() || after.ends_with('/');
        let path = after.trim_matches('/');
        let registry = match registry.to_ascii_lowercase() {
            hub if matches!(hub.as_str(), "index.docker.io" | "registry-1.docker.io") => {
                DOCKER.to_owned()
            }
            registry => registry,
        };
        // What Docker calls `alpine` is `library/alpine` in its registry.
        let repo = if registry == DOCKER && !repo.contains('/') {
            format!("library/{repo}")
        } else {
            repo.to_owned()
        };
        if !is_registry(&registry)
            || repo.len() > 255
            || !repo.split('/').all(is_repo_part)
            || tag.is_some_and(|tag| !is_tag(tag))
            || (!path.is_empty() && !path.split('/').all(is_safe_component))
            || path.chars().any(char::is_control)
        {
            return Err(wrong());
        }
        Ok(Self {
            registry,
            repo,
            tag: tag.map(ToOwned::to_owned),
            digest,
            path: path.to_owned(),
            folder,
            platform,
        })
    }

    /// The registry's host, with its port if one was given.
    pub fn registry(&self) -> &str {
        &self.registry
    }
    /// The repository there.
    pub fn repo(&self) -> &str {
        &self.repo
    }
    /// The tag that was given, if one was.
    pub fn tag(&self) -> Option<&str> {
        self.tag.as_deref()
    }
    /// The SHA-256 digest that was given, if one was. It goes before a tag.
    pub fn digest(&self) -> Option<[u8; 32]> {
        self.digest
    }
    /// What to ask the registry for: the digest, or the tag, or `latest`.
    pub fn reference(&self) -> String {
        match (&self.digest, &self.tag) {
            (Some(digest), _) => format!("sha256:{}", hex::encode(digest)),
            (None, tag) => tag.as_deref().unwrap_or("latest").to_owned(),
        }
    }
    /// The one platform that is wanted, as `os/architecture` with a variant
    /// after it if one was given.
    pub fn platform(&self) -> Option<&str> {
        self.platform.as_deref()
    }
    /// Path below what the image is copied as, with no slash at either end.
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

impl fmt::Display for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "oci://{}/{}", self.registry, self.repo)?;
        if let Some(tag) = &self.tag {
            write!(f, ":{tag}")?;
        }
        if let Some(digest) = &self.digest {
            write!(f, "@sha256:{}", hex::encode(digest))?;
        }
        if !self.path.is_empty() {
            write!(f, "/{}", self.path)?;
            if self.folder {
                f.write_str("/")?;
            }
        }
        if let Some(platform) = &self.platform {
            write!(f, "?platform={platform}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn a_name_is_read_as_docker_reads_it_and_prints_whole() {
        let pinned = format!("//ghcr.io/org/app@sha256:{SHA}");
        let both = format!("//ghcr.io/org/app:v1@sha256:{SHA}/index.json");
        let digest = format!("sha256:{SHA}");
        for (text, registry, repo, reference, path, folder) in [
            (
                "//alpine",
                "docker.io",
                "library/alpine",
                "latest",
                "",
                true,
            ),
            (
                "//alpine:3.20",
                "docker.io",
                "library/alpine",
                "3.20",
                "",
                true,
            ),
            (
                "//alpine:3.20/index.json",
                "docker.io",
                "library/alpine",
                "3.20",
                "index.json",
                false,
            ),
            ("//org/app:v1", "docker.io", "org/app", "v1", "", true),
            (
                "//registry-1.docker.io/org/app",
                "docker.io",
                "org/app",
                "latest",
                "",
                true,
            ),
            (
                "//GHCR.io/org/team/app:v1/",
                "ghcr.io",
                "org/team/app",
                "v1",
                "",
                true,
            ),
            ("//localhost/app", "localhost", "app", "latest", "", true),
            (
                "//localhost:5000/app:v1/a b/c/",
                "localhost:5000",
                "app",
                "v1",
                "a b/c",
                true,
            ),
            ("//[::1]:5000/app", "[::1]:5000", "app", "latest", "", true),
            (&pinned, "ghcr.io", "org/app", &digest, "", true),
            (&both, "ghcr.io", "org/app", &digest, "index.json", false),
        ] {
            let image = Image::parse(text).unwrap();
            assert_eq!(
                (
                    image.registry(),
                    image.repo(),
                    image.reference().as_str(),
                    image.path()
                ),
                (registry, repo, reference, path),
                "{text}"
            );
            assert_eq!(image.folder(), folder, "{text}");
            let printed = format!("{image}");
            assert_eq!(Image::parse(&printed[4..]).unwrap(), image, "{printed}");
        }
        let one = Image::parse("//alpine:3.20?platform=linux/arm64/v8").unwrap();
        assert_eq!(one.platform(), Some("linux/arm64/v8"));
        assert_eq!(one.name(), "alpine");
        assert_eq!(
            format!("{one}"),
            "oci://docker.io/library/alpine:3.20?platform=linux/arm64/v8"
        );
    }

    #[test]
    fn what_no_registry_would_take_is_refused() {
        for bad in [
            "alpine",
            "//",
            "///app",
            "//ghcr.io/",
            "//ghcr.io/Org/app",
            "//ghcr.io/org//app",
            "//ghcr.io/org/../app",
            "//ghcr.io/org/app:",
            "//ghcr.io/org/app:.v1",
            "//ghcr.io/org/app@sha256:abc",
            "//ghcr.io/org/app@sha512:abc",
            "//ghcr.io/org/app:v1/../x",
            "//ghcr.io/org/app:v1/a//b",
            "//user:secret@ghcr.io/org/app",
            "//ghcr.io:port/app",
            "//alpine?platform=linux",
            "//alpine?arch=arm64",
            "//-host.io/app",
        ] {
            assert!(Image::parse(bad).is_err(), "{bad}");
        }
    }
}
