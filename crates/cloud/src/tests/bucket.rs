//! A server that speaks as S3 does, for one bucket.
//!
//! It answers what a reader asks: what one object is, a part of one, and
//! what is below a prefix, a few keys at a time. And it takes what a writer
//! sends: an object in one request, or in parts that are put together when
//! the last has come. It is written out by hand, as the web server of the
//! `web` tests is, so that a test sees every request that was made and can
//! change an object between two of them.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The time every object was last changed, as a listing gives it and as
/// the headers of an object give it.
const LISTED: &str = "2026-11-17T10:00:00.000Z";
const HEADER: &str = "Tue, 17 Nov 2026 10:00:00 GMT";

pub(crate) struct Bucket {
    pub addr: SocketAddr,
    state: Arc<State>,
}

/// One object as it is held.
#[derive(Clone, Default)]
struct Held {
    bytes: Vec<u8>,
    /// How many times it was put.
    times: usize,
    /// What tells this version of it from another, in quotes.
    tag: String,
    /// What it was sent with to keep as `mtime`, if anything.
    kept: Option<String>,
}

/// An object that is arriving in parts.
struct Arriving {
    key: String,
    kept: Option<String>,
    /// The bytes of each part that has come, and its tag.
    parts: BTreeMap<u32, (Vec<u8>, String)>,
}

/// Makes the tag of an object from its bytes.
pub(crate) type Tagging = fn(&[u8]) -> String;

struct State {
    name: String,
    objects: Mutex<BTreeMap<String, Held>>,
    /// The objects that are arriving in parts, by the id each was given.
    arriving: Mutex<BTreeMap<String, Arriving>>,
    /// How many uploads were begun.
    begun: AtomicUsize,
    /// How many requests that bring a part were begun.
    parts_begun: AtomicUsize,
    /// How many more parts are taken before nothing is, if that is limited.
    parts_left: Mutex<Option<usize>>,
    /// Whether a request that is not signed is refused.
    locked: AtomicBool,
    /// What is said to whoever sends something, if nothing is taken.
    refusing: Mutex<Option<u16>>,
    /// What the tag of an object is made of, if not of how often it was put.
    tagged: Mutex<Option<Tagging>>,
    /// How each request goes wrong the first time it is made, if it does,
    /// and those that were made since.
    stumbling: Mutex<Option<(Stumble, HashSet<String>)>>,
    /// The most keys in one answer to a listing.
    page: usize,
    asked: Mutex<Vec<Asked>>,
}

/// How a request goes wrong that would go right if it were made again.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Stumble {
    /// It is answered with this status, and nothing is done.
    Status(u16),
    /// The connection is closed, and nothing is said or done.
    HangUp,
    /// It is carried out, and the connection is closed before all of the
    /// answer is sent.
    HalfAnswer,
}

/// One request that was made.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    pub method: String,
    /// The path and what follows it, as they were sent.
    pub target: String,
    pub range: Option<String>,
    pub if_match: Option<String>,
    pub signed: bool,
    /// How many bytes came with it.
    pub sent: usize,
}

