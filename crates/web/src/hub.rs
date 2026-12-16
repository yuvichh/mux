//! Read one Hub revision. The repository API returns the commit and the
//! complete list of Git blobs (including LFS metadata) in the same response.
//! Download URLs always name that commit, never a moving branch or tag.

use crate::origin;
use model::artifact::{Entry, EntryKind, EntryMetadata, FileDigest, is_safe_component};
use model::filter::Selection;
use model::listing::{self, Listed};
use model::location::Hub;
use model::place::{Capabilities, Description, Failure, Foreknown, Pending, Reader, Source};
use reqwest::header::{self, HeaderValue};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

const HUB: &str = "https://huggingface.co";
const ACCESS: &str = "Check the Hugging Face repository and revision. For private or gated files, get access and set HF_TOKEN to a read token.";
const INVALID: &str = "Incomplete or invalid Hugging Face repository metadata. Check HF_ENDPOINT and the revision before retrying.";
const ENDPOINT: &str = "Set HF_ENDPOINT to an HTTPS Hub URL without credentials, query or fragment, or unset it for huggingface.co.";
const TOKEN: &str = "Set HF_TOKEN to a single-line read token or unset it for public files.";

/// A single file, directory or complete repository at one immutable commit.
#[derive(Debug)]
pub struct Snapshot {
    hub: Connection,
    commit: String,
    root: Url,
    description: Description,
}

#[derive(Debug)]
struct Connection {
    client: Client,
    endpoint: Url,
    auth: Option<HeaderValue>,
}

#[derive(Deserialize)]
struct Revision {
    sha: String,
    siblings: Vec<Blob>,
}

#[derive(Deserialize)]
struct Blob {
    rfilename: String,
    size: u64,
    #[serde(rename = "blobId")]
    id: String,
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    sha256: String,
    size: u64,
}

fn invalid() -> Failure {
    Failure::Fatal(INVALID.into())
}

fn object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl Blob {
    fn known(&self) -> Result<Foreknown, Failure> {
        if !object_id(&self.id) {
            return Err(invalid());
        }
        let digest = if let Some(lfs) = &self.lfs {
            if lfs.size != self.size {
                return Err(invalid());
            }
            Some(FileDigest::Sha256(
                model::hex::decode_32(&lfs.sha256).ok_or_else(invalid)?,
            ))
        } else {
            None
        };
        // A Git blob ID hashes a header as well as the contents. It is a
        // version validator, never a digest of the bytes mux writes.
        Ok(Foreknown {
            validator: self.id.as_bytes().to_vec(),
            digest,
        })
    }
}

impl Revision {
    fn check(&self, place: &Hub) -> Result<(), Failure> {
        if !object_id(&self.sha) || self.siblings.is_empty() {
            return Err(invalid());
        }
        if object_id(place.revision()) && !self.sha.eq_ignore_ascii_case(place.revision()) {
            return Err(Failure::Changed(format!(
                "{place} resolved to another commit. Check the revision and retry."
            )));
        }
        Ok(())
    }

