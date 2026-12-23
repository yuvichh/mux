//! OneDrive, by Microsoft Graph.
//!
//! What is in a drive is named by its path, as `root:/a/b:`, or by its id.
//! A file has an entity tag. A download is answered with an address that is
//! a key by itself, and so is an upload, so neither is shown the token.

use crate::native::{
    Item, Native, needs_folder, part_of, range_header, refused, split, written_time,
};
use crate::oauth::{Credentials, Service};
use crate::reach::Said;
use crate::share::Shared;
use crate::upload::{Upload, remember};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use model::artifact::{DigestKind, FileDigest, Timestamp};
use model::place::{Failure, Pending, Precision, Room};
use opendal::raw::percent_encode_path;
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

const REFUSED: &str = "Sign in with `mux login onedrive`. Or give a token that is \
     still good in MUX_ONEDRIVE_ACCESS_TOKEN, or a refresh token in MUX_ONEDRIVE_REFRESH_TOKEN \
     with MUX_ONEDRIVE_CLIENT_ID.";

const SERVICE: Service = Service {
    name: "OneDrive",
    scheme: "onedrive",
    prefix: "MUX_ONEDRIVE_",
    token: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
    refused: REFUSED,
    renewed: crate::login::renewed,
};

/// How much is sent at a time: 32 times the 320 KiB that every part but
/// the last has to be a multiple of.
const PIECE: usize = 32 * 320 * 1024;

/// How often a copy is asked about, and how long it may take.
const ASK_EVERY: Duration = Duration::from_millis(500);
const LONGEST_COPY: u32 = 1200;

const CONFLICT: &str = "@microsoft.graph.conflictBehavior";

pub(crate) struct OneDrive {
    client: Client,
    credentials: Credentials,
    base: String,
}

impl std::fmt::Debug for OneDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OneDrive").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    name: String,
    size: Option<u64>,
    e_tag: Option<String>,
    file: Option<File>,
    folder: Option<Value>,
    /// Something that is a folder and is shown as one thing, as a notebook.
    package: Option<Value>,
    file_system_info: Option<Times>,
    #[serde(rename = "@microsoft.graph.downloadUrl")]
    download: Option<String>,
}