impl Bucket {
    /// A bucket called `name` that lists `page` keys at a time.
    pub(crate) async fn start(name: &str, page: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(State {
            name: name.to_owned(),
            objects: Mutex::default(),
            arriving: Mutex::default(),
            begun: AtomicUsize::new(0),
            parts_begun: AtomicUsize::new(0),
            parts_left: Mutex::default(),
            locked: AtomicBool::new(false),
            refusing: Mutex::default(),
            tagged: Mutex::default(),
            stumbling: Mutex::default(),
            page,
            asked: Mutex::default(),
        });
        let serving = state.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let state = serving.clone();
                tokio::spawn(async move { while answer(&mut stream, &state).await {} });
            }
        });
        Self { addr, state }
    }

    /// Where the store is, as `AWS_ENDPOINT_URL` names one.
    pub(crate) fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Puts an object, in place of the one of that key if there is one.
    pub(crate) fn put(&self, key: &str, bytes: &[u8]) {
        self.state.put(key, bytes.to_vec(), None);
    }

    /// Removes an object.
    pub(crate) fn remove(&self, key: &str) {
        self.state.objects.lock().unwrap().remove(key);
    }

    /// The bytes of the object at `key`, if there is one.
    pub(crate) fn object(&self, key: &str) -> Option<Vec<u8>> {
        let objects = self.state.objects.lock().unwrap();
        objects.get(key).map(|held| held.bytes.clone())
    }

    /// What the object at `key` was sent with to keep as `mtime`.
    pub(crate) fn kept(&self, key: &str) -> Option<String> {
        let objects = self.state.objects.lock().unwrap();
        objects.get(key).and_then(|held| held.kept.clone())
    }

    /// The key of every object, in order.
    pub(crate) fn keys(&self) -> Vec<String> {
        self.state.objects.lock().unwrap().keys().cloned().collect()
    }

    /// Refuses, from now on, every request that is not signed.
    pub(crate) fn lock(&self) {
        self.state.locked.store(true, Ordering::Relaxed);
    }

    /// Has every request go wrong once from now on, the first time it is
    /// made, or none.
    pub(crate) fn stumble(&self, how: Option<Stumble>) {
        let mut stumbling = self.state.stumbling.lock().unwrap();
        *stumbling = how.map(|how| (how, HashSet::new()));
    }

    /// Takes nothing from now on and answers with this status, or takes
    /// what it is sent again.
    pub(crate) fn refuse(&self, status: Option<u16>) {
        *self.state.refusing.lock().unwrap() = status;
    }

    /// Takes this many parts from now on, and then nothing more: the answer
    /// is 507, that there is no room.
    pub(crate) fn take_parts(&self, most: usize) {
        *self.state.parts_left.lock().unwrap() = Some(most);
    }

    /// Takes everything again.
    pub(crate) fn take_all(&self) {
        *self.state.parts_left.lock().unwrap() = None;
        self.refuse(None);
    }

    /// How many requests that bring a part were begun, whether or not all of
    /// it came.
    pub(crate) fn parts_begun(&self) -> usize {
        self.state.parts_begun.load(Ordering::Relaxed)
    }

    /// The number of each part that has come, of every object that is
    /// arriving in parts.
    pub(crate) fn arriving(&self) -> Vec<Vec<u32>> {
        let arriving = self.state.arriving.lock().unwrap();
        let parts = arriving.values().map(|upload| &upload.parts);
        parts.map(|parts| parts.keys().copied().collect()).collect()
    }

    /// Throws away what has come of objects that are arriving in parts, as
    /// a store does with what is not finished in time.
    pub(crate) fn forget_parts(&self) {
        self.state.arriving.lock().unwrap().clear();
    }

    /// Tags what is put from now on with what `tagging` makes of its bytes:
    /// S3 itself gives most objects their MD5. An object that came in parts
    /// gets what it makes of the tags of its parts, and how many they are.
    pub(crate) fn tag_with(&self, tagging: Tagging) {
        *self.state.tagged.lock().unwrap() = Some(tagging);
    }

    /// Every request so far.
    pub(crate) fn asked(&self) -> Vec<Asked> {
        self.state.asked.lock().unwrap().clone()
    }
}

impl State {
    /// How the request `asked` goes wrong, if it does this time.
    fn stumbles(&self, asked: &Asked) -> Option<Stumble> {
        let mut stumbling = self.stumbling.lock().unwrap();
        let (how, made) = stumbling.as_mut()?;
        let Asked {
            method,
            target,
            range,
            ..
        } = asked;
        // The same thing done with another upload is not done the first time.
        let (target, _) = target.split_once("uploadId=").unwrap_or((target, ""));
        made.insert(format!("{method} {target} {range:?}"))
            .then_some(*how)
    }

    /// Holds an object, and gives its tag.
    fn put(&self, key: &str, bytes: Vec<u8>, kept: Option<String>) -> String {
        let tagging = *self.tagged.lock().unwrap();
        let tag = tagging.map(|tagging| tagging(&bytes));
        self.put_as(key, bytes, kept, tag)
    }

