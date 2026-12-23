//! Requests that carry a file.
//!
//! How long one takes depends on the file and on the link, and nobody knows
//! either beforehand. So such a request is not given a time. It is given up
//! when nothing moves any more: when no byte of it leaves for a while, or
//! when all of them have left and the server does not answer.

use bytes::{Buf, Bytes};
use http_body::{Body, Frame, SizeHint};
use model::place::{Arrived, Failure};
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Client, IntoUrl, Method, Request, RequestBuilder, Response};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::time::Instant;

/// How long no byte may leave while there are some left to send.
const STUCK: Duration = Duration::from_secs(60);
/// How long a server may take to answer once it was sent everything. Some
/// put a large file together, or look through it, before they do.
const SILENT: Duration = Duration::from_mins(5);
/// How often a request is looked at to see whether it moves.
const WATCH: Duration = Duration::from_secs(1);
/// The most bytes that are handed to the network at once, and so counted
/// at once.
const PIECE: usize = 64 * 1024;

/// Sends requests that carry files.
#[derive(Debug, Clone)]
pub struct Sender {
    client: Client,
    stuck: Duration,
    silent: Duration,
}

/// Why a request got no answer.
#[derive(Debug)]
pub enum Unsent {
    /// It could not be made, or the connection was lost.
    Failed(reqwest::Error),
    /// Nothing moved for this long.
    Stuck(Duration),
}

impl std::fmt::Display for Unsent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(e) => e.fmt(f),
            Self::Stuck(time) => write!(f, "nothing moved for {} seconds", time.as_secs()),
        }
    }
}

impl std::error::Error for Unsent {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Failed(e) => e.source(),
            Self::Stuck(_) => None,
        }
    }
}

impl Sender {
    /// One that follows no redirect: what has been sent cannot be sent
    /// again.
    ///
    /// # Errors
    ///
    /// Returns a failure if TLS cannot be set up.
    pub fn new() -> Result<Self, Failure> {
        let options = crate::Options {
            // Here it would be the time a request has in all.
            read_timeout: None,
            ..crate::Options::default()
        };
        let none = reqwest::redirect::Policy::none();
        Ok(Self {
            client: crate::client_with_redirects(&options, none)?,
            stuck: STUCK,
            silent: SILENT,
        })
    }

    /// Begins a request.
    pub fn request(&self, method: Method, url: impl IntoUrl) -> RequestBuilder {
        self.client.request(method, url)
    }

    /// Makes `request`, whichever client it was begun with, and gives the
    /// answer once it begins. `sent` counts the bytes as they leave.
    ///
    /// # Errors
    ///
    /// Returns why there is no answer.
    pub async fn send(
        &self,
        request: RequestBuilder,
        sent: Option<&Arc<Arrived>>,
    ) -> Result<Response, Unsent> {
        let request = request.build().map_err(failed)?;
        self.make(request, sent).await
    }

    async fn make(
        &self,
        mut request: Request,
        sent: Option<&Arc<Arrived>>,
    ) -> Result<Response, Unsent> {
        let moved = Arc::<Moved>::default();
        let length = request.headers().get(CONTENT_LENGTH);
        let length = length.and_then(|length| length.to_str().ok()?.parse().ok());
        match request.body_mut().take() {
            Some(body) if !body.is_end_stream() => {
                let leaving = Leaving {
                    body,
                    length,
                    next: Bytes::new(),
                    moved: Arc::clone(&moved),
                    sent: sent.cloned(),
                };
                *request.body_mut() = Some(reqwest::Body::wrap(leaving));
            }
            body => {
                *request.body_mut() = body;
                moved.all.store(true, Ordering::Relaxed);
            }
        }
        let answer = self.client.execute(request);
        tokio::pin!(answer);
        let (mut before, mut since) = (moved.now(), Instant::now());
        let often = WATCH.min(self.stuck);
        loop {
            if let Ok(answer) = tokio::time::timeout(often, &mut answer).await {
                return answer.map_err(failed);
            }
            let now = moved.now();
            if now != before {
                (before, since) = (now, Instant::now());
            }
            let (_, all) = now;
            let patience = if all { self.silent } else { self.stuck };
            if since.elapsed() >= patience {
                return Err(Unsent::Stuck(patience));
            }
        }
    }
}

/// An address may be a secret, and is left out.
fn failed(error: reqwest::Error) -> Unsent {
    Unsent::Failed(error.without_url())
}

/// What has left of one request.
#[derive(Debug, Default)]
struct Moved {
    bytes: Arrived,
    all: AtomicBool,
}

impl Moved {
    fn now(&self) -> (u64, bool) {
        (self.bytes.so_far(), self.all.load(Ordering::Relaxed))
    }
}

/// What a request carries, counted as it leaves.
struct Leaving {
    body: reqwest::Body,
    /// How many bytes the request says it carries, if it does.
    length: Option<u64>,
    /// What was read of `body` and has not left.
    next: Bytes,
    moved: Arc<Moved>,
    sent: Option<Arc<Arrived>>,
}

