//! Answering a request for a file.

use super::reply::{Body, Reply};
use super::shelf::Listing;
use super::{headers, text};
use hyper::StatusCode;
use hyper::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderMap, HeaderName,
    HeaderValue, IF_MATCH, IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, IF_UNMODIFIED_SINCE,
    LAST_MODIFIED, RANGE,
};
use model::answer::{self, Answer, Range};
use model::artifact::{FileDigest, Timestamp};
use model::object::Told;
use model::place::Failure;
use ring::digest::{Context, SHA256};

/// What tells this version of a file from another, as it is sent.
#[derive(Debug, Default)]
pub(super) struct Version {
    /// The entity tag. It is made of all that is known of the file without
    /// reading it, and there is none if nothing is.
    pub(super) tag: Option<String>,
    /// When the file was last changed.
    pub(super) modified: Option<Changed>,
}

/// A time as it is sent, which is to the second.
#[derive(Debug, Clone)]
pub(super) struct Changed {
    seconds: i64,
    pub(super) written: String,
}

impl Version {
    pub(super) fn of(listing: &Listing, entry: usize) -> Self {
        let size = listing.entry(entry).map_or(0, model::artifact::Entry::size);
        let modified = listing.nested.metadata(entry);
        let modified = modified.and_then(|metadata| metadata.modified);
        let known = listing.known(entry);
        let given = known.map_or(&[][..], |known| &known.validator);
        let digest = known.and_then(|known| known.digest);
        let tells = modified.is_some() || digest.is_some() || !given.is_empty();
        let tag = tells.then(|| {
            let mut all = Context::new(&SHA256);
            all.update(&size.to_be_bytes());
            if let Some(Timestamp { seconds, nanos }) = modified {
                all.update(&seconds.to_be_bytes());
                all.update(&nanos.to_be_bytes());
            }
            if let Some(digest) = digest {
                all.update(digest.bytes());
            }
            all.update(given);
            let all = all.finish();
            format!("\"{}\"", model::hex::encode(&all.as_ref()[..16]))
        });
        Self {
            tag,
            modified: modified.and_then(|time| {
                Some(Changed {
                    seconds: time.seconds,
                    written: headers::written(time)?,
                })
            }),
        }
    }

    /// Says in `reply` which version there is.
    pub(super) fn told_in(self, mut reply: Reply) -> Reply {
        let modified = self.modified.map(|modified| modified.written);
        for (name, value) in [(ETAG, self.tag), (LAST_MODIFIED, modified)] {
            if let Some(value) = value.and_then(|value| HeaderValue::try_from(value).ok()) {
                reply = reply.with(name, value);
            }
        }
        reply
    }

    /// Whether a list of entity tags, or the `*` that stands for any, has
    /// the tag of this version in it.
    fn listed(&self, tags: &str, compare: impl Fn(&str) -> &str) -> Told {
        let mut tags = tags.split(',').map(str::trim);
        let found = tags.any(|tag| tag == "*" || self.tag.as_deref() == Some(compare(tag)));
        if found { Told::Same } else { Told::Different }
    }

    /// Whether the file has been changed after `date`. Nothing is said if
    /// either time cannot be read.
    fn since(&self, date: &str) -> Told {
        match (&self.modified, headers::modified(date)) {
            (Some(modified), Some(date)) if modified.seconds <= date.seconds => Told::Same,
            (Some(_), Some(_)) => Told::Different,
            _ => Told::Unsaid,
        }
    }

    /// Whether the client has a part of this version. Either tag or time
    /// has to be the one that was sent, letter for letter.
    fn rest_of(&self, given: &str) -> Told {
        let sent = [
            self.tag.as_deref(),
            self.modified.as_ref().map(|m| m.written.as_str()),
        ];
        if sent.contains(&Some(given.trim())) {
            Told::Same
        } else {
            Told::Different
        }
    }
}

/// The version a request wants and no other, held against the one that is
/// there. A tag is believed before a time, which is not looked at where
/// there is a tag.
pub(super) fn only(version: &Version, headers: &HeaderMap) -> Told {
    let said = |name| text(headers, &name);
    match (said(IF_MATCH), said(IF_UNMODIFIED_SINCE)) {
        (Some(tags), _) => version.listed(tags, |tag| tag),
        (None, Some(date)) => version.since(date),
        (None, None) => Told::Unsaid,
    }
}

