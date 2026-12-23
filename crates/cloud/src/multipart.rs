//! Uploads in parts, to S3 and to stores that speak as it does.
//!
//! `OpenDAL` sends an object in parts as well, but it takes the bytes in
//! order and numbers the parts itself. Here each part is sent under its own
//! number, whenever it is there, and an upload that was begun by an earlier
//! run is carried on with. The key that signs the parts signs addresses for
//! others too: what `OpenDAL` makes for Google has the name of the object in
//! it as it is, and leads nowhere if that has a space or a `#` in it.

use crate::sent::Following;
use http::{Method, Request, header, request};
use model::retry::{self, Met, Trouble};
use opendal::raw::{Operation, percent_encode_path};
use opendal::{Buffer, Error, ErrorKind, HttpTransporter};
use reqsign_core::{Context, Env, OsEnv, Signer, StaticEnv};
use reqsign_file_read_tokio::TokioFileRead;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// What a key is asked for that is to write to a bucket of Google's.
pub(crate) const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_write";

/// Who signs the requests, and how.
#[derive(Clone)]
pub(crate) enum Keys {
    /// Nobody: the bucket is open to everyone.
    None,
    Amazon(Signer<reqsign_aws_v4::Credential>),
    Google(Signer<reqsign_google::Credential>),
}

/// A bucket that takes objects in parts.
#[derive(Clone)]
pub(crate) struct Multipart {
    transport: HttpTransporter,
    keys: Keys,
    /// Where the bucket is, without a `/` at the end.
    address: String,
    /// What the name of a header begins with that the store keeps with the
    /// object.
    kept_as: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Begun {
    upload_id: String,
}

#[derive(Serialize)]
#[serde(rename = "CompleteMultipartUpload", rename_all = "PascalCase")]
struct Together<'a> {
    part: Vec<Part<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Part<'a> {
    part_number: u64,
    #[serde(rename = "ETag")]
    tag: &'a str,
}

/// What the store says once it has put an object together, or why it did
/// not. It may say so after it answered that all is well.
#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Said {
    #[serde(rename = "ETag")]
    tag: Option<String>,
    code: Option<String>,
    message: Option<String>,
}

impl std::fmt::Debug for Multipart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Multipart({})", self.address)
    }
}

impl Multipart {
    /// The bucket at `address`, spoken to as Amazon's stores are.
    pub(crate) fn amazon(transport: HttpTransporter, address: String, keys: Keys) -> Self {
        Self {
            transport,
            keys,
            address,
            kept_as: "x-amz-meta-",
        }
    }

    /// The bucket at `address`, spoken to as Google's stores are, which is
    /// almost the same.
    pub(crate) fn google(transport: HttpTransporter, address: String, keys: Keys) -> Self {
        Self {
            transport,
            keys,
            address,
            kept_as: "x-goog-meta-",
        }
    }

    /// Where the bucket is.
    pub(crate) fn address(&self) -> &str {
        &self.address
    }

    /// An address of the object at `key` that has a signature in it, so that
    /// whoever has it can fetch the object for as long as it `lasts`.
    pub(crate) async fn lent(&self, key: &str, lasts: Duration) -> opendal::Result<String> {
        let url = format!("{}/{}", self.address, percent_encode_path(key));
        let request = Request::get(url).body(()).map_err(unmade)?;
        let (mut parts, ()) = request.into_parts();
        self.sign(&mut parts, Some(lasts)).await?;
        Ok(parts.uri.to_string())
    }

    /// Begins an upload of an object that is to be at `key`, and to be kept
    /// with `kept`: a name and what goes under it. Gives what the upload is
    /// called from then on.
    pub(crate) async fn begin(
        &self,
        key: &str,
        kept: Option<(&str, &str)>,
    ) -> opendal::Result<String> {
        let mut request = self.request(Method::POST, key, "uploads");
        if let Some((name, value)) = kept {
            request = request.header(format!("{}{name}", self.kept_as), value);
        }
        let answer = self.send(request, Buffer::new()).await?;
        let begun: Begun = quick_xml::de::from_reader(answer.clone()).map_err(|e| unread(&e))?;
        Ok(begun.upload_id)
    }

    /// Sends part `number` of an upload, counted from 0, and gives the tag
    /// the store has for it.
    pub(crate) async fn part(
        &self,
        key: &str,
        upload: &str,
        number: u64,
        bytes: Following,
    ) -> opendal::Result<String> {
        let what = format!(
            "partNumber={}&uploadId={}",
            number + 1,
            percent_encode_path(upload)
        );
        let request = self
            .request(Method::PUT, key, &what)
            .header(header::CONTENT_LENGTH, bytes.size())
            .extension(bytes);
        let answer = self.answer(request, Buffer::new()).await?;
        let tag = answer.headers().get(header::ETAG);
        let tag = tag.and_then(|tag| tag.to_str().ok());
        tag.map(str::to_owned)
            .ok_or_else(|| Error::new(ErrorKind::Unexpected, "the store gave a part no ETag"))
    }