    /// Holds an object under this tag, or under one that says how often it
    /// was put.
    fn put_as(
        &self,
        key: &str,
        bytes: Vec<u8>,
        kept: Option<String>,
        tag: Option<String>,
    ) -> String {
        let mut objects = self.objects.lock().unwrap();
        let times = objects.get(key).map_or(0, |held| held.times) + 1;
        let tag = format!("\"{}\"", tag.unwrap_or_else(|| format!("v{times}")));
        let held = Held {
            bytes,
            times,
            tag: tag.clone(),
            kept,
        };
        objects.insert(key.to_owned(), held);
        tag
    }
}

/// Answers one request. Returns whether the connection can carry another.
async fn answer(stream: &mut TcpStream, state: &State) -> bool {
    let Some(request) = read_head(stream).await else {
        return false;
    };
    let header = |name: &str| {
        request.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
    };
    let mut words = request.split_whitespace();
    let method = words.next().unwrap_or_default().to_owned();
    let target = words.next().unwrap_or("/").to_owned();
    if target.contains("partNumber=") {
        state.parts_begun.fetch_add(1, Ordering::Relaxed);
    }
    // What comes with the request is read whole before it is answered.
    let length = header("content-length").and_then(|length| length.parse::<usize>().ok());
    let mut sent = vec![0; length.unwrap_or(0)];
    if stream.read_exact(&mut sent).await.is_err() {
        return false;
    }
    let asked = Asked {
        method: method.clone(),
        target: target.clone(),
        range: header("range"),
        if_match: header("if-match"),
        signed: header("authorization").is_some() || target.contains("X-Amz-Signature="),
        sent: sent.len(),
    };
    state.asked.lock().unwrap().push(asked.clone());
    let stumble = state.stumbles(&asked);
    if matches!(stumble, Some(Stumble::HangUp)) {
        return false;
    }

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let path = decoded(path);
    let in_bucket = path.strip_prefix('/').and_then(|path| {
        let rest = path.strip_prefix(state.name.as_str())?;
        rest.is_empty()
            .then_some("")
            .or_else(|| rest.strip_prefix('/'))
    });
    let refusing = *state.refusing.lock().unwrap();
    let answered = match (in_bucket, stumble, refusing) {
        _ if state.locked.load(Ordering::Relaxed) && !asked.signed => {
            refusal(403, "AccessDenied", "Access Denied")
        }
        (_, Some(Stumble::Status(status)), _) => refusal(status, "InternalError", "Try again."),
        (None, ..) => refusal(404, "NoSuchBucket", "The specified bucket does not exist"),
        (Some(""), ..) if query.contains("list-type=2") => listing(state, query),
        (Some(_), ..) if method == "GET" && query.contains("uploadId=") => parts(state, query),
        (Some(key), ..) if method == "GET" || method == "HEAD" => object(state, key, &asked),
        (Some(_), _, Some(status)) => refusal(status, "Refused", "Nothing is taken."),
        (Some(key), ..) if method == "PUT" && header("x-amz-copy-source").is_some() => {
            let from = decoded(&header("x-amz-copy-source").unwrap());
            let from = from.trim_start_matches('/').split_once('/').unwrap().1;
            let old = state.objects.lock().unwrap().get(from).cloned().unwrap();
            state.put(key, old.bytes, old.kept);
            let tag = state.objects.lock().unwrap()[key].tag.clone();
            let body = format!(
                "<CopyObjectResult><LastModified>{LISTED}</LastModified><ETag>{tag}</ETag>\
                 </CopyObjectResult>"
            );
            Answer {
                status: "200 OK",
                headers: vec![],
                body: body.into_bytes(),
            }
        }
        (Some(key), ..) if method == "DELETE" && !query.contains("uploadId") => {
            state.objects.lock().unwrap().remove(key);
            Answer {
                status: "204 No Content",
                headers: vec![],
                body: vec![],
            }
        }
        (Some(_), ..) if state.is_full(query) => {
            // What was taken is answered first.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            refusal(507, "Full", "Nothing more is taken.")
        }
        (Some(key), ..) => {
            let kept = header("x-amz-meta-mtime").or_else(|| header("x-goog-meta-mtime"));
            taken(state, key, query, &method, sent, kept)
        }
    };
    let half = matches!(stumble, Some(Stumble::HalfAnswer));
    say(stream, &answered, method != "HEAD", half).await
}