/// The version a request wants not to be there, by its tag.
pub(super) fn but(version: &Version, headers: &HeaderMap) -> Told {
    text(headers, &IF_NONE_MATCH).map_or(Told::Unsaid, |tags| {
        version.listed(tags, |tag| tag.strip_prefix("W/").unwrap_or(tag))
    })
}

/// Holds a request for a file against the version that is there.
fn held_against(version: &Version, headers: &HeaderMap, head_only: bool) -> answer::Asked {
    let said = |name| text(headers, &name);
    let held = match (but(version, headers), said(IF_MODIFIED_SINCE)) {
        (Told::Unsaid, Some(date)) => version.since(date),
        (told, _) => told,
    };
    answer::Asked {
        only: only(version, headers),
        held,
        rest_of: said(IF_RANGE).map_or(Told::Unsaid, |given| version.rest_of(given)),
        // What is said of a file is said of the whole of it.
        range: if head_only {
            Range::Whole
        } else {
            said(RANGE).map_or(Range::Whole, headers::range)
        },
    }
}

/// Answers a request for a file with its bytes, or with why not.
pub(super) async fn answer(
    listing: &Listing,
    entry: usize,
    asked: &HeaderMap,
    head_only: bool,
) -> Result<Reply, Failure> {
    let Some(file) = listing.entry(entry) else {
        return Ok(Reply::nothing_there());
    };
    let size = file.size();
    let version = Version::of(listing, entry);
    let answer = answer::to(held_against(&version, asked, head_only), size);
    let status = match answer {
        Answer::Whole => StatusCode::OK,
        Answer::Part { .. } => StatusCode::PARTIAL_CONTENT,
        Answer::Held => StatusCode::NOT_MODIFIED,
        Answer::Refused => StatusCode::PRECONDITION_FAILED,
        Answer::Outside => StatusCode::RANGE_NOT_SATISFIABLE,
    };
    let is = HeaderValue::from_static;
    let mut reply = Reply::new(status)
        // It is asked each time whether the file is still the same.
        .with(CACHE_CONTROL, is("no-cache"))
        .with(ACCEPT_RANGES, is("bytes"));
    reply = version.told_in(reply);
    let (offset, len) = match answer {
        Answer::Whole => (0, size),
        Answer::Part { offset, len } => {
            let range = format!("bytes {offset}-{}/{size}", offset + (len - 1));
            reply = ranged(reply, &range);
            (offset, len)
        }
        Answer::Held => return Ok(reply.without_length()),
        Answer::Refused => return Ok(reply),
        Answer::Outside => return Ok(ranged(reply, &format!("bytes */{size}"))),
    };
    let name = if file.path.is_empty() {
        listing.nested.tree().name()
    } else {
        listing.nested.name(entry)
    };
    reply = reply.with(CONTENT_TYPE, is(kind(name)));
    let digest = listing.known(entry).and_then(|known| known.digest);
    if let Some(FileDigest::Sha256(digest)) = digest
        && let Ok(digest) = HeaderValue::try_from(headers::repr_digest(&digest))
    {
        reply = reply.with(HeaderName::from_static("repr-digest"), digest);
    }
    if head_only || len == 0 {
        return Ok(reply.of_length(len));
    }
    let Some((source, own)) = listing.source(entry) else {
        return Ok(Reply::nothing_there());
    };
    let reader = source.open(own, offset, len).await?;
    let path = if file.path.is_empty() {
        name
    } else {
        &file.path
    };
    Ok(reply.body(Body::read(reader, len, path).await?))
}

fn ranged(reply: Reply, range: &str) -> Reply {
    match HeaderValue::try_from(range) {
        Ok(range) => reply.with(CONTENT_RANGE, range),
        Err(_) => reply,
    }
}

/// What a file is, by its name. It decides whether a browser shows the file
/// or saves it.
pub(super) fn kind(name: &str) -> &'static str {
    let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
    match ending.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "txt" | "md" | "log" | "toml" | "yaml" | "yml" | "ini" | "conf" | "sh" | "rs" | "py"
        | "c" | "h" | "go" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "json" | "map" => "application/json",
        "xml" => "application/xml",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "epub" => "application/epub+zip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/matroska",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "vtt" => "text/vtt; charset=utf-8",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "application/octet-stream",
    }
}
