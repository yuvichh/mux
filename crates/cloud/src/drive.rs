//! Drive writes use file IDs. Names are not unique, so every component of
//! a destination must resolve to at most one live item.

mod upload;
pub(crate) use upload::Upload;

use crate::reach::{DRIVE_REFUSED, Said};
use model::artifact::{FileDigest, Timestamp};
use model::place::Failure;
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const FOLDER: &str = "application/vnd.google-apps.folder";
const FIELDS: &str = "id,name,mimeType,size,modifiedTime,sha256Checksum,version";
const API: &str = "https://www.googleapis.com";

pub(crate) struct Drive {
    client: Client,
    base: String,
    credentials: Credentials,
    // Serialise creation, so concurrent files cannot create two parents.
    folders: Mutex<HashMap<String, String>>,
}

impl std::fmt::Debug for Drive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drive").finish_non_exhaustive()
    }
}

enum Credentials {
    Access(String),
    Refresh {
        token: String,
        id: String,
        secret: String,
        cached: Mutex<Option<(Instant, String)>>,
    },
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    files: Vec<Item>,
    next_page_token: Option<String>,
    #[serde(default)]
    incomplete_search: bool,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) name: String,
    mime_type: String,
    size: Option<String>,
    modified_time: Option<String>,
    sha256_checksum: Option<String>,
    pub(crate) version: Option<String>,
}

impl Item {
    pub(crate) fn folder(&self) -> bool {
        self.mime_type == FOLDER
    }

    pub(crate) fn is_google_doc(&self) -> bool {
        !self.folder() && self.mime_type.starts_with("application/vnd.google-apps.")
    }

    pub(crate) fn sha256(&self) -> Option<FileDigest> {
        let hex = self.sha256_checksum.as_deref()?;
        let bytes = model::hex::decode_32(hex)?;
        Some(FileDigest::Sha256(bytes))
    }

    pub(crate) fn size(&self) -> Result<u64, Failure> {
        if !self.mime_type.starts_with("application/vnd.google-apps.")
            && let Some(size) = self.size.as_ref().and_then(|s| s.parse().ok())
        {
            return Ok(size);
        }
        Err(Failure::Fatal(format!(
            "Drive item {:?} is not a binary file. Choose a different name or move the item before syncing.",
            self.name
        )))
    }

    pub(crate) fn modified(&self) -> Option<Timestamp> {
        self.modified_time
            .as_ref()?
            .parse()
            .ok()
            .map(crate::objects::time)
    }
}

fn disconnected(e: reqwest::Error) -> Failure {
    Failure::Unreachable(format!(
        "Drive request failed. Run the command again to resume. {}",
        e.without_url()
    ))
}

fn invalid() -> Failure {
    Failure::Corrupt("Drive returned incomplete metadata. Check access and try again.".into())
}

async fn decode<T: serde::de::DeserializeOwned>(response: Response) -> Result<T, Failure> {
    response.json().await.map_err(|_| invalid())
}

fn checked(response: Response) -> Result<Response, Failure> {
    let status = response.status();
    match status {
        s if s.is_success() => Ok(response),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Failure::Fatal(format!(
            "Drive refused access ({status}). Check that the token permits writing this folder. {DRIVE_REFUSED}"
        ))),
        s if s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS => {
            Err(Failure::Unreachable(format!(
                "Drive answered {status}. Run the command again to resume."
            )))
        }
        _ => Err(Failure::Fatal(format!(
            "Drive answered {status}. Check the path, permissions and space available."
        ))),
    }
}

fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\'', "\\'")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Drive {
    pub(crate) fn new(said: &Said<'_>) -> Result<Self, Failure> {
        let credentials = match (
            said("MUX_GDRIVE_REFRESH_TOKEN"),
            said("MUX_GDRIVE_CLIENT_ID"),
            said("MUX_GDRIVE_CLIENT_SECRET"),
        ) {
            (Some(token), Some(id), Some(secret)) => Credentials::Refresh {
                token,
                id,
                secret,
                cached: Mutex::default(),
            },
            _ => Credentials::Access(
                said("MUX_GDRIVE_ACCESS_TOKEN")
                    .ok_or_else(|| Failure::Fatal(DRIVE_REFUSED.into()))?,
            ),
        };
        // 308 acknowledges a chunk. Never forward a session or its contents.
        let client = web::client_with_redirects(
            &web::Options::default(),
            reqwest::redirect::Policy::none(),
        )?;
        Ok(Self {
            client,
            credentials,
            base: API.to_owned(),
            folders: Mutex::default(),
        })
    }

    async fn token(&self) -> Result<String, Failure> {
        match &self.credentials {
            Credentials::Access(token) => Ok(token.clone()),
            Credentials::Refresh {
                token,
                id,
                secret,
                cached,
            } => {
                let mut cached = cached.lock().await;
                if let Some((until, value)) = cached.as_ref()
                    && Instant::now() < *until
                {
                    return Ok(value.clone());
                }
                let response = self
                    .client
                    .post("https://oauth2.googleapis.com/token")
                    .form(&[
                        ("refresh_token", token.as_str()),
                        ("client_id", id),
                        ("client_secret", secret),
                        ("grant_type", "refresh_token"),
                    ])
                    .send()
                    .await
                    .map_err(disconnected)?;
                if !response.status().is_success() {
                    return Err(Failure::Fatal(format!(
                        "Drive token renewal failed. {DRIVE_REFUSED}"
                    )));
                }
                let fresh: Token = decode(response).await?;
                let ttl = Duration::from_secs(fresh.expires_in.clamp(60, 3600) - 60);
                *cached = Some((Instant::now() + ttl, fresh.access_token.clone()));
                Ok(fresh.access_token)
            }
        }
    }

    async fn request(&self, request: RequestBuilder) -> Result<Response, Failure> {
        request
            .bearer_auth(self.token().await?)
            .send()
            .await
            .map_err(disconnected)
    }

    fn files(&self) -> String {
        format!("{}/drive/v3/files", self.base)
    }

    pub(crate) async fn children(
        &self,
        parent: &str,
        name: Option<&str>,
    ) -> Result<Vec<Item>, Failure> {
        let mut q = format!("'{}' in parents and trashed = false", escaped(parent));
        if let Some(name) = name {
            q = format!("{q} and name = '{}'", escaped(name));
        }
        let fields = format!("nextPageToken,incompleteSearch,files({FIELDS})");
        let mut token = String::new();
        let mut seen = HashSet::new();
        let mut all = Vec::new();
        loop {
            let mut ask = self.client.get(self.files()).query(&[
                ("q", q.as_str()),
                ("fields", &fields),
                ("pageSize", "1000"),
            ]);
            if !token.is_empty() {
                ask = ask.query(&[("pageToken", &token)]);
            }
            let page: Page = decode(checked(self.request(ask).await?)?).await?;
            if page.incomplete_search {
                return Err(invalid());
            }
            for item in page.files {
                if !valid_id(&item.id) || name.is_some_and(|n| item.name != n) {
                    return Err(invalid());
                }
                all.push(item);
            }
            let Some(next) = page.next_page_token else {
                return Ok(all);
            };
            if next.is_empty() || !seen.insert(next.clone()) {
                return Err(invalid());
            }
            token = next;
        }
    }

    async fn child(&self, parent: &str, name: &str) -> Result<Option<Item>, Failure> {
        let mut found = self.children(parent, Some(name)).await?;
        if found.len() > 1 {
            return Err(Failure::Fatal(format!(
                "Drive has several items named {name:?} in this folder. Rename the duplicates and try again."
            )));
        }
        Ok(found.pop())
    }

    pub(crate) async fn directory(
        &self,
        path: &str,
        create: bool,
    ) -> Result<Option<String>, Failure> {
        let mut cache = self.folders.lock().await;
        let mut id = if let Some(root) = cache.get("") {
            root.clone()
        } else {
            // The real root ID also binds a saved upload to this account.
            #[derive(Deserialize)]
            struct Root {
                id: String,
            }
            let get = self.client.get(format!("{}/root?fields=id", self.files()));
            let root: Root = decode(checked(self.request(get).await?)?).await?;
            if !valid_id(&root.id) {
                return Err(invalid());
            }
            cache.insert(String::new(), root.id.clone());
            root.id
        };
        let mut prefix = String::new();
        for name in path.split('/').filter(|n| !n.is_empty()) {
            prefix = crate::join(&prefix, name);
            if let Some(found) = cache.get(&prefix) {
                id.clone_from(found);
                continue;
            }
            let folder = match self.child(&id, name).await? {
                Some(item) => item,
                None if !create => return Ok(None),
                None => {
                    let make = self
                        .client
                        .post(self.files())
                        .query(&[("fields", FIELDS)])
                        .json(&json!({"name":name,"parents":[id],"mimeType":FOLDER}));
                    decode(checked(self.request(make).await?)?).await?
                }
            };
            if !folder.folder() || !valid_id(&folder.id) || folder.name != name {
                return Err(Failure::Fatal(format!(
                    "gdrive://{prefix} must be a folder. Choose another path."
                )));
            }
            id = folder.id;
            cache.insert(prefix.clone(), id.clone());
        }
        Ok(Some(id))
    }

    pub(crate) async fn find(&self, path: &str) -> Result<Option<Item>, Failure> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let Some(parent) = self.directory(dir, false).await? else {
            return Ok(None);
        };
        self.child(&parent, name).await
    }
}

