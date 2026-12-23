//! Drive writes use file IDs. Names are not unique, so every component of
//! a destination must resolve to at most one live item.

mod upload;
use crate::native::{self, Native, split};
use crate::oauth::{Credentials, Service};
use crate::reach::Said;
use crate::share::Shared;
use crate::upload::Upload;
use model::artifact::{FileDigest, Timestamp};
use model::place::{Arrived, Failure, Pending, Precision, Room};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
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

const REFUSED: &str = "Sign in with `mux login gdrive`. Or give a token that is still good in \
     MUX_GDRIVE_ACCESS_TOKEN, or a refresh token in MUX_GDRIVE_REFRESH_TOKEN with \
     MUX_GDRIVE_CLIENT_ID and MUX_GDRIVE_CLIENT_SECRET.";

const SERVICE: Service = Service {
    name: "Drive",
    scheme: "gdrive",
    prefix: "MUX_GDRIVE_",
    token: "https://oauth2.googleapis.com/token",
    refused: REFUSED,
    renewed: crate::login::renewed,
};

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
struct Item {
    id: String,
    name: String,
    mime_type: String,
    size: Option<String>,
    modified_time: Option<String>,
    sha256_checksum: Option<String>,
    version: Option<String>,
}

impl Item {
    fn folder(&self) -> bool {
        self.mime_type == FOLDER
    }

    fn sha256(&self) -> Option<FileDigest> {
        let hex = self.sha256_checksum.as_deref()?;
        let bytes = model::hex::decode_32(hex)?;
        Some(FileDigest::Sha256(bytes))
    }

    /// None for a folder, and for a document that lives only in Drive.
    fn size(&self) -> Option<u64> {
        if self.mime_type.starts_with("application/vnd.google-apps.") {
            return None;
        }
        self.size.as_ref()?.parse().ok()
    }

    fn modified(&self) -> Option<Timestamp> {
        self.modified_time
            .as_ref()?
            .parse()
            .ok()
            .map(crate::objects::time)
    }

    fn seen(self) -> native::Item {
        native::Item {
            folder: self.folder(),
            size: self.size(),
            modified: self.modified(),
            digest: self.sha256(),
            id: self.id,
            name: self.name,
            version: self.version,
        }
    }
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
            "Drive refused access ({status}). Check that the token permits writing this folder. {REFUSED}"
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
        let credentials = Credentials::of(SERVICE, said, true)?;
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

    async fn request(&self, request: RequestBuilder) -> Result<Response, Failure> {
        self.request_with(request, None).await
    }

    async fn request_with(
        &self,
        request: RequestBuilder,
        sent: Option<&Arc<Arrived>>,
    ) -> Result<Response, Failure> {
        let answer = self
            .credentials
            .send(&self.client, request, sent, SERVICE.name);
        answer.await
    }

    fn files(&self) -> String {
        format!("{}/drive/v3/files", self.base)
    }

    async fn listed(&self, parent: &str, name: Option<&str>) -> Result<Vec<Item>, Failure> {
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
        let mut found = self.listed(parent, Some(name)).await?;
        if found.len() > 1 {
            return Err(Failure::Fatal(format!(
                "Drive has several items named {name:?} in this folder. Rename the duplicates and try again."
            )));
        }
        Ok(found.pop())
    }

    async fn directory(&self, path: &str, create: bool) -> Result<Option<String>, Failure> {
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

    async fn find(&self, path: &str) -> Result<Option<Item>, Failure> {
        let (dir, name) = split(path);
        let Some(parent) = self.directory(dir, false).await? else {
            return Ok(None);
        };
        self.child(&parent, name).await
    }
}

impl Drive {
    async fn metadata(&self, id: &str) -> Result<Item, Failure> {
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

    async fn change(&self, id: &str, fields: &Value) -> Result<(), Failure> {
        let request = self.client.patch(format!("{}/{id}", self.files()));
        checked(self.request(request.json(fields)).await?)?;
        Ok(())
    }

    /// The folder that something will be in, which is there by then.
    async fn parent(&self, key: &str) -> Result<String, Failure> {
        let parent = self.directory(split(key).0, true).await?;
        parent.ok_or_else(invalid)
    }
}

/// A time as Drive keeps one, to the millisecond.
fn kept_time(at: Timestamp) -> Option<String> {
    let nanos = i32::try_from(at.nanos / 1_000_000 * 1_000_000).ok()?;
    let at = opendal::raw::Timestamp::new(at.seconds, nanos).ok()?;
    Some(at.to_string())
}

impl Native for Drive {
    fn scheme(&self) -> &'static str {
        "gdrive"
    }

    fn precision(&self) -> Precision {
        Precision::Milliseconds
    }

    fn account(&self) -> Pending<'_, String> {
        Box::pin(async move { self.directory("", false).await?.ok_or_else(invalid) })
    }

