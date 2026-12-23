//! Read one Hub revision. The repository API returns the commit and the
//! complete list of Git blobs (including LFS metadata) in the same response.
//! Download URLs always name that commit, never a moving branch or tag.

use crate::follow::{self, Ask, allowed};
use crate::origin;
use model::artifact::FileDigest;
use model::filter::Selection;
use model::listing::pinned::{self, Named, Pinned, Unpicked};
use model::location::Hub;
use model::place::{Capabilities, Description, Failure, Foreknown, Pending, Reader, Source};
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;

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
            hint: None,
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
        let files: Result<Vec<Pinned>, Failure> = self
            .siblings
            .iter()
            .map(|file| {
                Ok(Pinned {
                    path: file.rfilename.clone(),
                    size: file.size,
                    known: file.known()?,
                })
            })
            .collect();
        let named = Named {
            path: place.path(),
            folder: place.folder(),
            name: place.name(),
        };
        pinned::pick(&files?, named, digest, selection).map_err(|why| match why {
            Unpicked::NotATree => invalid(),
            Unpicked::AFile => {
                Failure::Fatal(format!("{place} is a file. Remove the trailing slash."))
            }
            Unpicked::Absent => Failure::Absent(format!(
                "Nothing is at {place}. Check the revision and path."
            )),
            Unpicked::DigestOfAFolder => Failure::Fatal(
                "Give --hash for one Hugging Face file, or omit it for a folder.".into(),
            ),
        })
    }
}

pub(crate) fn below(mut url: Url, path: &str) -> Result<Url, Failure> {
    if !path.is_empty() {
        url.path_segments_mut()
            .map_err(|()| invalid())?
            .pop_if_empty()
            .extend(path.split('/'));
    }
    Ok(url)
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

    async fn get(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
        commit: Option<&str>,
    ) -> Result<Response, Failure> {
        let ask = Ask {
            client: &self.client,
            url,
            auth: self.auth.as_ref(),
            headers: HeaderMap::new(),
            range,
            elsewhere: range.is_some(),
            astray: "Invalid Hub redirect. Check HF_ENDPOINT and the repository name.",
        };
        let response = ask
            .send(
                |answer| match (commit, answer.headers().get("x-repo-commit")) {
                    (Some(expected), Some(actual)) if actual != expected => Err(Failure::Changed(
                        "Hugging Face returned a different repository revision. Retry the copy."
                            .into(),
                    )),
                    _ => Ok(()),
                },
            )
            .await?;
        match response.status() {
            StatusCode::OK | StatusCode::PARTIAL_CONTENT => Ok(response),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Failure::Fatal(ACCESS.into())),
            status => Err(origin::refused(status, url)),
        }
    }

    async fn revision(&self, place: &Hub) -> Result<Revision, Failure> {
        let path = format!("api/{}/{}/revision", place.kind(), place.repo());
        let mut url = below(self.endpoint.clone(), &path)?;
        // A revision such as refs/pr/3 is one URL segment, unlike a path.
        url.path_segments_mut()
            .map_err(|()| invalid())?
            .push(place.revision());
        url.set_query(Some("blobs=true"));
        let response = self.get(&url, None, None).await?;
        if response.status() != StatusCode::OK || response.headers().contains_key(header::LINK) {
            return Err(invalid());
        }
        let bytes = follow::whole(response, 64 * 1024 * 1024)
            .await?
            .ok_or_else(|| {
                Failure::Fatal("Hub metadata exceeds 64 MiB. Choose a smaller repository.".into())
            })?;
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
            near: false,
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
