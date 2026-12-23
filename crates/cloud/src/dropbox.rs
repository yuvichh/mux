//! Dropbox, by version 2 of its HTTP API.
//!
//! Every request is a `POST` with JSON. What is refused comes back as 409
//! with a word for why. A file has a revision, and a file is read, replaced
//! and removed by it.

use crate::native::{
    Item, Native, needs_folder, no_folder, part_of, range_header, refused, written_time,
};
use crate::oauth::{Credentials, Service};
use crate::reach::Said;
use crate::share::Shared;
use crate::stored::PART;
use crate::upload::{Upload, remember};
use model::artifact::{DigestKind, FileDigest, Timestamp};
use model::place::{Arrived, Failure, Pending, Precision, Room};
use reqwest::{Client, RequestBuilder, Response, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fmt::Write;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

const REFUSED: &str = "Sign in with `mux login dropbox`. Or give a token that is still \
     good in MUX_DROPBOX_ACCESS_TOKEN, or a refresh token in MUX_DROPBOX_REFRESH_TOKEN with \
     MUX_DROPBOX_CLIENT_ID.";

const SERVICE: Service = Service {
    name: "Dropbox",
    scheme: "dropbox",
    prefix: "MUX_DROPBOX_",
    token: "https://api.dropboxapi.com/oauth2/token",
    refused: REFUSED,
    renewed: crate::login::renewed,
};

pub(crate) struct Dropbox {
    client: Client,
    credentials: Credentials,
    api: String,
    content: String,
}

impl std::fmt::Debug for Dropbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dropbox").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = ".tag")]
    kind: Option<String>,
    name: String,
    id: Option<String>,
    rev: Option<String>,
    size: Option<u64>,
    client_modified: Option<String>,
    content_hash: Option<String>,
    #[serde(default = "yes")]
    is_downloadable: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct Page {
    entries: Vec<Entry>,
    cursor: String,
    has_more: bool,
}

#[derive(Deserialize)]
struct Session {
    session_id: String,
}

fn invalid() -> Failure {
    Failure::Corrupt("Dropbox answered with something mux cannot read. Try again.".into())
}

/// A request that Dropbox read and did not do, and why.
#[derive(Debug, Deserialize)]
struct No {
    error_summary: String,
    #[serde(default)]
    error: Value,
}

impl No {
    fn is(&self, what: &str) -> bool {
        self.error_summary.contains(what)
    }
}

impl Entry {
    fn digest(&self) -> Option<FileDigest> {
        let hash = model::hex::decode(self.content_hash.as_ref()?)?;
        FileDigest::of(DigestKind::Dropbox, &hash)
    }

    fn item(self) -> Result<Item, Failure> {
        let folder = self.kind.as_deref() == Some("folder");
        let file = matches!(self.kind.as_deref(), Some("file") | None);
        if !folder && !file {
            return Err(invalid());
        }
        let bytes = file && self.is_downloadable;
        if bytes && (self.size.is_none() || self.rev.is_none()) {
            return Err(invalid());
        }
        let modified = self.client_modified.as_ref();
        let modified = modified.and_then(|at| at.parse().ok());
        let digest = self.digest();
        Ok(Item {
            id: self.id.unwrap_or_default(),
            name: self.name,
            size: self.size.filter(|_| bytes),
            folder,
            modified: modified.map(crate::objects::time),
            version: self.rev,
            digest,
        })
    }
}

/// A link to a file or a folder.
#[derive(Deserialize)]
struct Link {
    url: String,
    expires: Option<String>,
}

/// A path as Dropbox writes it: with a `/` before it, and none for the top.
fn path(key: &str) -> String {
    if key.is_empty() {
        String::new()
    } else {
        format!("/{key}")
    }
}

/// JSON for a header, which holds plain letters only.
fn plain(value: &Value) -> String {
    let mut text = String::new();
    for c in value.to_string().chars() {
        if c.is_ascii() && c != '\u{7f}' {
            text.push(c);
        } else {
            let mut units = [0; 2];
            for unit in c.encode_utf16(&mut units) {
                let _ = write!(text, "\\u{unit:04x}");
            }
        }
    }
    text
}

impl Dropbox {
    pub(crate) fn new(said: &Said<'_>) -> Result<Self, Failure> {
        Ok(Self {
            client: web::client_with_redirects(
                &web::Options::default(),
                reqwest::redirect::Policy::none(),
            )?,
            credentials: Credentials::of(SERVICE, said, false)?,
            api: "https://api.dropboxapi.com/2".into(),
            content: "https://content.dropboxapi.com/2".into(),
        })
    }

    /// Sends a request about `place`. What Dropbox read and did not do is
    /// for the caller to say what it means.
    async fn send(
        &self,
        request: RequestBuilder,
        sent: Option<&Arc<Arrived>>,
        place: &str,
    ) -> Result<Result<Response, No>, Failure> {
        let answer = self
            .credentials
            .send(&self.client, request, sent, SERVICE.name);
        let response = answer.await?;
        match response.status() {
            status if status.is_success() => Ok(Ok(response)),
            StatusCode::CONFLICT => Ok(Err(response.json().await.map_err(|_| invalid())?)),
            status => Err(refused(status, place, SERVICE.name, REFUSED)),
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        what: &str,
        args: &Value,
        key: &str,
    ) -> Result<Result<T, No>, Failure> {
        let request = self.client.post(format!("{}/{what}", self.api)).json(args);
        match self
            .send(request, None, &format!("dropbox://{key}"))
            .await?
        {
            Ok(response) => Ok(Ok(response.json().await.map_err(|_| invalid())?)),
            Err(no) => Ok(Err(no)),
        }
    }

    /// What a no to something that was found means: it changed since, or
    /// there is no room, or the word Dropbox has for it.
    fn failed(no: &No, key: &str) -> Failure {
        if no.is("conflict") || no.is("not_found") {
            return Failure::Changed(format!(
                "dropbox://{key} changed, or something else is there now. Look at it and run the \
                 command again."
            ));
        }
        if no.is("settings_error") {
            return Failure::Fatal(format!(
                "Dropbox does not give dropbox://{key} such a link. Links that end by themselves \
                 come with a paid plan: leave out `--expires`, and take the link back with \
                 `mux link --remove dropbox://{key}`."
            ));
        }
        let why: String = no.error_summary.chars().take(120).collect();
        Failure::Fatal(format!("Dropbox did not do it for dropbox://{key}: {why}"))
    }

    fn upload_request(&self, what: &str, args: &Value, bytes: Vec<u8>) -> RequestBuilder {
        self.client
            .post(format!("{}/files/{what}", self.content))
            .header("Dropbox-API-Arg", plain(args))
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, bytes.len())
            .body(bytes)
    }

    /// How much Dropbox has of an upload that was noted, or nothing if it
    /// has forgotten it. It says so to a request that adds nothing at the
    /// wrong place.
    async fn has_of(&self, session: &str, size: u64, place: &str) -> Result<Option<u64>, Failure> {
        let args = json!({"cursor": {"session_id": session, "offset": 0}, "close": false});
        let request = self.upload_request("upload_session/append_v2", &args, Vec::new());
        match self.send(request, None, place).await? {
            Ok(_) => Ok(Some(0)),
            Err(no) if no.is("incorrect_offset") => {
                let at = no.error.pointer("/correct_offset").and_then(Value::as_u64);
                // The last piece is sent with what closes the upload.
                Ok(at.filter(|&at| at < size))
            }
            Err(no) if no.is("not_found") || no.is("closed") => Ok(None),
            Err(no) => Err(Self::failed(&no, place)),
        }
    }

    /// Sends a file of more than one part, on from where a noted upload got
    /// to.
    async fn in_parts(
        &self,
        upload: &Upload<'_>,
        note: &Path,
        commit: &Value,
    ) -> Result<Result<Entry, No>, Failure> {
        let place = upload.place;
        let mut session = None;
        if let Ok(noted) = std::fs::read_to_string(note)
            && let Some(at) = self.has_of(&noted, upload.size, place).await?
        {
            session = Some((noted, at));
        }
        let (session, mut at) = if let Some(session) = session {
            session
        } else {
            let args = json!({"close": false});
            let request = self.upload_request("upload_session/start", &args, Vec::new());
            let begun = self.send(request, None, place).await?;
            let begun = begun.map_err(|no| Self::failed(&no, upload.key))?;
            let begun: Session = begun.json().await.map_err(|_| invalid())?;
            remember(note, &begun.session_id)?;
            (begun.session_id, 0)
        };
        upload.progress.add(usize::try_from(at).unwrap_or(0));
        loop {
            let piece = upload.piece(at, PART).await?;
            let (len, last) = (piece.len(), at + piece.len() as u64 == upload.size);
            let cursor = json!({"session_id": session, "offset": at});
            let (what, args) = if last {
                let args = json!({"cursor": cursor, "commit": commit});
                ("upload_session/finish", args)
            } else {
                let args = json!({"cursor": cursor, "close": false});
                ("upload_session/append_v2", args)
            };
            let request = self.upload_request(what, &args, piece);
            let sent = self.send(request, Some(upload.progress), place).await?;
            let sent = match sent {
                Ok(sent) => sent,
                Err(no) if last => return Ok(Err(no)),
                Err(no) => return Err(Self::failed(&no, upload.key)),
            };
            upload.progress.add(len);
            at += len as u64;
            if last {
                return Ok(Ok(sent.json().await.map_err(|_| invalid())?));
            }
        }
    }
}

impl Native for Dropbox {
    fn scheme(&self) -> &'static str {
        "dropbox"
    }

    fn precision(&self) -> Precision {
        Precision::Seconds
    }

    fn account(&self) -> Pending<'_, String> {
        #[derive(Deserialize)]
        struct Account {
            account_id: String,
        }
        Box::pin(async move {
            let what = "users/get_current_account";
            let found: Result<Account, No> = self.call(what, &Value::Null, "").await?;
            Ok(found.map_err(|no| Self::failed(&no, ""))?.account_id)
        })
    }

    fn room(&self) -> Pending<'_, Room> {
        #[derive(Deserialize)]
        struct Usage {
            used: u64,
            allocation: Allocation,
        }
        // One of a team shares the room of the team, and what is used of it.
        #[derive(Deserialize)]
        struct Allocation {
            allocated: Option<u64>,
            used: Option<u64>,
        }
        Box::pin(async move {
            let what = "users/get_space_usage";
            let found: Result<Usage, No> = self.call(what, &Value::Null, "").await?;
            let Usage { used, allocation } = found.map_err(|no| Self::failed(&no, ""))?;
            Ok(Room {
                total: allocation.allocated,
                used: allocation.used.or(Some(used)),
                free: None,
            })
        })
    }

    fn stat<'a>(&'a self, key: &'a str) -> Pending<'a, Option<Item>> {
        Box::pin(async move {
            if key.is_empty() {
                return Ok(Some(Item::top(String::new())));
            }
            let args = json!({"path": path(key)});
            let found = self.call::<Entry>("files/get_metadata", &args, key).await?;
            match found {
                Ok(entry) => Ok(Some(entry.item()?)),
                Err(no) if no.is("not_found") => Ok(None),
                Err(no) => Err(Self::failed(&no, key)),
            }
        })
    }

    fn children<'a>(&'a self, _folder: &'a Item, key: &'a str) -> Pending<'a, Vec<Item>> {
        Box::pin(async move {
            let args = json!({"path": path(key), "limit": 2000});
            let page = self.call::<Page>("files/list_folder", &args, key).await?;
            let mut page = page.map_err(|no| Self::failed(&no, key))?;
            let mut items = Vec::new();
            loop {
                for entry in page.entries {
                    items.push(entry.item()?);
                }
                if !page.has_more {
                    return Ok(items);
                }
                let args = json!({"cursor": page.cursor});
                let next = self.call::<Page>("files/list_folder/continue", &args, key);
                page = next.await?.map_err(|no| Self::failed(&no, key))?;
            }
        })
    }

    fn mkdir<'a>(&'a self, key: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            if !needs_folder(self.scheme(), key, self.stat(key).await?.as_ref())? {
                return Ok(());
            }
            // Those it is in are made with it.
            let args = json!({"path": path(key), "autorename": false});
            let made = self.call::<Value>("files/create_folder_v2", &args, key);
            match made.await? {
                Ok(_) => Ok(()),
                // Made by another upload at the same moment.
                Err(no) if no.is("conflict/folder") => Ok(()),
                Err(no) if no.is("conflict/file") => Err(no_folder(self.scheme(), key)),
                Err(no) => Err(Self::failed(&no, key)),
            }
        })
    }

    fn read<'a>(&'a self, item: &'a Item, range: Range<u64>) -> Pending<'a, Response> {
        Box::pin(async move {
            // A revision is never other bytes than it was.
            let version = item.version.as_ref().ok_or_else(invalid)?;
            let args = json!({"path": format!("rev:{version}")});
            let request = self
                .client
                .post(format!("{}/files/download", self.content))
                .header("Dropbox-API-Arg", plain(&args))
                .header(header::CONTENT_LENGTH, 0)
                .header(header::RANGE, range_header(&range));
            let answer = self.send(request, None, &item.name).await?;
            let answer = answer.map_err(|no| Self::failed(&no, &item.name))?;
            part_of(answer, item.size.unwrap_or(0), &range, SERVICE.name)
        })
    }

    fn put<'a>(&'a self, upload: Upload<'a>, old: Option<&'a Item>) -> Pending<'a, ()> {
        Box::pin(async move {
            let digest = upload.digest(DigestKind::Dropbox).await?;
            let mode = old.map_or_else(
                || json!("add"),
                |old| json!({".tag": "update", "update": old.version}),
            );
            let mut commit = json!({
                "path": path(upload.key), "mode": mode, "autorename": false, "mute": true,
                "strict_conflict": true,
            });
            if let Some(at) = upload.modified.and_then(written_time) {
                commit["client_modified"] = json!(at);
            }
            let written = if upload.size <= PART as u64 {
                let bytes = if upload.size == 0 {
                    Vec::new()
                } else {
                    upload.piece(0, PART).await?
                };
                let len = bytes.len();
                let request = self.upload_request("upload", &commit, bytes);
                let sent = self
                    .send(request, Some(upload.progress), upload.place)
                    .await?;
                upload.progress.add(len);
                match sent {
                    Ok(sent) => Ok(sent.json::<Entry>().await.map_err(|_| invalid())?),
                    Err(no) => Err(no),
                }
            } else {
                let note = upload.note("dropbox", &json!([commit, digest.to_string()]));
                let written = self.in_parts(&upload, &note, &commit).await?;
                let _ = std::fs::remove_file(&note);
                written
            };
            let written = written.map_err(|no| Self::failed(&no, upload.key))?;
            if written.digest() != Some(digest) || written.size != Some(upload.size) {
                return Err(Failure::Corrupt(format!(
                    "Dropbox did not confirm the size and the hash of {}. Look at the file there \
                     before trying again.",
                    upload.place
                )));
            }
            Ok(())
        })
    }

    fn set_time<'a>(&'a self, item: &'a Item, _at: Timestamp) -> Pending<'a, ()> {
        let why = format!(
            "Dropbox takes the time of a file only with its bytes, and {:?} is there. Copy it \
             again with the time it should have.",
            item.name
        );
        Box::pin(std::future::ready(Err(Failure::Fatal(why))))
    }

    fn copy<'a>(&'a self, _item: &'a Item, from: &'a str, to: &'a str) -> Pending<'a, ()> {
        self.transfer("files/copy_v2", from, to)
    }

    fn rename<'a>(&'a self, _item: &'a Item, from: &'a str, to: &'a str) -> Pending<'a, ()> {
        self.transfer("files/move_v2", from, to)
    }

    fn share<'a>(
        &'a self,
        item: &'a Item,
        key: &'a str,
        until: Option<&'a str>,
    ) -> Pending<'a, Shared> {
        Box::pin(async move {
            let what = "sharing/create_shared_link_with_settings";
            let mut settings = json!({"audience": "public", "access": "viewer"});
            if let Some(until) = until {
                settings["expires"] = until.into();
            }
            let args = json!({"path": path(key), "settings": settings});
            let link = match self.call::<Link>(what, &args, key).await? {
                Ok(link) => link,
                Err(no) if no.is("shared_link_already_exists") => {
                    let link = self.links(key).await?.pop().ok_or_else(invalid)?;
                    if until.is_none() || until == link.expires.as_deref() {
                        link
                    } else {
                        let what = "sharing/modify_shared_link_settings";
                        let args = json!({"url": link.url, "settings": {"expires": until}});
                        let changed = self.call::<Link>(what, &args, key).await?;
                        changed.map_err(|no| Self::failed(&no, key))?
                    }
                }
                Err(no) => return Err(Self::failed(&no, key)),
            };
            // It shows a page about the file, unless it is asked for the
            // file itself.
            let url = match link.url.strip_suffix("dl=0") {
                Some(before) if !item.folder => format!("{before}dl=1"),
                _ => link.url,
            };
            Ok(Shared {
                url,
                until: link.expires,
            })
        })
    }

    fn unshare<'a>(&'a self, _item: &'a Item, key: &'a str) -> Pending<'a, bool> {
        Box::pin(async move {
            let links = self.links(key).await?;
            for link in &links {
                let args = json!({"url": link.url});
                let request = self
                    .client
                    .post(format!("{}/sharing/revoke_shared_link", self.api));
                let place = format!("dropbox://{key}");
                let done = self.send(request.json(&args), None, &place).await?;
                done.map_err(|no| Self::failed(&no, key))?;
            }
            Ok(!links.is_empty())
        })
    }

    fn delete<'a>(&'a self, item: &'a Item, key: &'a str, _keep: bool) -> Pending<'a, ()> {
        Box::pin(async move {
            let mut args = json!({"path": path(key)});
            if !item.folder {
                args["parent_rev"] = json!(item.version);
            }
            let done = self.call::<Value>("files/delete_v2", &args, key).await?;
            done.map(|_| ()).map_err(|no| Self::failed(&no, key))
        })
    }
}

impl Dropbox {
    /// The links to what is at `key`, and not to a folder it is in.
    async fn links(&self, key: &str) -> Result<Vec<Link>, Failure> {
        #[derive(Deserialize)]
        struct Links {
            links: Vec<Link>,
        }
        let args = json!({"path": path(key), "direct_only": true});
        let found: Result<Links, No> = self.call("sharing/list_shared_links", &args, key).await?;
        Ok(found.map_err(|no| Self::failed(&no, key))?.links)
    }

    fn transfer<'a>(&'a self, what: &'static str, from: &'a str, to: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            let args = json!({"from_path": path(from), "to_path": path(to), "autorename": false});
            let done = self.call::<Value>(what, &args, from).await?;
            done.map(|_| ()).map_err(|no| Self::failed(&no, to))
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
