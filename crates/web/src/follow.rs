//! Asking a server that answers with where to go instead.
//!
//! A registry keeps its files somewhere else, and sends whoever asks there
//! with an address that is a key by itself. So what proves who is asking is
//! said to the registry alone, and the address of the file is said to
//! nobody.

use model::place::Failure;
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Client, Response, StatusCode, Url};

/// How often one request may be sent on.
const MOST: usize = 10;

/// One request, wherever it leads.
pub(crate) struct Ask<'a> {
    pub client: &'a Client,
    pub url: &'a Url,
    /// Sent only to the origin of `url`.
    pub auth: Option<&'a HeaderValue>,
    /// Sent to every server.
    pub headers: HeaderMap,
    pub range: Option<(u64, u64)>,
    /// Whether the answer may come from another host.
    pub elsewhere: bool,
    /// What to say when the server sends the request somewhere odd.
    pub astray: &'static str,
}

/// Whether a request may go to `url`: over TLS, or to this machine.
pub(crate) fn allowed(url: &Url) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.has_host()
        && (url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))))
}

impl Ask<'_> {
    /// Sends the request, and gives the first answer that is not a place to
    /// go. `check` is shown every answer on the way.
    pub(crate) async fn send(
        self,
        check: impl Fn(&Response) -> Result<(), Failure>,
    ) -> Result<Response, Failure> {
        let public = self.url;
        let mut url = public.clone();
        for _ in 0..MOST {
            let mut request = self
                .client
                .get(url.clone())
                .headers(self.headers.clone())
                .header(header::ACCEPT_ENCODING, "identity");
            if url.origin() == public.origin()
                && let Some(auth) = self.auth
            {
                request = request.header(header::AUTHORIZATION, auth);
            }
            if let Some((first, last)) = self.range {
                request = request.header(header::RANGE, format!("bytes={first}-{last}"));
            }
            let response = request.send().await.map_err(|e| {
                Failure::Unreachable(format!(
                    "Cannot reach {public}. Check the connection: {}",
                    e.without_url()
                ))
            })?;
            check(&response)?;
            match response.status() {
                StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT => {
                    url = response
                        .headers()
                        .get(header::LOCATION)
                        .and_then(|to| to.to_str().ok())
                        .and_then(|to| url.join(to).ok())
                        .filter(|next| {
                            allowed(next)
                                && (next.origin() == url.origin()
                                    || self.elsewhere && next.scheme() == url.scheme())
                        })
                        .ok_or_else(|| Failure::Fatal(self.astray.into()))?;
                }
                _ => return Ok(response),
            }
        }
        Err(Failure::Fatal(self.astray.into()))
    }
}

/// Reads an answer whole, if it is no longer than `most`. `None` if it is.
pub(crate) async fn whole(mut response: Response, most: usize) -> Result<Option<Vec<u8>>, Failure> {
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len().saturating_add(chunk.len()) > most => return Ok(None),
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            Ok(None) => return Ok(Some(bytes)),
            Err(_) => {
                return Err(Failure::Unreachable(
                    "The answer was cut short. Check the connection and retry.".into(),
                ));
            }
        }
    }
}
