//! The way to a store of objects, on which what is sent has the time it
//! needs. It is counted as it leaves, and so is what the store answers: as
//! long as the count goes up, something is going on.

use bytes::Bytes;
use futures_util::TryStreamExt;
use futures_util::stream::{self, BoxStream};
use http::{Request, Response};
use model::place::{Arrived, Failure};
use opendal::{Buffer, Error, ErrorKind, HttpBody, HttpTransport};
use opendal_http_transport_reqwest::ReqwestTransport;
use std::convert::Infallible;
use std::sync::Arc;
use web::{Sender, Unsent};

/// What a request carries that is not all here when it is made. It goes with
/// the request, whose own body is empty.
#[derive(Clone)]
pub(crate) struct Following {
    size: u64,
    /// Gives them as often as they are asked for.
    pieces: Arc<dyn Fn() -> Pieces + Send + Sync>,
}

type Pieces = BoxStream<'static, Result<Bytes, Failure>>;

impl Following {
    pub(crate) fn new(size: u64, pieces: impl Fn() -> Pieces + Send + Sync + 'static) -> Self {
        let pieces = Arc::new(pieces);
        Self { size, pieces }
    }

    /// The bytes from the first on.
    pub(crate) fn pieces(&self) -> Pieces {
        (self.pieces)()
    }

    /// How many bytes there are going to be.
    pub(crate) fn size(&self) -> u64 {
        self.size
    }
}

pub(crate) struct Counting {
    way: ReqwestTransport,
    sender: Sender,
    sent: Arc<Arrived>,
}

impl Counting {
    /// `client` asks for what is not sent.
    pub(crate) fn new(client: reqwest::Client, sent: Arc<Arrived>) -> Result<Self, Failure> {
        Ok(Self {
            way: ReqwestTransport::new(client),
            sender: Sender::new()?,
            sent,
        })
    }
}

impl HttpTransport for Counting {
    async fn fetch(&self, request: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let following = request.extensions().get::<Following>();
        let pieces = match following {
            Some(following) => reqwest::Body::wrap_stream(following.pieces()),
            None if request.body().is_empty() => return self.way.fetch(request).await,
            None => {
                let body = request.body().clone();
                reqwest::Body::wrap_stream(stream::iter(body.map(Ok::<_, Infallible>)))
            }
        };
        let (parts, _) = request.into_parts();
        let request = self
            .sender
            .request(parts.method, parts.uri.to_string())
            .headers(parts.headers)
            .body(pieces);
        let mut answer = self
            .sender
            .send(request, Some(&self.sent))
            .await
            .map_err(failed)?;
        let mut response = Response::builder().status(answer.status());
        if let Some(headers) = response.headers_mut() {
            std::mem::swap(headers, answer.headers_mut());
        }
        // A store that takes long to put an object together sends a space
        // now and then, to say that it is still at it.
        let sent = Arc::clone(&self.sent);
        let said = answer.bytes_stream();
        let said = said
            .inspect_ok(move |bytes| sent.add(bytes.len()))
            .map_ok(Buffer::from)
            .map_err(|e| failed(Unsent::Failed(e.without_url())));
        let said = HttpBody::new(said, None);
        response
            .body(said)
            .map_err(|e| Error::new(ErrorKind::Unexpected, "read http response").set_source(e))
    }
}

fn failed(why: Unsent) -> Error {
    match why {
        Unsent::Failed(e) => Error::new(ErrorKind::Unexpected, "send http request")
            .with_temporary(!e.is_builder() && !lacked_bytes(&e))
            .set_source(e),
        stuck @ Unsent::Stuck(_) => {
            Error::new(ErrorKind::Unexpected, stuck.to_string()).with_temporary(true)
        }
    }
}

/// Whether what a request was to carry did not come. It is made again only
/// by whoever knows when that is there.
fn lacked_bytes(error: &reqwest::Error) -> bool {
    let first: &(dyn std::error::Error + 'static) = error;
    std::iter::successors(Some(first), |error| error.source())
        .any(<dyn std::error::Error>::is::<Failure>)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal::raw::oio::ReadStream;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Takes ten bytes, says at once that it will answer, and does so space
    /// by space.
    async fn slow(listener: TcpListener) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"0123456789") {
            assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
        }
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n";
        stream.write_all(head).await.unwrap();
        for piece in [" ", " ", " ", " ", "done"] {
            tokio::time::sleep(Duration::from_millis(20)).await;
            stream.write_all(piece.as_bytes()).await.unwrap();
        }
    }

    #[tokio::test]
    async fn an_answer_that_takes_long_counts_as_it_comes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let serving = tokio::spawn(slow(listener));
        let sent = Arc::<Arrived>::default();
        let client = web::client(&web::Options::default()).unwrap();
        let way = Counting::new(client, Arc::clone(&sent)).unwrap();
        let request = Request::post(url).header("content-length", 10);
        let request = request.body(Buffer::from("0123456789")).unwrap();
        let mut answer = way.fetch(request).await.unwrap().into_body();
        let mut counts = vec![sent.so_far()];
        loop {
            let piece = answer.read().await.unwrap();
            if piece.is_empty() {
                break;
            }
            counts.push(counts[counts.len() - 1] + piece.len() as u64);
            assert_eq!(sent.so_far(), counts[counts.len() - 1]);
        }
        assert_eq!((counts[0], sent.so_far()), (10, 18));
        assert!(counts.len() > 2, "{counts:?}");
        serving.await.unwrap();
    }
}