    /// Has the store put the object together from the parts with these
    /// tags. Gives the tag of the object, if the store says it.
    pub(crate) async fn finish(
        &self,
        key: &str,
        upload: &str,
        tags: &[String],
    ) -> opendal::Result<Option<String>> {
        let part = (1..).zip(tags);
        let part = part.map(|(part_number, tag)| Part { part_number, tag });
        let together = Together {
            part: part.collect(),
        };
        let list = quick_xml::se::to_string(&together).map_err(|e| {
            Error::new(ErrorKind::Unexpected, "write a list of parts").set_source(e)
        })?;
        let what = format!("uploadId={}", percent_encode_path(upload));
        let mut tried = 0;
        loop {
            let request = self
                .request(Method::POST, key, &what)
                .header(header::CONTENT_TYPE, "application/xml");
            let answer = self.send(request, Buffer::from(list.clone())).await?;
            let said: Said = quick_xml::de::from_reader(answer).unwrap_or_default();
            let Some(code) = said.code else {
                return Ok(said.tag);
            };
            // It answered before it was done, and then it was not to be.
            let met = Met {
                trouble: Trouble::Broken,
                reads: false,
                reached: true,
                tried,
            };
            let wait = retry::again(met, None).filter(|_| passes(&code));
            let Some(wait) = wait else {
                return Err(refused(200, &code, said.message.as_deref()));
            };
            tokio::time::sleep(Duration::from_millis(wait)).await;
            tried += 1;
        }
    }

    /// Whether the store still has the upload.
    pub(crate) async fn has(&self, key: &str, upload: &str) -> opendal::Result<bool> {
        let what = format!("max-parts=1&uploadId={}", percent_encode_path(upload));
        let request = self.request(Method::GET, key, &what);
        match self.send(request, Buffer::new()).await {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Has the store throw away what it was sent of an upload.
    pub(crate) async fn abort(&self, key: &str, upload: &str) -> opendal::Result<()> {
        let what = format!("uploadId={}", percent_encode_path(upload));
        let request = self.request(Method::DELETE, key, &what);
        self.send(request, Buffer::new()).await.map(|_| ())
    }

    fn request(&self, method: Method, key: &str, what: &str) -> request::Builder {
        let url = format!("{}/{}?{what}", self.address, percent_encode_path(key));
        Request::builder()
            .method(method)
            .uri(url)
            .extension(Operation::Write)
    }

    /// Makes a request, and gives what the store says if it did what it was
    /// asked.
    async fn send(&self, request: request::Builder, body: Buffer) -> opendal::Result<Buffer> {
        let request = request.header(header::CONTENT_LENGTH, body.len());
        Ok(self.answer(request, body).await?.into_body())
    }

    async fn answer(
        &self,
        request: request::Builder,
        body: Buffer,
    ) -> opendal::Result<http::Response<Buffer>> {
        let request = request.body(body).map_err(unmade)?;
        let (mut parts, body) = request.into_parts();
        self.sign(&mut parts, None).await?;
        // The client says itself who it speaks to.
        parts.headers.remove(header::HOST);
        let request = Request::from_parts(parts, body);
        let answer = self.transport.send(request).await?;
        let status = answer.status();
        if status.is_success() {
            return Ok(answer);
        }
        let said: Said = quick_xml::de::from_reader(answer.into_body()).unwrap_or_default();
        let code = said.code.as_deref().unwrap_or_default();
        Err(refused(status.as_u16(), code, said.message.as_deref()))
    }

    /// Signs a request with a header, or if it `lasts` for some time in the
    /// address of it.
    async fn sign(
        &self,
        request: &mut request::Parts,
        lasts: Option<Duration>,
    ) -> opendal::Result<()> {
        let context = Context::new()
            .with_file_read(TokioFileRead)
            .with_http_send(self.transport.clone())
            .with_env(OsEnv);
        let signed = match &self.keys {
            Keys::None => return Ok(()),
            Keys::Amazon(signer) => {
                let signer = signer.clone().with_context(context);
                signer.sign(request, lasts).await
            }
            Keys::Google(signer) => {
                // This is how what a key is asked for is said to all that
                // may give one.
                let mut envs = OsEnv.vars();
                envs.insert("GOOGLE_SCOPE".into(), GOOGLE_SCOPE.into());
                let home_dir = OsEnv.home_dir();
                let context = context.with_env(StaticEnv { home_dir, envs });
                signer
                    .clone()
                    .with_context(context)
                    .sign(request, lasts)
                    .await
            }
        };
        signed.map_err(|e| Error::new(ErrorKind::Unexpected, "sign a request").set_source(e))
    }
}

/// What is said of a request that could not be made.
fn unmade(why: http::Error) -> Error {
    Error::new(ErrorKind::Unexpected, "make a request").set_source(why)
}

/// Whether what the store says went wrong is something that passes.
fn passes(code: &str) -> bool {
    matches!(
        code,
        "InternalError" | "ServiceUnavailable" | "SlowDown" | "RequestTimeout"
    )
}

fn refused(status: u16, code: &str, message: Option<&str>) -> Error {
    let kind = match status {
        401 | 403 => ErrorKind::PermissionDenied,
        404 if code != "NoSuchBucket" => ErrorKind::NotFound,
        // What S3 says when a part is not there under the tag it is given.
        400 if code == "InvalidPart" => ErrorKind::NotFound,
        429 => ErrorKind::RateLimited,
        _ => ErrorKind::Unexpected,
    };
    let said = match message {
        Some(message) => format!("{code}: {message}"),
        None => format!("the store answered {status} {code}"),
    };
    let passes = status >= 500 && status != 507 || status == 429 || passes(code);
    Error::new(kind, said.trim_end().to_owned()).with_temporary(passes)
}

fn unread(error: &quick_xml::DeError) -> Error {
    Error::new(
        ErrorKind::Unexpected,
        format!("the store did not say what the upload is called: {error}"),
    )
}
