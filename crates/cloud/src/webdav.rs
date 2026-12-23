//! `WebDAV` collections have real directories. A DELETE on a collection is
//! recursive, so a partial listing must never look like an empty directory.

use crate::Store;
use crate::objects::failure;
use crate::patient::Patient;
use crate::reach::Said;
use crate::walk::walk;
use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use model::artifact::{Hash, is_safe_component};
use model::filter::Selection;
use model::location::Cloud;
use model::place::{Arrived, Failure, Room};
use opendal::raw::{
    format_authorization_by_basic, format_authorization_by_bearer, percent_encode_path,
};
use opendal::{
    Buffer, ErrorKind, HttpBody, HttpTransport, HttpTransporter, Metadata, OperationContext,
    Operator,
};
use opendal_http_transport_reqwest::ReqwestTransport;
use reqwest::{Client, RequestBuilder, Url};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;

const ENDPOINT: &str = "Set MUX_WEBDAV_ENDPOINT to the HTTP or HTTPS collection URL, without credentials, query or fragment.";
const AUTH: &str = "Set MUX_WEBDAV_USERNAME and MUX_WEBDAV_PASSWORD together, or only MUX_WEBDAV_TOKEN. For public access unset all three.";
const MISSING: &str = "WebDAV returned HTTP 404.";

#[derive(Debug)]
pub(crate) struct Dav {
    client: Client,
    /// Makes changes: a file goes in one request, however large it is.
    sender: web::Sender,
    endpoint: String,
    auth: Option<HeaderValue>,
    pub(crate) namespace: Hash,
}

impl Dav {
    pub(crate) fn new(said: &Said<'_>) -> Result<Self, Failure> {
        let invalid = || Failure::Fatal(ENDPOINT.into());
        let raw = said("MUX_WEBDAV_ENDPOINT").ok_or_else(invalid)?;
        let url = Url::parse(&raw).map_err(|_| invalid())?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || raw.contains('\\')
            || raw.chars().any(char::is_control)
        {
            return Err(invalid());
        }
        let endpoint = url.as_str().trim_end_matches('/').to_owned();
        let bad_auth = || Failure::Fatal(AUTH.into());
        let (auth, identity) = match (
            said("MUX_WEBDAV_USERNAME"),
            said("MUX_WEBDAV_PASSWORD"),
            said("MUX_WEBDAV_TOKEN"),
        ) {
            (None, None, None) => (None, String::new()),
            (Some(user), Some(password), None) if !user.contains(':') => (
                Some(format_authorization_by_basic(&user, &password)),
                format!("basic:{user}"),
            ),
            (None, None, Some(token)) => (
                Some(format_authorization_by_bearer(&token)),
                format!("bearer:{}", Hash::of(token.as_bytes())),
            ),
            _ => return Err(bad_auth()),
        };
        let auth = auth
            .map(|value| {
                let mut header = HeaderValue::from_str(&value.map_err(|_| bad_auth())?)
                    .map_err(|_| bad_auth())?;
                header.set_sensitive(true);
                Ok::<_, Failure>(header)
            })
            .transpose()?;
        let client = web::client_with_redirects(
            &web::Options::default(),
            reqwest::redirect::Policy::none(),
        )?;
        Ok(Self {
            namespace: Hash::of(format!("{endpoint}\0{identity}").as_bytes()),
            client,
            sender: web::Sender::new()?,
            endpoint,
            auth,
        })
    }

    pub(crate) fn store(self, place: &Cloud) -> Result<Store, Failure> {
        check_path(&place.path)?;
        let service = opendal::services::Webdav::default().endpoint(&self.endpoint);
        let operator = Operator::new(service).map_err(|_| Failure::Fatal(ENDPOINT.into()))?;
        let transport = Transport(
            ReqwestTransport::new(self.client.clone()),
            self.auth.clone(),
        );
        let context = OperationContext::new()
            .with_http_transport(HttpTransporter::new(Patient::new(transport)));
        let mut store = Store::over(operator.with_context(context), place);
        store.refused = AUTH;
        store.dav = Some(Arc::new(self));
        Ok(store)
    }

    fn url(&self, key: &str) -> String {
        format!("{}/{}", self.endpoint, percent_encode_path(key))
    }