    fn describe(
        &self,
        place: &Hub,
        digest: Option<FileDigest>,
        selection: &mut Selection,
    ) -> Result<Description, Failure> {
        self.check(place)?;
        let mut names = HashSet::new();
        let mut exact = None;
        let mut folder = false;
        let mut listed = Vec::new();
        let mut versions = Vec::new();
        for file in &self.siblings {
            let path = file.rfilename.as_str();
            if !names.insert(path)
                || !path.split('/').all(is_safe_component)
                || path.chars().any(char::is_control)
            {
                return Err(invalid());
            }
            let version = file.known()?;
            if path == place.path() {
                exact = Some((file, version));
                continue;
            }
            let relative = if place.path().is_empty() {
                path
            } else if let Some(rest) = path
                .strip_prefix(place.path())
                .and_then(|p| p.strip_prefix('/'))
            {
                rest
            } else {
                continue;
            };
            folder = true;
            if selection.skip_key(relative, false) || selection.skip_file(relative, file.size, None)
            {
                continue;
            }
            listed.push(Listed {
                path: relative.to_owned(),
                size: file.size,
                modified: None,
            });
            versions.push(version);
        }
        let name = place.name().to_owned();
        if let Some((file, mut known)) = exact {
            if folder {
                return Err(invalid());
            }
            if place.folder() {
                return Err(Failure::Fatal(format!(
                    "{place} is a file. Remove the trailing slash."
                )));
            }
            known.digest = digest.or(known.digest);
            let entry = Entry {
                path: String::new(),
                kind: EntryKind::File { size: file.size },
            };
            let recorded = EntryMetadata {
                mode: listing::FILE_MODE,
                modified: None,
            };
            return Ok(Description {
                name,
                entries: vec![(entry, recorded)],
                known: vec![known],
            });
        }
        if !folder {
            return Err(Failure::Absent(format!(
                "Nothing is at {place}. Check the revision and path."
            )));
        }
        if digest.is_some() {
            return Err(Failure::Fatal(
                "Give --hash for one Hugging Face file, or omit it for a folder.".into(),
            ));
        }
        let made = listing::folder(&listed);
        if made.left_out != 0 {
            return Err(invalid());
        }
        let known = made
            .from
            .into_iter()
            .map(|index| {
                index
                    .and_then(|i| versions.get(i))
                    .cloned()
                    .unwrap_or_default()
            })
            .collect();
        Ok(Description {
            name,
            entries: made.entries,
            known,
        })
    }
}

fn below(mut url: Url, path: &str) -> Result<Url, Failure> {
    if !path.is_empty() {
        url.path_segments_mut()
            .map_err(|()| invalid())?
            .pop_if_empty()
            .extend(path.split('/'));
    }
    Ok(url)
}

fn allowed(url: &Url) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.has_host()
        && (url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))))
}

