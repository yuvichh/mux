//! Images and artifacts in container registries.
//!
//! A registry names everything it holds by its SHA-256 digest: a tag names
//! a manifest, and the manifest names the rest. So the tag is asked for
//! once, and from there on every byte is one that was named beforehand.

mod login;
mod manifest;
#[cfg(test)]
mod tests;

use crate::follow::{self, Ask, allowed};
use crate::hub::below;
use crate::origin;
use login::Login;
use manifest::{Content, Files, KINDS, Manifest, Said, Sha, odd};
use model::artifact::{DEFAULT_CHUNK_SIZE, FileDigest};
use model::filter::Selection;
use model::hex;
use model::listing::pinned::{self, Named, Unpicked};
use model::location::Image;
use model::place::{Arrived, Capabilities, Description, Failure, Pending, Reader, Source};
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

/// The longest manifest a registry has to take, and so to give.
const LONGEST_MANIFEST: usize = 4 * 1024 * 1024;
/// The most manifests one name may lead to: many times what an image for
/// every platform there is has.
const MOST_MANIFESTS: usize = 1024;
/// How many manifests are asked for at a time.
const AT_ONCE: usize = 8;
/// The longest answer to a request for a token.
const LONGEST_TOKEN: usize = 1024 * 1024;

const ASTRAY: &str =
    "The registry sent the request to an address mux does not go to. Check the registry's name.";

/// An image or an artifact, pinned to the manifest its name led to.
#[derive(Debug)]
pub struct Pulled {
    registry: Arc<Registry>,
    description: Description,
    content: Vec<Option<Content>>,
    /// Whether the registry sends a part of a blob when asked for one.
    parts: bool,
}

struct Registry {
    client: Client,
    /// Where the repository is: `https://host/v2/name/`.
    base: Url,
    /// The registry's name, as a login is kept under it.
    name: String,
    repo: String,
    /// What the last request that was let in carried.
    auth: Mutex<Option<HeaderValue>>,
    /// Finds the login this machine has for a registry.
    login: fn(&str) -> Option<Login>,
}

// What is shown of it never holds what proves who is asking.
impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Registry({})", self.base)
    }
}

/// How a registry asks to be shown who is asking.
#[derive(Debug, PartialEq, Eq)]
enum Challenge {
    Basic,
    Bearer {
        realm: String,
        service: Option<String>,
        scope: Option<String>,
    },
}

#[derive(Deserialize)]
struct Token {
    token: Option<String>,
    access_token: Option<String>,
}

impl Challenge {
    /// Reads `Bearer realm="…",service="…",scope="…"`, or `Basic …`.
    fn read(text: &str) -> Option<Self> {
        let (kind, rest) = text.trim().split_once(' ').unwrap_or((text.trim(), ""));
        if kind.eq_ignore_ascii_case("basic") {
            return Some(Self::Basic);
        }
        if !kind.eq_ignore_ascii_case("bearer") {
            return None;
        }
        // A comma inside quotes is a part of what they hold.
        let mut quoted = false;
        let parts = rest.split(|c| {
            quoted ^= c == '"';
            c == ',' && !quoted
        });
        let said: BTreeMap<String, String> = parts
            .filter_map(|part| part.trim().split_once('='))
            .map(|(key, value)| (key.to_ascii_lowercase(), value.trim_matches('"').to_owned()))
            .collect();
        Some(Self::Bearer {
            realm: said.get("realm")?.clone(),
            service: said.get("service").cloned(),
            scope: said.get("scope").cloned(),
        })
    }
}

fn secret(text: &str) -> Option<HeaderValue> {
    let mut value = HeaderValue::from_str(text).ok()?;
    value.set_sensitive(true);
    Some(value)
}

fn sha256(bytes: &[u8]) -> Sha {
    let mut sha = [0; 32];
    sha.copy_from_slice(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref());
    sha
}

impl Registry {
    fn new(place: &Image, login: fn(&str) -> Option<Login>) -> Result<Self, Failure> {
        let host = match place.registry() {
            "docker.io" => "registry-1.docker.io",
            host => host,
        };
        // Like Docker, one on this machine is spoken to in the clear.
        let clear = Url::parse(&format!("http://{host}/v2/"));
        let clear = clear.ok().filter(allowed);
        let base = clear.map_or_else(|| Url::parse(&format!("https://{host}/v2/")), Ok);
        let base =
            base.map_err(|e| Failure::Fatal(format!("{host} is not the name of a registry: {e}")))?;
        Ok(Self {
            client: crate::client_with_redirects(
                &crate::Options::default(),
                reqwest::redirect::Policy::none(),
            )?,
            base: below(base, place.repo())?,
            name: place.registry().to_owned(),
            repo: place.repo().to_owned(),
            auth: Mutex::new(None),
            login,
        })
    }