    fn request(
        &self,
        method: &str,
        key: &str,
        tag: Option<&str>,
    ) -> Result<RequestBuilder, Failure> {
        check_path(key.trim_end_matches('/'))?;
        let method = Method::from_bytes(method.as_bytes()).map_err(|_| incomplete(key))?;
        let mut request = self.client.request(method, self.url(key));
        if let Some(auth) = &self.auth {
            request = request.header(header::AUTHORIZATION, auth);
        }
        if let Some(tag) = tag.filter(|v| !v.starts_with("W/")) {
            request = request.header(header::IF_MATCH, tag);
        }
        Ok(request)
    }

    // OpenDAL's WebDAV writer buffers an entire PUT. Stream the verified
    // staging file instead, with a known length even for an empty file.
    pub(crate) async fn put(
        &self,
        key: &str,
        size: u64,
        body: reqwest::Body,
        old: Option<&Metadata>,
        sent: Option<&Arc<Arrived>>,
    ) -> Result<(), Failure> {
        let mut request = self
            .request("PUT", key, old.and_then(Metadata::etag))?
            .header(header::CONTENT_LENGTH, size)
            .body(body);
        if old.is_none() {
            request = request.header(header::IF_NONE_MATCH, "*");
        }
        self.send(request, key, sent).await
    }

    async fn send(
        &self,
        request: RequestBuilder,
        key: &str,
        sent: Option<&Arc<Arrived>>,
    ) -> Result<(), Failure> {
        let response = self.sender.send(request, sent).await.map_err(|e| {
            Failure::Unreachable(format!("Check the connection to webdav://{key}: {e}"))
        })?;
        match response.status() {
            StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT => Ok(()),
            status => Err(refused(status, key)),
        }
    }

    /// How much room there is where `key` is, if the server says it.
    pub(crate) async fn room(&self, operator: &Operator, key: &str) -> Result<Room, Failure> {
        let found = stat(operator, key).await?.ok_or_else(|| absent(key))?;
        // A server may not know a folder without its `/`.
        let name = if found.is_dir() {
            crate::prefix(key)
        } else {
            key.to_owned()
        };
        let request = self
            .request("PROPFIND", &name, None)?
            .header("Depth", "0")
            .header(header::CONTENT_TYPE, "application/xml")
            .body(ASK_FOR_ROOM);
        let failed = |e: reqwest::Error| {
            Failure::Unreachable(format!("Check the connection to webdav://{key}: {e}"))
        };
        let response = request.send().await.map_err(failed)?;
        if response.status() != StatusCode::MULTI_STATUS {
            return Err(refused(response.status(), key));
        }
        let said = response.text().await.map_err(failed)?;
        let said: Properties = quick_xml::de::from_str(&said).map_err(|_| incomplete(key))?;
        // What the server does not know comes empty, and some say with a
        // number below zero that there is no limit.
        let of = |what: fn(Quota) -> Option<String>| {
            let mut all = said.response.iter().flat_map(|one| one.propstat.clone());
            all.find_map(|part| what(part.prop)?.trim().parse().ok())
        };
        Ok(Room {
            total: None,
            used: of(|prop| prop.used),
            free: of(|prop| prop.free),
        })
    }

    pub(crate) async fn touch(&self, store: &Store, key: &str) -> Result<(), Failure> {
        if stat(&store.operator, key).await?.is_some() {
            return Err(Failure::Fatal(format!(
                "webdav://{key} already exists. WebDAV sets modification times on upload; choose a new filename."
            )));
        }
        parent(store, key).await?;
        self.put(key, 0, Vec::new().into(), None, None).await
    }

    pub(crate) async fn move_path(
        &self,
        store: &Store,
        from: &str,
        to: &str,
        dry_run: bool,
    ) -> Result<(), Failure> {
        let meta = stat(&store.operator, from)
            .await?
            .ok_or_else(|| absent(from))?;
        if model::mirror::overlap(from, to) {
            return Err(Failure::Fatal(format!(
                "Choose a new WebDAV path outside webdav://{from}."
            )));
        }
        let there = stat(&store.operator, to).await?;
        // A file takes the place of a file, as it does wherever mux moves
        // one. Nothing takes the place of a folder.
        let over = match &there {
            Some(there) if meta.is_file() && there.is_file() => "T",
            Some(_) => {
                return Err(Failure::Fatal(format!(
                    "webdav://{to} already exists and cannot be replaced by a folder move."
                )));
            }
            None => "F",
        };
        if dry_run {
            return Ok(());
        }
        parent(store, to).await?;
        self.bring("MOVE", [from, to], meta.etag(), over).await
    }