#[derive(Deserialize)]
struct File {
    hashes: Option<Hashes>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hashes {
    quick_xor_hash: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Times {
    last_modified_date_time: Option<String>,
}

#[derive(Deserialize)]
struct Page {
    value: Vec<Entry>,
    #[serde(rename = "@odata.nextLink")]
    next: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    upload_url: Option<String>,
    #[serde(default)]
    next_expected_ranges: Vec<String>,
}

fn invalid() -> Failure {
    Failure::Corrupt("OneDrive answered with something mux cannot read. Try again.".into())
}

impl Entry {
    /// `OneDrive` may say nothing of it for a moment after a file was
    /// written. It never says a wrong one of the right bytes.
    fn digest(&self) -> Option<FileDigest> {
        let hash = self
            .file
            .as_ref()?
            .hashes
            .as_ref()?
            .quick_xor_hash
            .as_ref()?;
        FileDigest::of(DigestKind::QuickXor, &STANDARD.decode(hash).ok()?)
    }

    fn item(self) -> Result<Item, Failure> {
        let folder = self.folder.is_some() && self.package.is_none();
        let digest = self.digest();
        let size = self.size.filter(|_| self.file.is_some());
        if self.file.is_some() && size.is_none() {
            return Err(invalid());
        }
        let at = self
            .file_system_info
            .and_then(|t| t.last_modified_date_time);
        let at = at.and_then(|at| at.parse().ok()).map(crate::objects::time);
        Ok(Item {
            id: self.id,
            name: self.name,
            size,
            folder,
            modified: at.filter(|_| !folder),
            version: self.e_tag,
            digest,
        })
    }
}

/// Where the part that is asked for next begins, of `12345-` or `0-99`.
fn next_of(session: &Session) -> Option<u64> {
    let first = session.next_expected_ranges.first()?;
    first.split('-').next()?.parse().ok()
}

fn lost(why: &dyn std::error::Error) -> Failure {
    Failure::Unreachable(format!(
        "OneDrive request failed. Run the command again to resume. {why}"
    ))
}

impl OneDrive {
    pub(crate) fn new(said: &Said<'_>) -> Result<Self, Failure> {
        Ok(Self {
            client: web::client_with_redirects(
                &web::Options::default(),
                reqwest::redirect::Policy::none(),
            )?,
            credentials: Credentials::of(SERVICE, said, false)?,
            base: "https://graph.microsoft.com/v1.0".into(),
        })
    }

    /// The address of what is at `key`, and of `more` of it, as `children`.
    fn at(&self, key: &str, more: &str) -> String {
        let root = format!("{}/me/drive/root", self.base);
        match (key.is_empty(), more.is_empty()) {
            (true, true) => root,
            (true, false) => format!("{root}/{more}"),
            (false, true) => format!("{root}:/{}", percent_encode_path(key)),
            (false, false) => format!("{root}:/{}:/{more}", percent_encode_path(key)),
        }
    }

    fn of_id(&self, id: &str) -> Result<String, Failure> {
        // It goes into an address, and these are all an id is made of.
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'!' | b'.' | b'-' | b'_');
        if id.is_empty() || !id.bytes().all(plain) {
            return Err(invalid());
        }
        Ok(format!("{}/me/drive/items/{id}", self.base))
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response, Failure> {
        let sent = self
            .credentials
            .send(&self.client, request, None, SERVICE.name);
        sent.await
    }

    /// The answer if it is a success, and what it means otherwise.
    fn done(response: Response, place: &str) -> Result<Response, Failure> {
        match response.status() {
            status if status.is_success() => Ok(response),
            StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT | StatusCode::NOT_FOUND => {
                Err(Failure::Changed(format!(
                    "{place} changed, or something else is there now. Look at it and run the \
                     command again."
                )))
            }
            StatusCode::INSUFFICIENT_STORAGE => Err(Failure::Fatal(format!(
                "OneDrive has no room left for {place}."
            ))),
            status => Err(refused(status, place, SERVICE.name, REFUSED)),
        }
    }

    async fn whole(&self) -> Result<Whole, Failure> {
        let request = self.client.get(format!("{}/me/drive", self.base));
        let answer = Self::done(self.send(request).await?, "onedrive://")?;
        answer.json().await.map_err(|_| invalid())
    }

    /// Sends to an address OneDrive gave, which is a key by itself: with no
    /// token, and with the address in no message.
    async fn send_to_key(&self, request: RequestBuilder) -> Result<Response, Failure> {
        request.send().await.map_err(|e| lost(&e.without_url()))
    }

    fn info(modified: Option<Timestamp>) -> Option<Value> {
        let at = modified.and_then(written_time)?;
        Some(json!({"lastModifiedDateTime": at}))
    }

    /// An address to send a file to, noted for a later run, and how much
    /// was sent to it already.
    async fn session(
        &self,
        upload: &Upload<'_>,
        old: Option<&Item>,
        note: &Path,
    ) -> Result<(Url, u64), Failure> {
        let key = |text: &str| Url::parse(text).ok().filter(web_key);
        if let Some(url) = std::fs::read_to_string(note)
            .ok()
            .and_then(|text| key(&text))
        {
            let asked = self.send_to_key(self.client.get(url.clone())).await?;
            if asked.status().is_success() {
                let session: Session = asked.json().await.map_err(|_| invalid())?;
                if let Some(at) = next_of(&session).filter(|&at| at < upload.size) {
                    return Ok((url, at));
                }
            }
        }
        let behaviour = if old.is_some() { "replace" } else { "fail" };
        let mut item = json!({ CONFLICT: behaviour });
        if let Some(info) = Self::info(upload.modified) {
            item["fileSystemInfo"] = info;
        }
        let request = self
            .client
            .post(self.at(upload.key, "createUploadSession"))
            .json(&json!({"item": item}));
        let request = if_still(request, old.and_then(|old| old.version.as_ref()));
        let begun = Self::done(self.send(request).await?, upload.place)?;
        let begun: Session = begun.json().await.map_err(|_| invalid())?;
        let url = begun
            .upload_url
            .as_deref()
            .and_then(key)
            .ok_or_else(invalid)?;
        remember(note, url.as_str())?;
        Ok((url, 0))
    }

    async fn in_parts(&self, upload: &Upload<'_>, url: &Url, from: u64) -> Result<Entry, Failure> {
        let mut at = from;
        upload.progress.add(usize::try_from(at).unwrap_or(0));
        loop {
            let piece = upload.piece(at, PIECE).await?;
            let end = at + piece.len() as u64;
            let request = self
                .client
                .put(url.clone())
                .header(
                    header::CONTENT_RANGE,
                    format!("bytes {at}-{}/{}", end - 1, upload.size),
                )
                .body(piece);
            let sending = self.credentials.sender.send(request, Some(upload.progress));
            let answer = sending.await.map_err(|e| lost(&e))?;
            if answer.status() != StatusCode::ACCEPTED {
                let answer = Self::done(answer, upload.place)?;
                return answer.json().await.map_err(|_| invalid());
            }
            let session: Session = answer.json().await.map_err(|_| invalid())?;
            let next = next_of(&session).filter(|&next| next > at && next <= end);
            let next = next.ok_or_else(|| {
                Failure::Unreachable(
                    "OneDrive did not take the bytes it was sent. Run the command again to \
                     resume."
                        .into(),
                )
            })?;
            upload.progress.add(usize::try_from(next - at).unwrap_or(0));
            at = next;
        }
    }

    /// Makes the folder `key` in one that is there.
    async fn create(&self, key: &str) -> Result<(), Failure> {
        let (dir, name) = split(key);
        let body = json!({"name": name, "folder": {}, CONFLICT: "fail"});
        let request = self.client.post(self.at(dir, "children")).json(&body);
        let answer = self.send(request).await?;
        // Made by another upload at the same moment.
        if answer.status() == StatusCode::CONFLICT
            && self.stat(key).await?.is_some_and(|there| there.folder)
        {
            return Ok(());
        }
        Self::done(answer, &format!("onedrive://{key}")).map(|_| ())
    }

    /// Where a file goes that is copied or moved to `to`: the folder it
    /// will be in, and its name there.
    async fn into(&self, to: &str) -> Result<Value, Failure> {
        let (dir, name) = split(to);
        let parent = self.stat(dir).await?.ok_or_else(invalid)?;
        Ok(json!({"parentReference": {"id": parent.id}, "name": name}))
    }
}

/// Asks for something to be done only to the version of a file that was
/// seen.
fn if_still(request: RequestBuilder, version: Option<&String>) -> RequestBuilder {
    match version {
        Some(version) => request.header(header::IF_MATCH, version),
        None => request,
    }
}

/// Whether an address is one to send a file to: over TLS, or on this
/// machine.
fn web_key(url: &Url) -> bool {
    url.scheme() == "https" || matches!(url.host_str(), Some("127.0.0.1"))
}

/// Whom something in the drive is open to, and how.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Permission {
    id: String,
    /// If it is open to whoever has an address.
    link: Option<Link>,
    expiration_date_time: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    scope: Option<String>,
    web_url: Option<String>,
}

/// What `OneDrive` says of the drive itself.
#[derive(Deserialize)]
struct Whole {
    id: String,
    quota: Option<Quota>,
}

#[derive(Deserialize)]
struct Quota {
    total: Option<u64>,
    used: Option<u64>,
    remaining: Option<u64>,
}

impl Native for OneDrive {
    fn scheme(&self) -> &'static str {
        "onedrive"
    }