    fn refused(&self) -> Failure {
        Failure::Fatal(format!(
            "{} does not let this machine read {}. Check the name, and log in with \
             `docker login {}` if it is private: mux uses the login that leaves.",
            self.name, self.repo, self.name
        ))
    }

    /// Asks for `path` in the repository, showing who is asking if the
    /// registry wants to know. What was shown may have run out since, and
    /// is then made again once.
    async fn get(
        &self,
        path: &str,
        kinds: Option<&'static str>,
        range: Option<(u64, u64)>,
    ) -> Result<Response, Failure> {
        let url = below(self.base.clone(), path)?;
        let mut auth = self.auth.lock().await.clone();
        for again in [true, false] {
            let mut headers = HeaderMap::new();
            if let Some(kinds) = kinds {
                headers.insert(header::ACCEPT, HeaderValue::from_static(kinds));
            }
            let ask = Ask {
                client: &self.client,
                url: &url,
                auth: auth.as_ref(),
                headers,
                range,
                elsewhere: kinds.is_none(),
                astray: ASTRAY,
            };
            let response = ask.send(|_| Ok(())).await?;
            match response.status() {
                StatusCode::OK | StatusCode::PARTIAL_CONTENT => return Ok(response),
                StatusCode::UNAUTHORIZED
                    if again && response.url().origin() == self.base.origin() =>
                {
                    let challenge = response.headers().get_all(header::WWW_AUTHENTICATE);
                    let mut challenge = challenge.iter().filter_map(|text| text.to_str().ok());
                    let challenge = challenge.find_map(Challenge::read);
                    let challenge = challenge.ok_or_else(|| self.refused())?;
                    auth = Some(self.let_in(challenge, auth).await?);
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(self.refused()),
                StatusCode::TOO_MANY_REQUESTS => {
                    return Err(Failure::Unreachable(format!(
                        "{} answers no more requests from here for a while. It allows more \
                         to a login: `docker login {}`.",
                        self.name, self.name
                    )));
                }
                status => return Err(origin::refused(status, &url)),
            }
        }
        Err(self.refused())
    }

    /// Finds what the registry will take. `stale` is what it did not. Many
    /// requests may find that out at one moment, and one of them asks.
    async fn let_in(
        &self,
        challenge: Challenge,
        stale: Option<HeaderValue>,
    ) -> Result<HeaderValue, Failure> {
        let mut auth = self.auth.lock().await;
        if let Some(newer) = auth.as_ref().filter(|now| Some(*now) != stale.as_ref()) {
            return Ok(newer.clone());
        }
        let (name, find) = (self.name.clone(), self.login);
        // It may read a file and ask a program.
        let login = tokio::task::spawn_blocking(move || find(&name)).await;
        let login = login.ok().flatten();
        let text = match challenge {
            Challenge::Basic => match login {
                Some(Login::Basic(login)) => format!("Basic {login}"),
                _ => return Err(self.refused()),
            },
            Challenge::Bearer {
                realm,
                service,
                scope,
            } => {
                let scope = scope.unwrap_or_else(|| format!("repository:{}:pull", self.repo));
                format!(
                    "Bearer {}",
                    self.token(&realm, service, &scope, login).await?
                )
            }
        };
        let shown = secret(&text).ok_or_else(|| self.refused())?;
        *auth = Some(shown.clone());
        Ok(shown)
    }

    /// Asks `realm`, which the registry named, for a token to read with.
    async fn token(
        &self,
        realm: &str,
        service: Option<String>,
        scope: &str,
        login: Option<Login>,
    ) -> Result<String, Failure> {
        let astray = || Failure::Fatal(ASTRAY.into());
        let mut url = Url::parse(realm).ok().filter(allowed).ok_or_else(astray)?;
        // A login is not sent in the clear on the word of a registry that
        // is not on this machine itself.
        if url.scheme() != self.base.scheme() && url.scheme() != "https" {
            return Err(astray());
        }
        let host = url.host_str().unwrap_or_default().to_owned();
        let mut asked = vec![("scope", scope.to_owned())];
        asked.extend(service.map(|service| ("service", service)));
        let request = if let Some(Login::Identity(refresh)) = &login {
            asked.push(("grant_type", "refresh_token".into()));
            asked.push(("client_id", "mux".into()));
            asked.push(("refresh_token", refresh.clone()));
            let mut form = url.clone();
            form.query_pairs_mut().clear().extend_pairs(&asked);
            self.client
                .post(url)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(form.query().unwrap_or_default().to_owned())
        } else {
            url.query_pairs_mut().extend_pairs(&asked);
            let request = self.client.get(url);
            match &login {
                Some(Login::Basic(login)) => {
                    let login = secret(&format!("Basic {login}")).ok_or_else(|| self.refused())?;
                    request.header(header::AUTHORIZATION, login)
                }
                _ => request,
            }
        };
        let answer = request.send().await.map_err(|e| {
            let e = e.without_url();
            Failure::Unreachable(format!("Cannot reach {host} for a token: {e}"))
        })?;
        match answer.status() {
            StatusCode::OK => {}
            status if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => {
                return Err(Failure::Unreachable(format!(
                    "{host} answered {status} to a request for a token."
                )));
            }
            _ => return Err(self.refused()),
        }
        let bytes = follow::whole(answer, LONGEST_TOKEN).await?;
        let token: Option<Token> = bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok());
        token
            .and_then(|token| token.token.or(token.access_token))
            .filter(|token| !token.is_empty())
            .ok_or_else(|| self.refused())
    }