impl Body for Leaving {
    type Data = Bytes;
    type Error = reqwest::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, reqwest::Error>>> {
        while self.next.is_empty() {
            let Some(frame) = ready!(Pin::new(&mut self.body).poll_frame(cx)) else {
                self.moved.all.store(true, Ordering::Relaxed);
                return Poll::Ready(None);
            };
            match frame.map(Frame::into_data) {
                Ok(Ok(data)) => self.next = data,
                Ok(Err(other)) => return Poll::Ready(Some(Ok(other))),
                Err(e) => return Poll::Ready(Some(Err(e))),
            }
        }
        let piece = self.next.remaining().min(PIECE);
        self.moved.bytes.add(piece);
        if let Some(sent) = &self.sent {
            sent.add(piece);
        }
        let piece = self.next.split_to(piece);
        // Whoever knows the length does not ask again, and a body that is
        // made as it leaves does not know that it is over.
        let is_all = self.length == Some(self.moved.bytes.so_far());
        if is_all || self.is_end_stream() {
            self.moved.all.store(true, Ordering::Relaxed);
        }
        Poll::Ready(Some(Ok(Frame::data(piece))))
    }

    fn is_end_stream(&self) -> bool {
        self.next.is_empty() && self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let (body, next) = (self.body.size_hint(), self.next.len() as u64);
        let mut size = SizeHint::new();
        if let Some(most) = body.upper() {
            size.set_upper(most.saturating_add(next));
        }
        size.set_lower(body.lower().saturating_add(next));
        size
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::Body;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// More than any system keeps of what was sent and not taken.
    const SIZE: usize = 32 * 1024 * 1024;

    /// What is sent, and one that sends it and does not wait for long.
    fn hasty() -> (Vec<u8>, Sender) {
        let mut bytes = vec![0; SIZE];
        for (at, some) in bytes.chunks_mut(1000).enumerate() {
            some.fill(u8::try_from(at % 251).unwrap());
        }
        let sender = Sender {
            stuck: Duration::from_millis(400),
            silent: Duration::from_millis(1600),
            ..Sender::new().unwrap()
        };
        (bytes, sender)
    }

    /// Takes a connection, and the head of the request on it.
    async fn head(listener: &TcpListener) -> (TcpStream, String) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
        (stream, head)
    }

    /// A request is waited for as long as its bytes leave, however long that
    /// is, and then for the answer. The bytes count long before it comes.
    #[tokio::test]
    async fn a_slow_request_is_waited_for_as_long_as_it_moves() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        let (bytes, sender) = hasty();
        let sent = Arc::<Arrived>::default();
        let request = sender.request(Method::PUT, url).body(bytes.clone());
        let counted = Arc::clone(&sent);
        let began = Instant::now();
        let asking = tokio::spawn(async move { sender.send(request, Some(&counted)).await });

        let (mut stream, head) = head(&listener).await;
        assert!(head.contains(&format!("content-length: {SIZE}")), "{head}");
        let mut taken = vec![0; SIZE];
        for (at, some) in taken.chunks_mut(SIZE / 8).enumerate() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stream.read_exact(some).await.unwrap();
            assert!(sent.so_far() >= ((at + 1) * (SIZE / 8)) as u64);
        }
        assert!(taken == bytes, "what arrives is what was sent");
        assert_eq!(sent.so_far(), SIZE as u64);
        tokio::time::sleep(Duration::from_millis(600)).await;
        let answer = b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n";
        stream.write_all(answer).await.unwrap();
        assert_eq!(asking.await.unwrap().unwrap().status(), 201);
        assert!(began.elapsed() > Duration::from_millis(1400));
    }

    /// Also what is sent piece by piece, with its length said beforehand, has
    /// all left at some time. The answer is then waited for as it is of any
    /// other.
    #[tokio::test]
    async fn an_answer_is_waited_for_once_every_piece_has_left() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        let (_, sender) = hasty();
        let pieces = ["01234", "56789"].map(Ok::<_, std::io::Error>);
        let request = sender
            .request(Method::PUT, url)
            .header(CONTENT_LENGTH, 10)
            .body(Body::wrap_stream(futures_util::stream::iter(pieces)));
        let asking = tokio::spawn(async move { sender.send(request, None).await });
        let (mut stream, _) = head(&listener).await;
        let mut taken = [0; 10];
        stream.read_exact(&mut taken).await.unwrap();
        assert_eq!(&taken, b"0123456789");
        tokio::time::sleep(Duration::from_millis(900)).await;
        let answer = b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n";
        stream.write_all(answer).await.unwrap();
        assert_eq!(asking.await.unwrap().unwrap().status(), 201);
    }

    /// One that has stopped is given up: soon if there is more to send, and
    /// later if there is not.
    #[tokio::test]
    async fn a_request_that_does_not_move_is_given_up() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        let (bytes, sender) = hasty();
        for (body, patience) in [(bytes, 400), (vec![1; 10], 1600), (Vec::new(), 1600)] {
            let request = sender.request(Method::PUT, &url).body(body);
            let began = Instant::now();
            let (kept, given_up) = tokio::join!(head(&listener), sender.send(request, None));
            let patience = Duration::from_millis(patience);
            assert!(matches!(given_up, Err(Unsent::Stuck(time)) if time == patience));
            assert!(began.elapsed() >= patience);
            drop(kept);
        }
    }
}