/// Sends an answer, or half of it. Returns whether all of it was sent.
async fn say(stream: &mut TcpStream, answered: &Answer, with_body: bool, half: bool) -> bool {
    let body: &[u8] = if with_body { &answered.body } else { &[] };
    let mut head = format!(
        "HTTP/1.1 {}\r\nContent-Length: {}\r\n",
        answered.status,
        answered.body.len()
    );
    for (name, value) in &answered.headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    head.push_str("\r\n");
    if half {
        let half = if body.is_empty() {
            head.as_bytes()
        } else {
            body
        };
        if body.is_empty() || stream.write_all(head.as_bytes()).await.is_ok() {
            let _ = stream.write_all(&half[..half.len() / 2]).await;
        }
        return false;
    }
    stream.write_all(head.as_bytes()).await.is_ok() && stream.write_all(body).await.is_ok()
}

impl State {
    /// Whether nothing is taken any more. A part that is asked about here is
    /// one of those that are.
    fn is_full(&self, query: &str) -> bool {
        let mut left = self.parts_left.lock().unwrap();
        match &mut *left {
            None => false,
            Some(0) => !query.is_empty() && query != "uploads",
            Some(left) => {
                *left -= usize::from(query.contains("partNumber="));
                false
            }
        }
    }
}

/// What `name` is given as in the part of an address after the `?`.
fn said_in(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (found, value) = pair.split_once('=').unwrap_or((pair, ""));
        (found == name).then(|| decoded(value))
    })
}

/// What has come of an object that is arriving in parts. Whoever asks wants
/// to know whether it is.
fn parts(state: &State, query: &str) -> Answer {
    let id = said_in(query, "uploadId").unwrap_or_default();
    if !state.arriving.lock().unwrap().contains_key(&id) {
        return refusal(404, "NoSuchUpload", "The specified upload does not exist.");
    }
    Answer {
        status: "200 OK",
        headers: vec![("Content-Type", "application/xml".into())],
        body: b"<ListPartsResult></ListPartsResult>".to_vec(),
    }
}

/// The number and the tag of each part in a list of them.
fn listed_parts(list: &str) -> Vec<(u32, String)> {
    let between = |text: &str, name: &str| {
        let (_, rest) = text.split_once(&format!("<{name}>")).unwrap();
        let (value, _) = rest.split_once(&format!("</{name}>")).unwrap();
        value.replace("&quot;", "\"")
    };
    let parts = list.split("<Part>").skip(1);
    parts
        .map(|part| {
            let number = between(part, "PartNumber").parse().unwrap();
            (number, between(part, "ETag"))
        })
        .collect()
}

struct Answer {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

fn refusal(status: u16, code: &str, message: &str) -> Answer {
    let status = match status {
        400 => "400 Bad Request",
        403 => "403 Forbidden",
        429 => "429 Too Many Requests",
        500 => "500 Internal Server Error",
        503 => "503 Service Unavailable",
        507 => "507 Insufficient Storage",
        412 => "412 Precondition Failed",
        416 => "416 Range Not Satisfiable",
        _ => "404 Not Found",
    };
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{code}</Code>\
         <Message>{message}</Message><RequestId>1</RequestId></Error>"
    );
    Answer {
        status,
        headers: vec![("Content-Type", "application/xml".into())],
        body: body.into_bytes(),
    }
}