    /// Asks for one manifest, by its digest if `named` is one, and checks
    /// that it is the one that was named.
    async fn manifest(
        &self,
        reference: &str,
        named: Option<Sha>,
        place: &Image,
    ) -> Result<Manifest, Failure> {
        let path = format!("manifests/{reference}");
        let response = self.get(&path, Some(KINDS), None).await?;
        let header = |name: &str| {
            let value = response.headers().get(name)?.to_str().ok()?;
            Some(value.to_owned())
        };
        let kind = header("content-type");
        // What the registry itself says of what it sent, if it says it.
        let said = header("docker-content-digest");
        let said = said.and_then(|text| hex::decode_32(text.strip_prefix("sha256:")?));
        let bytes = follow::whole(response, LONGEST_MANIFEST).await?;
        let bytes = bytes.ok_or_else(|| odd(place))?;
        let sha = sha256(&bytes);
        if named.or(said).is_some_and(|expected| expected != sha) {
            return Err(Failure::Corrupt(format!(
                "{} sent a manifest for {place} that does not have the digest it is named by.",
                self.name
            )));
        }
        Manifest::read(bytes, sha, kind.as_deref(), place)
    }

    /// Every manifest that `root` leads to, itself included.
    async fn all(
        self: &Arc<Self>,
        root: &Manifest,
        place: &Image,
    ) -> Result<BTreeMap<Sha, Manifest>, Failure> {
        let mut all = BTreeMap::new();
        let mut wanted = named_by(root, place)?;
        let mut asking = JoinSet::new();
        let mut asked = std::collections::BTreeSet::from([root.sha]);
        loop {
            while asking.len() < AT_ONCE {
                let Some(sha) = wanted.pop() else { break };
                if !asked.insert(sha) {
                    continue;
                }
                if asked.len() > MOST_MANIFESTS {
                    return Err(odd(place));
                }
                let (registry, place) = (self.clone(), place.clone());
                asking.spawn(async move {
                    let reference = format!("sha256:{}", hex::encode(&sha));
                    registry.manifest(&reference, Some(sha), &place).await
                });
            }
            let Some(found) = asking.join_next().await else {
                return Ok(all);
            };
            let found = found.map_err(|stopped| {
                Failure::Fatal(format!("reading {place} was cut short: {stopped}"))
            })??;
            wanted.extend(named_by(&found, place)?);
            all.insert(found.sha, found);
        }
    }
}

/// The manifests that `manifest` names.
fn named_by(manifest: &Manifest, place: &Image) -> Result<Vec<Sha>, Failure> {
    match &manifest.said {
        Said::Several(several) => several.iter().map(|one| one.sha(place)).collect(),
        Said::One { .. } => Ok(Vec::new()),
    }
}

impl Pulled {
    /// Resolves an `oci://` place. Only manifests are transferred until the
    /// first file is opened.
    ///
    /// # Errors
    ///
    /// Fails if the registry cannot be reached or refuses, if the image or
    /// the path in it is not there, and if a manifest is not the one that
    /// was named.
    pub async fn find(
        place: &Image,
        digest: Option<FileDigest>,
        selection: &mut Selection,
    ) -> Result<Self, Failure> {
        Self::at(Registry::new(place, login::find)?, place, digest, selection).await
    }

