//! The way to a store of objects, on which what is sent has the time it
//! needs, and is counted as it leaves.

use futures_util::{TryStreamExt, stream};
use http::{Request, Response};
use model::place::{Arrived, Failure};
use opendal::{Buffer, Error, ErrorKind, HttpBody, HttpTransport};
use opendal_http_transport_reqwest::ReqwestTransport;
use std::sync::Arc;
use web::{Sender, Unsent};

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
        if request.body().is_empty() {
            return self.way.fetch(request).await;
        }
        let (parts, body) = request.into_parts();
        let pieces = stream::iter(body.map(Ok::<_, std::convert::Infallible>));
        let request = self
            .sender
            .request(parts.method, parts.uri.to_string())
            .headers(parts.headers)
            .body(reqwest::Body::wrap_stream(pieces));
        let mut answer = self
            .sender
            .send(request, Some(&self.sent))
            .await
            .map_err(failed)?;
        let mut response = Response::builder().status(answer.status());
        if let Some(headers) = response.headers_mut() {
            std::mem::swap(headers, answer.headers_mut());
        }
        let said = answer.bytes_stream();
        let said = said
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
            .with_temporary(!e.is_builder())
            .set_source(e),
        stuck @ Unsent::Stuck(_) => {
            Error::new(ErrorKind::Unexpected, stuck.to_string()).with_temporary(true)
        }
    }
}