    fn room(&self) -> Pending<'_, Room> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct About {
            storage_quota: Quota,
        }
        // Numbers come as text. There is no limit for some accounts.
        #[derive(Deserialize)]
        struct Quota {
            limit: Option<String>,
            usage: Option<String>,
        }
        Box::pin(async move {
            let url = format!("{}/drive/v3/about?fields=storageQuota", self.base);
            let answer = checked(self.request(self.client.get(url)).await?)?;
            let About { storage_quota } = decode(answer).await?;
            let bytes = |said: Option<String>| said?.parse().ok();
            Ok(Room {
                total: bytes(storage_quota.limit),
                used: bytes(storage_quota.usage),
                free: None,
            })
        })
    }

    fn stat<'a>(&'a self, key: &'a str) -> Pending<'a, Option<native::Item>> {
        Box::pin(async move {
            if key.is_empty() {
                return Ok(Some(native::Item::top(self.account().await?)));
            }
            Ok(self.find(key).await?.map(Item::seen))
        })
    }

    fn children<'a>(
        &'a self,
        folder: &'a native::Item,
        _key: &'a str,
    ) -> Pending<'a, Vec<native::Item>> {
        Box::pin(async move {
            let items = self.listed(&folder.id, None).await?;
            Ok(items.into_iter().map(Item::seen).collect())
        })
    }

    fn mkdir<'a>(&'a self, key: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { self.directory(key, true).await.map(|_| ()) })
    }

    fn read<'a>(&'a self, item: &'a native::Item, range: Range<u64>) -> Pending<'a, Response> {
        Box::pin(async move {
            // The bytes that are read are of the version that was seen, or
            // those of two would be put together.
            let now = self.metadata(&item.id).await?.seen();
            if now.size != item.size || now.version != item.version {
                return Err(Failure::Changed(format!(
                    "{:?} has changed in Drive since the copy began",
                    item.name
                )));
            }
            let request = self
                .client
                .get(format!("{}/{}", self.files(), item.id))
                .query(&[("alt", "media")])
                .header(reqwest::header::RANGE, native::range_header(&range));
            checked(self.request(request).await?)
        })
    }

    fn put<'a>(&'a self, upload: Upload<'a>, old: Option<&'a native::Item>) -> Pending<'a, ()> {
        Box::pin(self.upload(upload, old))
    }

    fn set_time<'a>(&'a self, item: &'a native::Item, at: Timestamp) -> Pending<'a, ()> {
        Box::pin(async move {
            let modified = kept_time(at)
                .ok_or_else(|| Failure::Fatal("Timestamp out of range for Google Drive.".into()))?;
            self.change(&item.id, &json!({"modifiedTime": modified}))
                .await
        })
    }

    fn copy<'a>(&'a self, item: &'a native::Item, _from: &'a str, to: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            let parent = self.parent(to).await?;
            let request = self
                .client
                .post(format!("{}/{}/copy", self.files(), item.id))
                .json(&json!({"name": split(to).1, "parents": [parent]}));
            checked(self.request(request).await?)?;
            Ok(())
        })
    }

    fn rename<'a>(&'a self, item: &'a native::Item, from: &'a str, to: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            let (old_parent, new_parent) = (self.parent(from).await?, self.parent(to).await?);
            let url = format!("{}/{}", self.files(), item.id);
            let mut request = self.client.patch(url).json(&json!({"name": split(to).1}));
            if old_parent != new_parent {
                request = request.query(&[
                    ("addParents", new_parent.as_str()),
                    ("removeParents", old_parent.as_str()),
                ]);
            }
            checked(self.request(request).await?)?;
            if item.folder {
                self.folders.lock().await.clear();
            }
            Ok(())
        })
    }

    fn share<'a>(
        &'a self,
        item: &'a native::Item,
        key: &'a str,
        until: Option<&'a str>,
    ) -> Pending<'a, Shared> {
        // One is to fetch it, and the other to look at it: a folder and a
        // document of Google's own have only that.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Links {
            web_content_link: Option<String>,
            web_view_link: Option<String>,
        }
        Box::pin(async move {
            if until.is_some() {
                return Err(Failure::Fatal(format!(
                    "A link of Google Drive does not end by itself. Leave out `--expires`, and \
                     take it back with `mux link --remove gdrive://{key}`."
                )));
            }
            let url = format!("{}/{}", self.files(), item.id);
            let anyone = json!({"role": "reader", "type": "anyone"});
            let request = self.client.post(format!("{url}/permissions?fields=id"));
            checked(self.request(request.json(&anyone)).await?)?;
            let request = format!("{url}?fields=webContentLink,webViewLink");
            let answer = checked(self.request(self.client.get(request)).await?)?;
            let links: Links = decode(answer).await?;
            let url = links.web_content_link.or(links.web_view_link);
            Ok(Shared {
                url: url.ok_or_else(invalid)?,
                until: None,
            })
        })
    }

    fn unshare<'a>(&'a self, item: &'a native::Item, _key: &'a str) -> Pending<'a, bool> {
        #[derive(Deserialize)]
        struct Listed {
            permissions: Vec<Permission>,
        }
        #[derive(Deserialize)]
        struct Permission {
            id: String,
            #[serde(rename = "type")]
            to: String,
        }
        Box::pin(async move {
            let all = format!("{}/{}/permissions", self.files(), item.id);
            // There are at most a few, and a page of 100 has the one for
            // anyone.
            let request = format!("{all}?fields=permissions(id,type)&pageSize=100");
            let answer = checked(self.request(self.client.get(request)).await?)?;
            let Listed { permissions } = decode(answer).await?;
            let mut any = false;
            for one in permissions.iter().filter(|one| one.to == "anyone") {
                if !valid_id(&one.id) {
                    return Err(invalid());
                }
                let request = self.client.delete(format!("{all}/{}", one.id));
                checked(self.request(request).await?)?;
                any = true;
            }
            Ok(any)
        })
    }

    fn delete<'a>(&'a self, item: &'a native::Item, _key: &'a str, keep: bool) -> Pending<'a, ()> {
        Box::pin(async move {
            if keep {
                return self.change(&item.id, &json!({"trashed": true})).await;
            }
            let url = format!("{}/{}", self.files(), item.id);
            checked(self.request(self.client.delete(url)).await?)?;
            if item.folder {
                self.folders.lock().await.clear();
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
