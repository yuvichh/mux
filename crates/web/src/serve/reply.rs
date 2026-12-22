//! What is sent back.

use hyper::body::{Body as HttpBody, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{
    ALLOW, CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue, RETRY_AFTER, WWW_AUTHENTICATE,
    X_CONTENT_TYPE_OPTIONS,
};
use hyper::{HeaderMap, StatusCode};
use model::place::{Arrived, Failure, Reader};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

pub(super) type Response = hyper::Response<Body>;

/// The first piece of a file that is read, so that the first bytes are on
/// their way soon from a place that is far away or slow.
const FIRST_PIECE: u32 = 64 * 1024;

/// The largest piece. Each is twice the one before it up to this.
const LARGEST_PIECE: u32 = 1024 * 1024;

/// How many pieces are read ahead of what has been sent.
const AHEAD: usize = 2;

/// The most that is read of what comes with a request. It is only ever a
/// few lines that say which properties are wanted.
const MOST_ASKED: usize = 64 * 1024;

/// An answer that is being put together.
#[derive(Debug)]
pub(super) struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    /// How many bytes the body has, which is said also where it is left out.
    len: Option<u64>,
    body: Body,
}

impl Reply {
    pub(super) fn new(status: StatusCode) -> Self {
        let mut headers = HeaderMap::new();
        // A file is what it is said to be, and never run as something else.
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        Self {
            status,
            headers,
            len: Some(0),
            body: Body::Rest(None),
        }
    }

    pub(super) fn with(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.insert(name, value);
        self
    }

    /// Says `len` without a body, as `HEAD` is answered.
    pub(super) fn of_length(mut self, len: u64) -> Self {
        self.len = Some(len);
        self
    }

    /// Says nothing of a length, where there is no body to have one.
    pub(super) fn without_length(mut self) -> Self {
        self.len = None;
        self
    }

    pub(super) fn body(mut self, body: Body) -> Self {
        self.len = Some(body.left());
        self.body = body;
        self
    }

    /// Text of a kind.
    pub(super) fn written(status: StatusCode, kind: &'static str, text: String) -> Self {
        Self::new(status)
            .with(CONTENT_TYPE, HeaderValue::from_static(kind))
            .body(Body::Rest(Some(text.into())))
    }

    /// A sentence for a person.
    pub(super) fn text(status: StatusCode, text: &str) -> Self {
        Self::written(status, "text/plain; charset=utf-8", format!("{text}\n"))
    }

    pub(super) fn nothing_there() -> Self {
        Self::text(StatusCode::NOT_FOUND, "There is nothing here.")
    }

