//! Requests that are made again when a store did not take them.
//!
//! A store of objects answers now and then that it is busy or has met with a
//! fault, and a connection breaks now and then. Whoever asks is expected to
//! ask again. When, and how often, is decided in [`model::retry`].
//!
//! Every request that is made here can be made twice without harm. An
//! object, or a part of one, is put in place of itself. Of an upload that
//! is begun twice the first is never finished, which is as if it had been
//! cut off.

use futures_util::stream;
use http::{Request, Response, StatusCode, header};
use model::retry::{self, Met, Trouble};
use opendal::raw::Operation;
use opendal::{Buffer, HttpBody, HttpTransport};
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How much shorter every wait is in the tests.
const SHORTER: u64 = if cfg!(test) { 200 } else { 1 };

/// A way to a store on which a request is made again if it goes wrong for
/// no fault of its own.
pub(crate) struct Patient<T> {
    way: T,
    /// Whether the store has answered yet.
    answered: AtomicBool,
}

impl<T: HttpTransport> Patient<T> {
    pub(crate) fn new(way: T) -> Self {
        Self {
            way,
            answered: AtomicBool::new(false),
        }
    }

    /// Makes a request once. The bytes of a file are given on as they
    /// arrive. Any other answer is short, and is waited for to its end.
    async fn once(
        &self,
        request: Request<Buffer>,
        reads: bool,
    ) -> opendal::Result<Response<HttpBody>> {
        let answer = self.way.fetch(request).await?;
        self.answered.store(true, Ordering::Relaxed);
        if reads {
            return Ok(answer);
        }
        let (parts, mut body) = answer.into_parts();
        let body = body.to_buffer().await?;
        let size = body.len() as u64;
        let body = HttpBody::new(stream::iter([Ok(body)]), Some(size));
        Ok(Response::from_parts(parts, body))
    }
}

impl<T: HttpTransport> HttpTransport for Patient<T> {
    async fn fetch(&self, request: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let reads = matches!(request.extensions().get(), Some(Operation::Read));
        let (parts, body) = request.into_parts();
        let mut tried = 0;
        loop {
            let request = Request::from_parts(parts.clone(), body.clone());
            let answer = self.once(request, reads).await;
            let Some((trouble, said)) = trouble(&answer) else {
                return answer;
            };
            let connected = answer.as_ref().err().is_none_or(was_connected);
            let met = Met {
                trouble,
                reads,
                reached: connected || self.answered.load(Ordering::Relaxed),
                tried,
            };
            let Some(wait) = retry::again(met, said) else {
                return answer;
            };
            tokio::time::sleep(Duration::from_millis(wait / SHORTER)).await;
            tried += 1;
        }
    }
}

/// What is wrong with an answer, if it is something that another try may
/// put right, and how many seconds the store says to wait before that.
fn trouble(answer: &opendal::Result<Response<HttpBody>>) -> Option<(Trouble, Option<u64>)> {
    let answer = match answer {
        Ok(answer) => answer,
        Err(e) => return e.is_temporary().then_some((Trouble::Cut, None)),
    };
    let trouble = match answer.status() {
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => Trouble::Busy,
        StatusCode::INTERNAL_SERVER_ERROR
        | StatusCode::BAD_GATEWAY
        | StatusCode::GATEWAY_TIMEOUT => Trouble::Broken,
        _ => return None,
    };
    Some((trouble, seconds(answer.headers())))
}

/// How many seconds a server says to wait. It may also give a time of day,
/// which none of the stores does.
pub(crate) fn seconds(headers: &http::HeaderMap) -> Option<u64> {
    let said = headers.get(header::RETRY_AFTER)?;
    said.to_str().ok()?.trim().parse().ok()
}

/// Whether there was a connection before a request failed.
fn was_connected(error: &opendal::Error) -> bool {
    let sent = error.source().and_then(<dyn Error>::downcast_ref);
    sent.is_none_or(|e: &reqwest::Error| !e.is_connect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal_http_transport_reqwest::ReqwestTransport;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    /// Answers every request the same, and counts them.
    struct Same(u16, Arc<AtomicUsize>);

    impl HttpTransport for Same {
        fn fetch(
            &self,
            _: Request<Buffer>,
        ) -> impl Future<Output = opendal::Result<Response<HttpBody>>> {
            self.1.fetch_add(1, Ordering::Relaxed);
            let body = HttpBody::new(stream::iter([Ok(Buffer::from("why"))]), Some(3));
            std::future::ready(Ok(Response::builder().status(self.0).body(body).unwrap()))
        }
    }

    /// Asks a server that is not there, and counts how often.
    struct Nobody(ReqwestTransport, Arc<AtomicUsize>);

    impl HttpTransport for Nobody {
        async fn fetch(&self, request: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
            self.1.fetch_add(1, Ordering::Relaxed);
            self.0.fetch(request).await
        }
    }

    fn request(to: &str, operation: Operation) -> Request<Buffer> {
        let request = Request::get(to).extension(operation);
        request.body(Buffer::new()).unwrap()
    }

    #[tokio::test]
    async fn a_request_is_made_again_only_if_that_may_help() {
        for (status, operation, times) in [
            (200, Operation::Write, 1),
            (404, Operation::Stat, 1),
            (403, Operation::List, 1),
            (507, Operation::Write, 1),
            (500, Operation::Write, 6),
            (503, Operation::Delete, 6),
            (429, Operation::List, 6),
            (502, Operation::Read, 6),
            // The engine is told that the store is busy.
            (503, Operation::Read, 1),
        ] {
            let asked = Arc::default();
            let way = Patient::new(Same(status, Arc::clone(&asked)));
            let answer = way.fetch(request("http://box/", operation)).await.unwrap();
            assert_eq!(asked.load(Ordering::Relaxed), times, "{status} {operation}");
            // What the store said in the end is what the caller is told.
            assert_eq!(answer.status(), status);
            let said = answer.into_body().to_buffer().await.unwrap();
            assert_eq!(said.to_vec(), b"why");
        }
    }

    /// An address with nobody behind it is said at once, and a store that
    /// goes away in the middle of a copy is waited for.
    #[tokio::test]
    async fn only_a_store_that_was_there_is_waited_for() {
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", unused.local_addr().unwrap());
        drop(unused);
        let client = web::client(&web::Options::default()).unwrap();
        let asked = Arc::default();
        let nobody = Nobody(ReqwestTransport::new(client), Arc::clone(&asked));
        let way = Patient::new(nobody);
        assert!(way.fetch(request(&url, Operation::Write)).await.is_err());
        assert_eq!(asked.swap(0, Ordering::Relaxed), 1);

        way.answered.store(true, Ordering::Relaxed);
        assert!(way.fetch(request(&url, Operation::Write)).await.is_err());
        assert_eq!(asked.load(Ordering::Relaxed), 6);
    }
}
