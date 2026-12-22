//! Sending a file to a web address, with one `PUT`.

use futures_util::stream;
use model::place::{Arrived, Failure, Reader, Source};
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Body, StatusCode, Url};
use std::sync::Arc;

/// How many bytes are read from the source at a time.
const PIECE: u64 = 1024 * 1024;

/// A web address that a file is sent to.
#[derive(Clone)]
pub struct Upload(Url);

// What follows `?` is what lets whoever has the address write there.
impl std::fmt::Display for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut shown = self.0.clone();
        shown.set_query(None);
        shown.set_fragment(None);
        shown.fmt(f)
    }
}

impl std::fmt::Debug for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Upload({self})")
    }
}

impl Upload {
    /// Where a file called `name` goes, sent to `address`: to the address
    /// itself, or under its own name if the path ends with a `/`.
    ///
    /// # Errors
    ///
    /// Returns a failure if `address` is not a web address.
    pub fn to(address: &str, name: &str) -> Result<Self, Failure> {
        let not_one = || Failure::Fatal("The destination is not a web address.".into());
        let mut url = Url::parse(address).map_err(|_| not_one())?;
        if url.path().ends_with('/') {
            let mut path = url.path_segments_mut().map_err(|()| not_one())?;
            path.pop_if_empty().push(name);
        }
        Ok(Self(url))
    }

    /// Sends the first file of `source`, which has `size` bytes, as it is
    /// read. `sent` is told of each piece as it goes.
    ///
    /// # Errors
    ///
    /// Returns a failure if the source cannot be read, or if the server
    /// cannot be reached or does not take the file.
    pub async fn send(
        &self,
        source: Arc<dyn Source>,
        size: u64,
        sent: impl Fn(u64) + Send + Sync + 'static,
    ) -> Result<(), Failure> {
        // Not sent on elsewhere: what has been sent cannot be sent again.
        let client = crate::client_with_redirects(
            &crate::Options::default(),
            reqwest::redirect::Policy::none(),
        )?;
        let mut request = client.put(self.0.clone()).header(CONTENT_LENGTH, size);
        // A server is told of a failure to read by the connection, and this
        // is where the reason is kept meanwhile.
        let lost = Arc::new(std::sync::Mutex::new(None));
        if size > 0 {
            let reader = source.open(0, 0, size).await?;
            let state = (reader, size, sent, lost.clone());
            request = request.body(Body::wrap_stream(stream::try_unfold(state, piece)));
        }
        let answer = request.send().await;
        let lost = lost.lock().ok().and_then(|mut lost| lost.take());
        if let Some(why) = lost {
            return Err(why);
        }
        let answer = answer.map_err(|e| {
            let e = e.without_url();
            Failure::Unreachable(format!("{self} did not take the file: {e}"))
        })?;
        match answer.status() {
            status if status.is_success() => Ok(()),
            status if status.is_redirection() => Err(Failure::Fatal(format!(
                "{self} answered {status}, which sends the file somewhere else. Give the \
                 address that takes it."
            ))),
            status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
                Err(Failure::Fatal(format!(
                    "{self} answered {status}. mux sends no login to a web address: give one \
                     that is signed, and that has not run out."
                )))
            }
            status
                if status.is_server_error() && status != StatusCode::NOT_IMPLEMENTED
                    || matches!(
                        status,
                        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                    ) =>
            {
                Err(Failure::Unreachable(format!(
                    "{self} answered {status}. Try again later."
                )))
            }
            status => Err(Failure::Fatal(format!(
                "{self} answered {status}: it does not take files with PUT there."
            ))),
        }
    }
}

type Lost = Arc<std::sync::Mutex<Option<Failure>>>;

async fn piece<F: Fn(u64)>(
    (mut reader, left, sent, lost): (Box<dyn Reader>, u64, F, Lost),
) -> Result<Option<(Vec<u8>, (Box<dyn Reader>, u64, F, Lost))>, std::io::Error> {
    if left == 0 {
        return Ok(None);
    }
    let len = left.min(PIECE);
    let read = u32::try_from(len).unwrap_or(u32::MAX);
    match reader.read(read, &Arrived::default()).await {
        Ok(bytes) => {
            sent(len);
            Ok(Some((bytes, (reader, left - len, sent, lost))))
        }
        Err(why) => {
            let said = why.to_string();
            if let Ok(mut lost) = lost.lock() {
                *lost = Some(why);
            }
            Err(std::io::Error::other(said))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_goes_to_the_address_or_under_its_name_and_the_key_is_not_shown() {
        for (address, sent_to) in [
            (
                "https://a.io/up/x.bin?sig=key#part",
                "https://a.io/up/x.bin",
            ),
            ("https://a.io/up/?sig=key", "https://a.io/up/a%20%23b"),
            ("https://a.io", "https://a.io/a%20%23b"),
        ] {
            let upload = Upload::to(address, "a #b").unwrap();
            assert_eq!(upload.to_string(), sent_to);
            assert!(!format!("{upload:?}").contains("key"));
            let query = address.contains('?').then_some("sig=key");
            assert_eq!(upload.0.query(), query);
        }
        assert!(Upload::to("no address", "a").is_err());
    }
}