    pub(super) fn log_in() -> Self {
        let asks = HeaderValue::from_static(r#"Basic realm="mux", charset="UTF-8""#);
        Self::text(
            StatusCode::UNAUTHORIZED,
            "Give the name and the password that mux serve was started with.",
        )
        .with(WWW_AUTHENTICATE, asks)
    }

    /// The methods there are. `DAV: 1` is what a file manager looks for, and
    /// says by leaving out the `2` that there are no locks, so that it opens
    /// the place to be read only.
    pub(super) fn what_is_possible(status: StatusCode) -> Self {
        let is = HeaderValue::from_static;
        Self::new(status)
            .with(ALLOW, is("OPTIONS, GET, HEAD, PROPFIND"))
            .with(HeaderName::from_static("dav"), is("1"))
            .with(HeaderName::from_static("ms-author-via"), is("DAV"))
    }

    /// Says that a file could not be read. What went wrong is for whoever
    /// runs the server: it may name folders of this machine.
    pub(super) fn failed(failure: &Failure) -> Self {
        match failure {
            Failure::Absent(_) => Self::nothing_there(),
            Failure::Changed(_) => Self::text(
                StatusCode::SERVICE_UNAVAILABLE,
                "This file is being changed. Try again.",
            )
            .with(RETRY_AFTER, HeaderValue::from_static("1")),
            Failure::Unreachable(_) | Failure::Corrupt(_) => Self::text(
                StatusCode::BAD_GATEWAY,
                "The place this file is kept did not give it. Try again.",
            ),
            Failure::Fatal(_) => Self::text(
                StatusCode::INTERNAL_SERVER_ERROR,
                "This file cannot be read. mux says why where it is running.",
            ),
        }
    }

    pub(super) fn finish(self, head: bool) -> Response {
        let mut response = Response::new(if head { Body::Rest(None) } else { self.body });
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers;
        if let Some(len) = self.len {
            response.headers_mut().insert(CONTENT_LENGTH, len.into());
        }
        response
    }
}

/// The bytes of an answer.
#[derive(Debug)]
pub(super) enum Body {
    /// All that is left, if anything is.
    Rest(Option<Bytes>),
    /// Pieces that are read as they are sent.
    Pieces {
        first: Option<Bytes>,
        rest: mpsc::Receiver<Result<Bytes, Failure>>,
        left: u64,
    },
}

impl Body {
    /// The next `len` bytes of `reader`, which was opened for them. The
    /// first of them are read here, so that a file that cannot be read is
    /// said to be one, and not begun and broken off. `path` is for the one
    /// who runs the server, if reading fails later.
    pub(super) async fn read(
        reader: Box<dyn Reader>,
        len: u64,
        path: &str,
    ) -> Result<Self, Failure> {
        let mut reading = Reading {
            reader,
            left: len,
            piece: FIRST_PIECE,
        };
        let first = reading.next().await?;
        if reading.left == 0 {
            return Ok(Self::Rest(Some(first)));
        }
        let (sender, rest) = mpsc::channel(AHEAD);
        let path = path.to_owned();
        tokio::spawn(async move {
            while reading.left > 0 {
                let piece = tokio::select! {
                    piece = reading.next() => piece,
                    // The client is gone.
                    () = sender.closed() => return,
                };
                if let Err(failure) = &piece {
                    tracing::warn!("sending /{path} was cut short: {failure}");
                }
                let last = piece.is_err();
                if sender.send(piece).await.is_err() || last {
                    return;
                }
            }
        });
        Ok(Self::Pieces {
            first: Some(first),
            rest,
            left: len,
        })
    }

    fn left(&self) -> u64 {
        match self {
            Self::Rest(rest) => rest.as_ref().map_or(0, |rest| rest.len() as u64),
            Self::Pieces { left, .. } => *left,
        }
    }
}

/// A file that is read a piece at a time.
struct Reading {
    reader: Box<dyn Reader>,
    left: u64,
    piece: u32,
}

impl Reading {
    async fn next(&mut self) -> Result<Bytes, Failure> {
        let len = u32::try_from(self.left).map_or(self.piece, |left| left.min(self.piece));
        let bytes = self.reader.read(len, &Arrived::default()).await?;
        self.left -= u64::from(len);
        self.piece = (self.piece * 2).min(LARGEST_PIECE);
        Ok(bytes.into())
    }
}

impl HttpBody for Body {
    type Data = Bytes;
    type Error = Failure;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Failure>>> {
        match &mut *self {
            Self::Rest(rest) => Poll::Ready(rest.take().map(|rest| Ok(Frame::data(rest)))),
            Self::Pieces { first, rest, left } => {
                let next = match first.take() {
                    Some(first) => Some(Ok(first)),
                    None => std::task::ready!(rest.poll_recv(context)),
                };
                Poll::Ready(next.map(|piece| {
                    let piece = piece?;
                    *left = left.saturating_sub(piece.len() as u64);
                    Ok(Frame::data(piece))
                }))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.left() == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left())
    }
}

/// Reads what came with a request and does nothing with it, so that the
/// connection can carry the next one. Returns whether it was no more than a
/// request may bring.
pub(super) async fn read_past(mut body: Incoming) -> bool {
    let mut left = MOST_ASKED;
    let mut next = async || std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
    while let Some(Ok(frame)) = next().await {
        let len = frame.data_ref().map_or(0, Bytes::len);
        let Some(rest) = left.checked_sub(len) else {
            return false;
        };
        left = rest;
    }
    true
}