/// What is below a prefix, from where the last answer stopped. What has the
/// delimiter in it after the prefix is said once, for all that begin so.
fn listing(state: &State, query: &str) -> Answer {
    let said = |name: &str| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name).then(|| decoded(value))
        })
    };
    let prefix = said("prefix").unwrap_or_default();
    let after = said("continuation-token");
    let delimiter = said("delimiter").filter(|delimiter| !delimiter.is_empty());
    let objects = state.objects.lock().unwrap();
    let mut left = objects
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .filter(|(key, _)| after.as_ref().is_none_or(|after| *key > after))
        .peekable();
    let mut body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult><Name>{}</Name>\
         <Prefix>{prefix}</Prefix><MaxKeys>{}</MaxKeys>",
        state.name, state.page
    );
    let mut last = None;
    for _ in 0..state.page {
        let Some((key, held)) = left.next() else {
            break;
        };
        last = Some(key);
        let within = delimiter.as_ref().and_then(|delimiter| {
            let at = key[prefix.len()..].find(delimiter)?;
            Some(&key[..prefix.len() + at + delimiter.len()])
        });
        if let Some(within) = within {
            while let Some((key, _)) = left.next_if(|(key, _)| key.starts_with(within)) {
                last = Some(key);
            }
            let _ = write!(
                body,
                "<CommonPrefixes><Prefix>{within}</Prefix></CommonPrefixes>"
            );
            continue;
        }
        let _ = write!(
            body,
            "<Contents><Key>{key}</Key><LastModified>{LISTED}</LastModified>\
             <ETag>{}</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
            held.tag.replace('"', "&quot;"),
            held.bytes.len()
        );
    }
    match (left.peek(), last) {
        (Some(_), Some(last)) => {
            let _ = write!(
                body,
                "<IsTruncated>true</IsTruncated>\
                 <NextContinuationToken>{last}</NextContinuationToken>"
            );
        }
        _ => body.push_str("<IsTruncated>false</IsTruncated>"),
    }
    body.push_str("</ListBucketResult>");
    Answer {
        status: "200 OK",
        headers: vec![("Content-Type", "application/xml".into())],
        body: body.into_bytes(),
    }
}

/// One object, or the part of it that is asked for, if it is still the
/// version that is asked for.
fn object(state: &State, key: &str, asked: &Asked) -> Answer {
    let objects = state.objects.lock().unwrap();
    let Some(held) = objects.get(key) else {
        return refusal(404, "NoSuchKey", "The specified key does not exist.");
    };
    let bytes = &held.bytes;
    let etag = held.tag.clone();
    if asked
        .if_match
        .as_ref()
        .is_some_and(|wanted| *wanted != etag)
    {
        return refusal(
            412,
            "PreconditionFailed",
            "At least one of the pre-conditions you specified did not hold",
        );
    }
    let mut headers = vec![
        ("ETag", etag),
        ("Last-Modified", HEADER.to_owned()),
        ("Accept-Ranges", "bytes".to_owned()),
        ("Content-Type", "binary/octet-stream".to_owned()),
    ];
    if let Some(kept) = &held.kept {
        headers.push(("x-amz-meta-mtime", kept.clone()));
    }
    let Some(range) = &asked.range else {
        return Answer {
            status: "200 OK",
            headers,
            body: bytes.clone(),
        };
    };
    let part = range.strip_prefix("bytes=").and_then(|range| {
        let (first, last) = range.split_once('-')?;
        let first: usize = first.parse().ok()?;
        let last = match last {
            "" => bytes.len().checked_sub(1)?,
            last => last.parse::<usize>().ok()?.min(bytes.len().checked_sub(1)?),
        };
        (first <= last).then_some((first, last))
    });
    let Some((first, last)) = part else {
        return refusal(
            416,
            "InvalidRange",
            "The requested range is not satisfiable",
        );
    };
    headers.push((
        "Content-Range",
        format!("bytes {first}-{last}/{}", bytes.len()),
    ));
    Answer {
        status: "206 Partial Content",
        headers,
        body: bytes[first..=last].to_vec(),
    }
}