impl Drive {
    pub(crate) async fn backup(&self, id: &str, to: &str) -> Result<(), Failure> {
        let (dir, name) = to.rsplit_once('/').ok_or_else(invalid)?;
        let parent = self.directory(dir, true).await?.ok_or_else(invalid)?;
        let request = self
            .client
            .post(format!("{}/{id}/copy", self.files()))
            .json(&json!({"name":name,"parents":[parent]}));
        checked(self.request(request).await?)?;
        Ok(())
    }

    pub(crate) async fn remove(&self, id: &str, trash: bool) -> Result<(), Failure> {
        let url = format!("{}/{id}", self.files());
        let request = if trash {
            self.client.patch(url).json(&json!({"trashed":true}))
        } else {
            self.client.delete(url)
        };
        checked(self.request(request).await?)?;
        Ok(())
    }

    pub(crate) async fn metadata(&self, id: &str) -> Result<Item, Failure> {
        let request = self
            .client
            .get(format!("{}/{id}", self.files()))
            .query(&[("fields", FIELDS)]);
        let response = self.request(request).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(Failure::Changed(
                "Drive file disappeared during transfer. Check it and try again.".into(),
            ));
        }
        decode(checked(response)?).await
    }

    pub(crate) async fn download_range(
        &self,
        id: &str,
        offset: u64,
        len: u64,
    ) -> Result<Response, Failure> {
        let end = offset
            .checked_add(len)
            .and_then(|v| v.checked_sub(1))
            .ok_or_else(|| Failure::Fatal("Invalid Drive byte range.".into()))?;
        let request = self
            .client
            .get(format!("{}/{id}", self.files()))
            .query(&[("alt", "media")])
            .header(reqwest::header::RANGE, format!("bytes={offset}-{end}"));
        let response = checked(self.request(request).await?)?;
        Ok(response)
    }

    pub(crate) async fn read_range(
        &self,
        id: &str,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, Failure> {
        let mut response = self.download_range(id, offset, u64::from(len)).await?;
        let mut out = Vec::with_capacity(len as usize);
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| Failure::Unreachable(format!("Drive read failed: {}", e.without_url())))?
        {
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    pub(crate) async fn touch(&self, path: &str, at: Timestamp) -> Result<(), Failure> {
        let nanos = i32::try_from(at.nanos / 1_000_000 * 1_000_000).unwrap_or(0);
        let modified = opendal::raw::Timestamp::new(at.seconds, nanos)
            .map_err(|_| Failure::Fatal("Timestamp out of range for Google Drive.".into()))?
            .to_string();
        if let Some(item) = self.find(path).await? {
            if item.folder() {
                return Err(Failure::Fatal(format!(
                    "gdrive://{path} is a folder. Choose a file path."
                )));
            }
            let url = format!("{}/{}", self.files(), item.id);
            let request = self
                .client
                .patch(url)
                .json(&json!({"modifiedTime": modified}));
            checked(self.request(request).await?)?;
            return Ok(());
        }
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let parent = self.directory(dir, true).await?.ok_or_else(invalid)?;
        let request = self.client.post(self.files()).json(&json!({
            "name": name,
            "parents": [parent],
            "mimeType": "application/octet-stream",
            "modifiedTime": modified,
        }));
        checked(self.request(request).await?)?;
        Ok(())
    }

    pub(crate) async fn move_item(&self, from: &str, to: &str) -> Result<(), Failure> {
        let src = self
            .find(from)
            .await?
            .ok_or_else(|| Failure::Absent(format!("Nothing is at gdrive://{from}.")))?;
        if let Some(existing) = self.find(to).await? {
            if existing.id == src.id {
                return Ok(());
            }
            if existing.folder() || src.folder() {
                return Err(Failure::Fatal(format!(
                    "gdrive://{to} already exists and cannot be replaced by a folder move."
                )));
            }
            self.remove(&existing.id, false).await?;
        }
        let (old_dir, _) = from.rsplit_once('/').unwrap_or(("", from));
        let (new_dir, new_name) = to.rsplit_once('/').unwrap_or(("", to));
        let old_parent = self.directory(old_dir, false).await?.ok_or_else(invalid)?;
        let new_parent = self.directory(new_dir, true).await?.ok_or_else(invalid)?;
        let url = format!("{}/{}", self.files(), src.id);
        let mut request = self.client.patch(url).json(&json!({"name": new_name}));
        if old_parent != new_parent {
            request = request.query(&[
                ("addParents", new_parent.as_str()),
                ("removeParents", old_parent.as_str()),
            ]);
        }
        checked(self.request(request).await?)?;
        if src.folder() {
            self.folders.lock().await.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