    fn precision(&self) -> Precision {
        Precision::Seconds
    }

    fn account(&self) -> Pending<'_, String> {
        Box::pin(async move { Ok(self.whole().await?.id) })
    }

    fn room(&self) -> Pending<'_, Room> {
        Box::pin(async move {
            let Some(quota) = self.whole().await?.quota else {
                return Ok(Room::default());
            };
            Ok(Room {
                // Some drives have no limit, and say so with a zero.
                total: quota.total.filter(|&total| total > 0),
                used: quota.used,
                free: quota.remaining.filter(|_| quota.total != Some(0)),
            })
        })
    }

    fn stat<'a>(&'a self, key: &'a str) -> Pending<'a, Option<Item>> {
        Box::pin(async move {
            let answer = self.send(self.client.get(self.at(key, ""))).await?;
            if answer.status() == StatusCode::NOT_FOUND && !key.is_empty() {
                return Ok(None);
            }
            let answer = Self::done(answer, &format!("onedrive://{key}"))?;
            let entry: Entry = answer.json().await.map_err(|_| invalid())?;
            Ok(Some(entry.item()?))
        })
    }

    fn children<'a>(&'a self, folder: &'a Item, key: &'a str) -> Pending<'a, Vec<Item>> {
        Box::pin(async move {
            let mut url = format!("{}/children?$top=999", self.of_id(&folder.id)?);
            let mut items = Vec::new();
            loop {
                let answer = self.send(self.client.get(&url)).await?;
                let answer = Self::done(answer, &format!("onedrive://{key}"))?;
                let page: Page = answer.json().await.map_err(|_| invalid())?;
                for entry in page.value {
                    items.push(entry.item()?);
                }
                let Some(next) = page.next else {
                    return Ok(items);
                };
                // The token goes with it, and so only to where it belongs.
                if !next.starts_with(&format!("{}/", self.base)) || next == url {
                    return Err(invalid());
                }
                url = next;
            }
        })
    }

    fn mkdir<'a>(&'a self, key: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            let (mut missing, mut at) = (Vec::new(), key);
            while !at.is_empty() && needs_folder(self.scheme(), at, self.stat(at).await?.as_ref())?
            {
                missing.push(at);
                at = split(at).0;
            }
            for key in missing.into_iter().rev() {
                self.create(key).await?;
            }
            Ok(())
        })
    }

    fn read<'a>(&'a self, item: &'a Item, range: Range<u64>) -> Pending<'a, Response> {
        Box::pin(async move {
            // One answer says which version it is and where its bytes are.
            let answer = self.send(self.client.get(self.of_id(&item.id)?)).await?;
            let answer = Self::done(answer, &item.name)?;
            let now: Entry = answer.json().await.map_err(|_| invalid())?;
            let url = now.download.as_deref().and_then(|url| Url::parse(url).ok());
            let url = url.filter(web_key).ok_or_else(invalid)?;
            if now.item()?.version != item.version {
                return Err(Failure::Changed(format!(
                    "{:?} has changed in OneDrive since the copy began",
                    item.name
                )));
            }
            let request = self
                .client
                .get(url)
                .header(header::RANGE, range_header(&range));
            let answer = self.send_to_key(request).await?;
            let answer = Self::done(answer, &item.name)?;
            part_of(answer, item.size.unwrap_or(0), &range, SERVICE.name)
        })
    }

    fn put<'a>(&'a self, upload: Upload<'a>, old: Option<&'a Item>) -> Pending<'a, ()> {
        Box::pin(async move {
            let digest = upload.digest(DigestKind::QuickXor).await?;
            let written = if upload.size == 0 {
                // An upload in parts has at least one byte.
                let behaviour = if old.is_some() { "replace" } else { "fail" };
                let url = self.at(upload.key, "content");
                let request = self
                    .client
                    .put(format!("{url}?{CONFLICT}={behaviour}"))
                    .header(header::CONTENT_LENGTH, 0);
                let request = if_still(request, old.and_then(|old| old.version.as_ref()));
                let sent = Self::done(self.send(request).await?, upload.place)?;
                let sent: Entry = sent.json().await.map_err(|_| invalid())?;
                if let Some(at) = upload.modified {
                    self.time_of(&sent.id, at, upload.place).await?;
                }
                sent
            } else {
                let to = old.map(|old| (&old.id, &old.version));
                let at = upload.modified.map(|at| at.seconds);
                let note =
                    upload.note("onedrive", &json!([upload.key, to, digest.to_string(), at]));
                let (url, from) = self.session(&upload, old, &note).await?;
                let written = self.in_parts(&upload, &url, from).await;
                // What is refused for good is not tried again on the same
                // address.
                if !matches!(written, Err(Failure::Unreachable(_))) {
                    let _ = std::fs::remove_file(&note);
                }
                written?
            };
            let other = written.digest().is_some_and(|said| said != digest);
            if written.size != Some(upload.size) || other {
                return Err(Failure::Corrupt(format!(
                    "OneDrive did not confirm the size and the hash of {}. Look at the file there \
                     before trying again.",
                    upload.place
                )));
            }
            Ok(())
        })
    }

    fn set_time<'a>(&'a self, item: &'a Item, at: Timestamp) -> Pending<'a, ()> {
        Box::pin(self.time_of(&item.id, at, &item.name))
    }

    fn copy<'a>(&'a self, item: &'a Item, _from: &'a str, to: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            let place = format!("onedrive://{to}");
            let into = self.into(to).await?;
            let url = format!("{}/copy", self.of_id(&item.id)?);
            let begun = self.send(self.client.post(url).json(&into)).await?;
            let begun = Self::done(begun, &place)?;
            let asked_at = begun.headers().get(header::LOCATION);
            let asked_at = asked_at.and_then(|url| Url::parse(url.to_str().ok()?).ok());
            let asked_at = asked_at.filter(web_key).ok_or_else(invalid)?;
            // It is done after the answer, and asked about until it is.
            for _ in 0..LONGEST_COPY {
                #[derive(Deserialize)]
                struct State {
                    status: Option<String>,
                }
                let answer = self.send_to_key(self.client.get(asked_at.clone())).await?;
                // Sent on to the copy itself, once it is there.
                if answer.status() == StatusCode::SEE_OTHER {
                    return Ok(());
                }
                let state: State = answer.json().await.map_err(|_| invalid())?;
                match state.status.as_deref() {
                    Some("completed") => return Ok(()),
                    Some("failed" | "deleteFailed") => {
                        return Err(Failure::Fatal(format!(
                            "OneDrive could not copy to {place}."
                        )));
                    }
                    _ => tokio::time::sleep(ASK_EVERY).await,
                }
            }
            Err(Failure::Unreachable(format!(
                "OneDrive is still copying to {place}. Run the command again later."
            )))
        })
    }

    fn rename<'a>(&'a self, item: &'a Item, _from: &'a str, to: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            let into = self.into(to).await?;
            let url = format!("{}?{CONFLICT}=fail", self.of_id(&item.id)?);
            let answer = self.send(self.client.patch(url).json(&into)).await?;
            Self::done(answer, &format!("onedrive://{to}")).map(|_| ())
        })
    }

    fn share<'a>(
        &'a self,
        item: &'a Item,
        key: &'a str,
        until: Option<&'a str>,
    ) -> Pending<'a, Shared> {
        Box::pin(async move {
            let mut wanted = json!({"type": "view", "scope": "anonymous"});
            if let Some(until) = until {
                wanted["expirationDateTime"] = until.into();
            }
            let request = self
                .client
                .post(format!("{}/createLink", self.of_id(&item.id)?));
            let answer = self.send(request.json(&wanted)).await?;
            let answer = Self::done(answer, &format!("onedrive://{key}"))?;
            let made: Permission = answer.json().await.map_err(|_| invalid())?;
            let url = made.link.and_then(|link| link.web_url);
            Ok(Shared {
                url: url.ok_or_else(invalid)?,
                until: made.expiration_date_time,
            })
        })
    }

    fn unshare<'a>(&'a self, item: &'a Item, key: &'a str) -> Pending<'a, bool> {
        #[derive(Deserialize)]
        struct Listed {
            value: Vec<Permission>,
        }
        Box::pin(async move {
            let place = format!("onedrive://{key}");
            let all = format!("{}/permissions", self.of_id(&item.id)?);
            let answer = Self::done(self.send(self.client.get(&all)).await?, &place)?;
            let listed: Listed = answer.json().await.map_err(|_| invalid())?;
            let open = |one: &Permission| {
                let scope = one.link.as_ref().and_then(|link| link.scope.as_deref());
                scope == Some("anonymous")
            };
            let mut any = false;
            for one in listed.value.iter().filter(|one| open(one)) {
                let url = format!("{all}/{}", percent_encode_path(&one.id));
                Self::done(self.send(self.client.delete(url)).await?, &place)?;
                any = true;
            }
            Ok(any)
        })
    }

    fn delete<'a>(&'a self, item: &'a Item, key: &'a str, _keep: bool) -> Pending<'a, ()> {
        Box::pin(async move {
            let request = self.client.delete(self.of_id(&item.id)?);
            // What is in a folder changes the tag of the folder.
            let version = item.version.as_ref().filter(|_| !item.folder);
            let request = if_still(request, version);
            let answer = self.send(request).await?;
            Self::done(answer, &format!("onedrive://{key}")).map(|_| ())
        })
    }
}

impl OneDrive {
    async fn time_of(&self, id: &str, at: Timestamp, place: &str) -> Result<(), Failure> {
        let info = Self::info(Some(at)).ok_or_else(|| {
            Failure::Fatal(format!("The time of {place} is not one OneDrive can keep."))
        })?;
        let request = self.client.patch(self.of_id(id)?);
        let answer = self
            .send(request.json(&json!({"fileSystemInfo": info})))
            .await?;
        Self::done(answer, place).map(|_| ())
    }
}

#[cfg(test)]
pub(crate) mod tests;