    /// As [`Self::bring`], to a folder that is there, where nothing is.
    pub(crate) async fn transfer(
        &self,
        method: &str,
        from: &str,
        to: &str,
        tag: Option<&str>,
    ) -> Result<(), Failure> {
        self.bring(method, [from, to], tag, "F").await
    }

    /// Has the server move or copy something. `over` is `T` if a file that
    /// is there already is replaced, and `F` if nothing may be there.
    async fn bring(
        &self,
        method: &str,
        [from, to]: [&str; 2],
        tag: Option<&str>,
        over: &str,
    ) -> Result<(), Failure> {
        check_path(to)?;
        let request = self
            .request(method, from, tag)?
            .header("Destination", self.url(to))
            .header("Overwrite", over);
        self.send(request, from, None).await
    }

    pub(crate) async fn delete(&self, key: &str, tag: Option<&str>) -> Result<(), Failure> {
        self.send(self.request("DELETE", key, tag)?, key, None)
            .await
    }

    pub(crate) async fn rmdir(&self, operator: &Operator, key: &str) -> Result<(), Failure> {
        let meta = stat(operator, key).await?.ok_or_else(|| absent(key))?;
        if !meta.is_dir() || !children(operator, key).await?.is_empty() {
            return Err(Failure::Fatal(format!(
                "webdav://{key} is not an empty folder. Inspect its contents before removing it."
            )));
        }
        self.delete(&crate::prefix(key), meta.etag()).await
    }
}

pub(crate) async fn parent(store: &Store, key: &str) -> Result<(), Failure> {
    if let Some((dir, _)) = key.rsplit_once('/') {
        store.mkdir(dir).await?;
    }
    Ok(())
}

// The WebDAV reader accepts 200 even if a server ignored a range. Never
// substitute bytes at offset zero for a later chunk.
struct Transport(ReqwestTransport, Option<HeaderValue>);

impl HttpTransport for Transport {
    async fn fetch(&self, mut request: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        if let Some(auth) = &self.1 {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, auth.clone());
        }
        let range = request.headers().get(header::RANGE).cloned();
        let response = self.0.fetch(request).await?;
        match response.status() {
            // OpenDAL also reports an empty 207 as NotFound. Mark actual
            // HTTP 404s so only those can be taken for missing destinations.
            StatusCode::NOT_FOUND => return Err(opendal::Error::new(ErrorKind::NotFound, MISSING)),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(opendal::Error::new(ErrorKind::PermissionDenied, AUTH));
            }
            status if status.is_redirection() => {
                return Err(opendal::Error::new(
                    ErrorKind::Unexpected,
                    "Set MUX_WEBDAV_ENDPOINT to the final collection URL without redirects.",
                ));
            }
            _ => {}
        }
        if let Some(range) = range
            && response.status().is_success()
        {
            let got = response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(web::headers::content_range);
            if response.status() != StatusCode::PARTIAL_CONTENT
                || got.is_none_or(|r| range != format!("bytes={}-{}", r.first, r.last))
            {
                return Err(opendal::Error::new(
                    ErrorKind::Unexpected,
                    "Check that the WebDAV server supports byte ranges; it returned the wrong range.",
                ));
            }
        }
        Ok(response)
    }
}

/// The question of RFC 4331.
const ASK_FOR_ROOM: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:propfind xmlns:D=\"DAV:\">\
    <D:prop><D:quota-available-bytes/><D:quota-used-bytes/></D:prop></D:propfind>";

/// The answer to it.
#[derive(Deserialize)]
struct Properties {
    #[serde(default)]
    response: Vec<Answer>,
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    propstat: Vec<Part>,
}

#[derive(Clone, Deserialize)]
struct Part {
    prop: Quota,
}

#[derive(Clone, Deserialize)]
struct Quota {
    #[serde(rename = "quota-available-bytes")]
    free: Option<String>,
    #[serde(rename = "quota-used-bytes")]
    used: Option<String>,
}