impl Connection {
    fn new(endpoint: &str, token: Option<&str>) -> Result<Self, Failure> {
        let endpoint = Url::parse(endpoint)
            .ok()
            .filter(|u| allowed(u) && u.query().is_none() && u.fragment().is_none())
            .ok_or_else(|| Failure::Fatal(ENDPOINT.into()))?;
        let auth = token
            .filter(|t| !t.is_empty())
            .map(|token| {
                let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| Failure::Fatal(TOKEN.into()))?;
                value.set_sensitive(true);
                Ok::<_, Failure>(value)
            })
            .transpose()?;
        let client = crate::client_with_redirects(
            &crate::Options::default(),
            reqwest::redirect::Policy::none(),
        )?;
        Ok(Self {
            client,
            endpoint,
            auth,
        })
    }

    // Follow relative resolver redirects and signed CDN URLs. A token is
    // only for the Hub; a CDN URL is itself a secret and never printed.
    async fn get(
        &self,
        public: &Url,
        range: Option<(u64, u64)>,
        commit: Option<&str>,
    ) -> Result<Response, Failure> {
        let mut url = public.clone();
        for _ in 0..10 {
            let mut request = self
                .client
                .get(url.clone())
                .header(header::ACCEPT_ENCODING, "identity");
            if url.origin() == self.endpoint.origin()
                && let Some(auth) = &self.auth
            {
                request = request.header(header::AUTHORIZATION, auth);
            }
            if let Some((first, last)) = range {
                request = request.header(header::RANGE, format!("bytes={first}-{last}"));
            }
            let response = request.send().await.map_err(|e| {
                Failure::Unreachable(format!(
                    "Cannot reach {public}. Check the connection: {}",
                    e.without_url()
                ))
            })?;
            if let (Some(expected), Some(actual)) =
                (commit, response.headers().get("x-repo-commit"))
                && actual != expected
            {
                return Err(Failure::Changed(
                    "Hugging Face returned a different repository revision. Retry the copy.".into(),
                ));
            }
            match response.status() {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(Failure::Fatal(ACCESS.into()));
                }
                StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT => {
                    url = response
                        .headers()
                        .get(header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| url.join(s).ok())
                        .filter(|next| {
                            allowed(next)
                                && (next.origin() == url.origin()
                                    || range.is_some() && next.scheme() == url.scheme())
                        })
                        .ok_or_else(|| {
                            Failure::Fatal(
                                "Invalid Hub redirect. Check HF_ENDPOINT and the repository name."
                                    .into(),
                            )
                        })?;
                }
                StatusCode::OK | StatusCode::PARTIAL_CONTENT => return Ok(response),
                status => return Err(origin::refused(status, public)),
            }
        }
        Err(Failure::Fatal(
            "Too many Hub redirects. Check HF_ENDPOINT and the repository name.".into(),
        ))
    }

    async fn revision(&self, place: &Hub) -> Result<Revision, Failure> {
        let path = format!("api/{}/{}/revision", place.kind(), place.repo());
        let mut url = below(self.endpoint.clone(), &path)?;
        // A revision such as refs/pr/3 is one URL segment, unlike a path.
        url.path_segments_mut()
            .map_err(|()| invalid())?
            .push(place.revision());
        url.set_query(Some("blobs=true"));
        let mut response = self.get(&url, None, None).await?;
        if response.status() != StatusCode::OK || response.headers().contains_key(header::LINK) {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| {
            Failure::Unreachable(
                "Hub metadata was cut short. Check the connection and retry.".into(),
            )
        })? {
            if bytes.len().saturating_add(chunk.len()) > 64 * 1024 * 1024 {
                return Err(Failure::Fatal(
                    "Hub metadata exceeds 64 MiB. Choose a smaller repository.".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| invalid())
    }
}

impl Snapshot {
    /// Resolve a Hub location using `HF_ENDPOINT` and optional `HF_TOKEN`.
    /// Only metadata is transferred until the first file is opened.
    ///
    /// # Errors
    /// Fails on a missing path, inaccessible revision or ambiguous listing.
    pub async fn find(
        place: &Hub,
        digest: Option<FileDigest>,
        selection: &mut Selection,
    ) -> Result<Self, Failure> {
        let endpoint = std::env::var("HF_ENDPOINT").unwrap_or_else(|_| HUB.to_owned());
        let token = std::env::var("HF_TOKEN").ok();
        let hub = Connection::new(&endpoint, token.as_deref())?;
        Self::at(hub, place, digest, selection).await
    }

    async fn at(
        hub: Connection,
        place: &Hub,
        digest: Option<FileDigest>,
        selection: &mut Selection,
    ) -> Result<Self, Failure> {
        let revision = hub.revision(place).await?;
        let description = revision.describe(place, digest, selection)?;
        let mut root = hub.endpoint.clone();
        if place.kind() != "models" {
            root = below(root, place.kind())?;
        }
        root = below(root, &format!("{}/resolve/{}", place.repo(), revision.sha))?;
        root = below(root, place.path())?;
        Ok(Self {
            hub,
            commit: revision.sha,
            root,
            description,
        })
    }
}

impl Source for Snapshot {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: true,
            multiplexed: false,
        }
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(std::future::ready(Ok(self.description.clone())))
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        Box::pin(async move {
            let (entry, _) = self
                .description
                .entries
                .get(file)
                .filter(|(entry, _)| entry.is_file())
                .ok_or_else(|| {
                    Failure::Absent("Choose a file in the Hugging Face repository.".into())
                })?;
            let end = offset
                .checked_add(len)
                .filter(|&end| len > 0 && end <= entry.size())
                .ok_or_else(|| {
                    Failure::Absent("Choose a range within the Hugging Face file.".into())
                })?;
            let url = below(self.root.clone(), &entry.path)?;
            let response = self
                .hub
                .get(&url, Some((offset, end - 1)), Some(&self.commit))
                .await?;
            origin::pinned(response, url, entry.size(), offset, end - 1)
        })
    }
}