    async fn at(
        registry: Registry,
        place: &Image,
        digest: Option<FileDigest>,
        selection: &mut Selection,
    ) -> Result<Self, Failure> {
        let registry = Arc::new(registry);
        let named = place.digest();
        let mut root = registry.manifest(&place.reference(), named, place).await?;
        if let Some(platform) = place.platform() {
            let sha = root.for_platform(platform, place)?.sha(place)?;
            let reference = format!("sha256:{}", hex::encode(&sha));
            root = registry.manifest(&reference, Some(sha), place).await?;
        }
        let mut files = if let Some(files) = Files::of_an_artifact(&root, place)? {
            files
        } else {
            let mut all = registry.all(&root, place).await?;
            let layout_of = root.sha;
            all.insert(layout_of, root);
            let root = all.get(&layout_of).ok_or_else(|| odd(place))?;
            Files::of_a_layout(root, &all, place)?
        };
        let named = Named {
            path: place.path(),
            folder: place.folder(),
            name: place.name(),
        };
        let picked = pinned::pick(&files.listed, named, digest, selection);
        let description = picked.map_err(|why| match why {
            Unpicked::NotATree => Failure::Corrupt(format!(
                "{place} names its files in a way no folder could hold them."
            )),
            Unpicked::AFile => {
                Failure::Fatal(format!("{place} is a file. Remove the slash at its end."))
            }
            Unpicked::Absent => Failure::Absent(format!(
                "Nothing is at {place}. `mux ls` of it without the path says what is there."
            )),
            Unpicked::DigestOfAFolder => Failure::Fatal(
                "Give --hash for one file of an image, or name the image by its digest: \
                 `oci://registry/repository@sha256:…`."
                    .into(),
            ),
        })?;
        let content = description.entries.iter().map(|(entry, _)| {
            let parts = [place.path(), entry.path.as_str()];
            let parts = parts.into_iter().filter(|part| !part.is_empty());
            let path = parts.collect::<Vec<_>>().join("/");
            files.content.remove(&path)
        });
        let mut pulled = Self {
            content: content.collect(),
            registry,
            description,
            parts: true,
        };
        pulled.try_a_part().await?;
        Ok(pulled)
    }

    /// Finds out on the largest blob whether the registry sends a part of
    /// one. A blob of no more than one chunk is one request either way.
    async fn try_a_part(&mut self) -> Result<(), Failure> {
        let blobs = self.description.entries.iter().zip(&self.content);
        let blobs = blobs.filter_map(|((entry, _), content)| match content {
            Some(Content::Blob(sha)) => Some((entry.size(), *sha)),
            _ => None,
        });
        let Some((size, sha)) = blobs.max_by_key(|(size, _)| *size) else {
            return Ok(());
        };
        if size > u64::from(DEFAULT_CHUNK_SIZE) {
            let first = Some((0, 0));
            let answer = self.registry.get(&blob_path(&sha), None, first).await?;
            self.parts = answer.status() == StatusCode::PARTIAL_CONTENT;
        }
        Ok(())
    }
}

fn blob_path(sha: &Sha) -> String {
    format!("blobs/sha256:{}", hex::encode(sha))
}

impl Source for Pulled {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: self.parts,
            multiplexed: false,
            near: false,
        }
    }

    fn describe(&self) -> Pending<'_, Description> {
        Box::pin(std::future::ready(Ok(self.description.clone())))
    }

    fn open(&self, file: usize, offset: u64, len: u64) -> Pending<'_, Box<dyn Reader>> {
        Box::pin(async move {
            let absent = || Failure::Absent("The image holds no such part of a file.".into());
            let entry = self.description.entries.get(file);
            let (entry, _) = entry.ok_or_else(absent)?;
            let end = offset.checked_add(len);
            let end = end.filter(|&end| len > 0 && end <= entry.size());
            let end = end.ok_or_else(absent)?;
            let content = self.content.get(file).and_then(Option::as_ref);
            match content.ok_or_else(absent)? {
                Content::Here(bytes) => {
                    let part = usize::try_from(offset)
                        .ok()
                        .zip(usize::try_from(end).ok())
                        .and_then(|(from, to)| bytes.get(from..to));
                    let part = part.ok_or_else(absent)?.to_vec();
                    let reader: Box<dyn Reader> = Box::new(Held { part, at: 0 });
                    Ok(reader)
                }
                Content::Blob(sha) => {
                    let path = blob_path(sha);
                    let range = Some((offset, end - 1));
                    let response = self.registry.get(&path, None, range).await?;
                    let url = below(self.registry.base.clone(), &path)?;
                    origin::pinned_from(response, url, entry.size(), offset, end - 1).await
                }
            }
        })
    }
}

/// Bytes that are here already, read in order.
#[derive(Debug)]
struct Held {
    part: Vec<u8>,
    at: usize,
}

impl Reader for Held {
    fn read<'a>(&'a mut self, len: u32, arrived: &'a Arrived) -> Pending<'a, Vec<u8>> {
        let to = self.at.saturating_add(len as usize);
        let read = self.part.get(self.at..to).map(<[u8]>::to_vec);
        Box::pin(std::future::ready(match read {
            Some(read) => {
                self.at = to;
                arrived.add(read.len());
                Ok(read)
            }
            None => Err(Failure::Fatal(
                "a file was opened for fewer bytes than are read from it".into(),
            )),
        }))
    }
}