/// What an answer means that is not what was asked for.
fn refused(status: StatusCode, key: &str) -> Failure {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            Failure::Fatal(format!("Access refused at webdav://{key}. {AUTH}"))
        }
        StatusCode::PRECONDITION_FAILED => Failure::Changed(format!(
            "webdav://{key} changed or the destination exists. Inspect both paths and retry."
        )),
        status if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => {
            Failure::Unreachable(format!("webdav://{key} returned {status}. Retry later."))
        }
        status => Failure::Fatal(format!(
            "webdav://{key} returned {status}. Check the path and server permissions."
        )),
    }
}

fn absent(key: &str) -> Failure {
    Failure::Absent(format!("Nothing is at webdav://{key}. Check the path."))
}

fn incomplete(key: &str) -> Failure {
    Failure::Fatal(format!(
        "Incomplete or ambiguous listing of webdav://{key}. Check collection access and filenames before retrying."
    ))
}

pub(crate) fn check_path(key: &str) -> Result<(), Failure> {
    // OpenDAL trims paths. Never let a name alias a different object.
    if !key.is_empty()
        && key
            .split('/')
            .any(|n| !is_safe_component(n) || n.trim() != n)
    {
        return Err(incomplete(key));
    }
    Ok(())
}

pub(crate) async fn stat(operator: &Operator, key: &str) -> Result<Option<Metadata>, Failure> {
    check_path(key)?;
    match operator.stat(key).await {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == ErrorKind::NotFound && e.message() != MISSING => Err(incomplete(key)),
        Err(e) if e.kind() == ErrorKind::NotFound && !key.is_empty() => Ok(None),
        Err(e) => Err(failure(&e, &format!("webdav://{key}"), "read", AUTH)),
    }
}

/// The names of what is right in the folder `dir`. None if there is no such
/// folder.
pub(crate) async fn names(operator: &Operator, dir: &str) -> Result<Vec<String>, Failure> {
    if !stat(operator, dir).await?.is_some_and(|meta| meta.is_dir()) {
        return Ok(Vec::new());
    }
    let listed = children(operator, dir).await?;
    let name = |entry: &opendal::Entry| {
        let key = entry.path().trim_end_matches('/');
        key.rsplit('/').next().unwrap_or(key).to_owned()
    };
    Ok(listed.iter().map(name).collect())
}

async fn children(operator: &Operator, dir: &str) -> Result<Vec<opendal::Entry>, Failure> {
    let prefix = crate::prefix(dir);
    let entries = operator
        .list(&prefix)
        .await
        .map_err(|e| failure(&e, &format!("webdav://{dir}"), "listed", AUTH))?;
    let mut seen = HashSet::new();
    let mut children = Vec::new();
    let mut collection = false;
    for entry in entries {
        let key = entry.path().trim_end_matches('/');
        if key == dir && entry.metadata().is_dir() && !collection {
            collection = true;
            continue;
        }
        let name = key.strip_prefix(&prefix).ok_or_else(|| incomplete(dir))?;
        if !is_safe_component(name) || name.trim() != name || !seen.insert(name.to_owned()) {
            return Err(incomplete(dir));
        }
        children.push(entry);
    }
    if !collection {
        return Err(incomplete(dir));
    }
    Ok(children)
}

pub(crate) async fn below(
    operator: &Operator,
    root: &str,
    selection: &mut Selection,
    destination: bool,
) -> Result<Vec<opendal::Entry>, Failure> {
    let prefix = crate::prefix(root);
    let list = async |dir: String| children(operator, &dir).await;
    let keep = |entries: Vec<opendal::Entry>| {
        let (mut kept, mut folders) = (Vec::with_capacity(entries.len()), Vec::new());
        for entry in entries {
            let key = entry.path().trim_end_matches('/');
            let path = key.strip_prefix(&prefix).ok_or_else(|| incomplete(root))?;
            let folder = entry.metadata().is_dir();
            let is_kept_apart = destination && selection.leftovers.is_none();
            if is_kept_apart && path.eq_ignore_ascii_case(model::mirror::TRASH) {
                if folder && path == model::mirror::TRASH {
                    continue;
                }
                return Err(incomplete(root));
            }
            if selection.skip(path, folder) {
                continue;
            }
            if folder && selection.looks_into(path) {
                folders.push(key.to_owned());
            }
            kept.push(entry);
        }
        Ok((kept, folders))
    };
    let found = walk(root.to_owned(), list, keep).await?;
    Ok(found.into_iter().flatten().collect())
}