/// Takes what a writer sends: an object whole, the start of one that comes
/// in parts, one part, the word that every part has come, or the word that
/// none is wanted any more.
fn taken(
    state: &State,
    key: &str,
    query: &str,
    method: &str,
    sent: Vec<u8>,
    kept: Option<String>,
) -> Answer {
    let said = |name: &str| said_in(query, name);
    let tagging = *state.tagged.lock().unwrap();
    let fine = |headers, body: String| Answer {
        status: "200 OK",
        headers,
        body: body.into_bytes(),
    };
    let no_such = || refusal(404, "NoSuchUpload", "The specified upload does not exist.");
    let mut arriving = state.arriving.lock().unwrap();
    match (method, said("uploadId"), said("partNumber")) {
        ("PUT", None, None) => {
            let tag = state.put(key, sent, kept);
            fine(vec![("ETag", tag)], String::new())
        }
        ("POST", None, None) if said("uploads").is_some() => {
            let id = state.begun.fetch_add(1, Ordering::Relaxed) + 1;
            let id = format!("upload/{id}+a=");
            let begun = Arriving {
                key: key.to_owned(),
                kept,
                parts: BTreeMap::new(),
            };
            arriving.insert(id.clone(), begun);
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<InitiateMultipartUploadResult>\
                 <Bucket>{}</Bucket><Key>{key}</Key><UploadId>{id}</UploadId>\
                 </InitiateMultipartUploadResult>",
                state.name
            );
            fine(vec![("Content-Type", "application/xml".into())], body)
        }
        ("PUT", Some(id), Some(number)) => {
            let (Some(upload), Ok(number)) = (arriving.get_mut(&id), number.parse::<u32>()) else {
                return no_such();
            };
            let tag = match tagging {
                Some(tagging) => format!("\"{}\"", tagging(&sent)),
                None => format!("\"part-{number}-{}\"", sent.len()),
            };
            upload.parts.insert(number, (sent, tag.clone()));
            fine(vec![("ETag", tag)], String::new())
        }
        ("POST", Some(id), None) => {
            let Some(upload) = arriving.get(&id) else {
                return no_such();
            };
            // What is put together is what the list says, and all of it.
            let tags = upload.parts.iter().map(|(&n, (_, tag))| (n, tag.clone()));
            let tags: Vec<(u32, String)> = tags.collect();
            if listed_parts(&String::from_utf8(sent).unwrap()) != tags {
                return refusal(400, "InvalidPart", "One or more parts could not be found.");
            }
            // Every part but the last is as large as a store asks.
            let sizes: Vec<usize> = upload.parts.values().map(|(b, _)| b.len()).collect();
            let small = sizes
                .iter()
                .rev()
                .skip(1)
                .any(|&size| size < 5 * 1024 * 1024);
            if small {
                return refusal(400, "EntityTooSmall", "Your proposed upload is too small");
            }
            let upload = arriving.remove(&id).unwrap();
            let whole = upload.parts.into_values().flat_map(|(b, _)| b).collect();
            let tag = tagging.map(|tagging| {
                let digits = tags.iter().map(|(_, tag)| tag.trim_matches('"')).collect();
                format!("{}-{}", tagging(&from_hex(digits)), tags.len())
            });
            let tag = state.put_as(&upload.key, whole, upload.kept, tag);
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<CompleteMultipartUploadResult>\
                 <Bucket>{}</Bucket><Key>{key}</Key><ETag>{}</ETag>\
                 </CompleteMultipartUploadResult>",
                state.name,
                tag.replace('"', "&quot;")
            );
            fine(vec![("Content-Type", "application/xml".into())], body)
        }
        ("DELETE", Some(id), None) => {
            arriving.remove(&id);
            Answer {
                status: "204 No Content",
                headers: Vec::new(),
                body: Vec::new(),
            }
        }
        _ => refusal(400, "InvalidRequest", "The server does not take this"),
    }
}

/// The bytes that pairs of digits stand for.
fn from_hex(digits: String) -> Vec<u8> {
    let digits = digits.into_bytes();
    let pairs = digits
        .chunks(2)
        .map(|pair| std::str::from_utf8(pair).unwrap());
    pairs
        .map(|pair| u8::from_str_radix(pair, 16).unwrap())
        .collect()
}

/// Reads a request as far as the empty line that ends its headers.
pub(super) async fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
        if stream.read_exact(&mut byte).await.is_err() {
            return None;
        }
        head.push(byte[0]);
    }
    String::from_utf8(head).ok()
}

/// A part of an address with what was written as `%` and two digits put
/// back.
pub(super) fn decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        let escaped = (*first == b'%')
            .then(|| after.get(..2))
            .flatten()
            .and_then(|digits| u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok());
        if let Some(byte) = escaped {
            bytes.push(byte);
            rest = &after[2..];
        } else {
            bytes.push(*first);
            rest = after;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
