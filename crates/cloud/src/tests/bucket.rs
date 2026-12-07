//! A server that speaks as S3 does, for one bucket.
//!
//! It answers what a reader asks: what one object is, a part of one, and
//! what is below a prefix, a few keys at a time. It is written out by hand,
//! as the web server of the `web` tests is, so that a test sees every
//! request that was made and can change an object between two of them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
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

struct State {
    name: String,
    /// Each object by its key: its bytes, and how many times it was put.
    objects: Mutex<BTreeMap<String, (Vec<u8>, usize)>>,
    /// Whether a request that is not signed is refused.
    locked: AtomicBool,
    /// The most keys in one answer to a listing.
    page: usize,
    asked: Mutex<Vec<Asked>>,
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
}

impl Bucket {
    /// A bucket called `name` that lists `page` keys at a time.
    pub(crate) async fn start(name: &str, page: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(State {
            name: name.to_owned(),
            objects: Mutex::default(),
            locked: AtomicBool::new(false),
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
        let mut objects = self.state.objects.lock().unwrap();
        let times = objects.get(key).map_or(0, |(_, times)| *times);
        objects.insert(key.to_owned(), (bytes.to_vec(), times + 1));
    }

    /// Refuses, from now on, every request that is not signed.
    pub(crate) fn lock(&self) {
        self.state.locked.store(true, Ordering::Relaxed);
    }

    /// Every request so far.
    pub(crate) fn asked(&self) -> Vec<Asked> {
        self.state.asked.lock().unwrap().clone()
    }
}

/// What tells one version of an object from another.
fn etag(times: usize) -> String {
    format!("\"v{times}\"")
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
    let asked = Asked {
        method: method.clone(),
        target: target.clone(),
        range: header("range"),
        if_match: header("if-match"),
        signed: header("authorization").is_some(),
    };
    state.asked.lock().unwrap().push(asked.clone());

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let path = decoded(path);
    let in_bucket = path.strip_prefix('/').and_then(|path| {
        let rest = path.strip_prefix(state.name.as_str())?;
        rest.is_empty()
            .then_some("")
            .or_else(|| rest.strip_prefix('/'))
    });
    let answered = match in_bucket {
        _ if state.locked.load(Ordering::Relaxed) && !asked.signed => {
            refusal(403, "AccessDenied", "Access Denied")
        }
        None => refusal(404, "NoSuchBucket", "The specified bucket does not exist"),
        Some("") if query.contains("list-type=2") => listing(state, query),
        Some(key) => object(state, key, &asked),
    };
    let body: &[u8] = if method == "HEAD" {
        &[]
    } else {
        &answered.body
    };
    let mut head = format!(
        "HTTP/1.1 {}\r\nContent-Length: {}\r\n",
        answered.status,
        answered.body.len()
    );
    for (name, value) in &answered.headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.is_ok() && stream.write_all(body).await.is_ok()
}

struct Answer {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

fn refusal(status: u16, code: &str, message: &str) -> Answer {
    let status = match status {
        403 => "403 Forbidden",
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

/// What is below a prefix, from where the last answer stopped.
fn listing(state: &State, query: &str) -> Answer {
    let said = |name: &str| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name).then(|| decoded(value))
        })
    };
    let prefix = said("prefix").unwrap_or_default();
    let after = said("continuation-token");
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
    for (key, (bytes, times)) in left.by_ref().take(state.page) {
        let _ = write!(
            body,
            "<Contents><Key>{key}</Key><LastModified>{LISTED}</LastModified>\
             <ETag>{}</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
            etag(*times).replace('"', "&quot;"),
            bytes.len()
        );
        last = Some(key);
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
    let Some((bytes, times)) = objects.get(key) else {
        return refusal(404, "NoSuchKey", "The specified key does not exist.");
    };
    let etag = etag(*times);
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

/// Reads a request as far as the empty line that ends its headers.
async fn read_head(stream: &mut TcpStream) -> Option<String> {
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
fn decoded(text: &str) -> String {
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
