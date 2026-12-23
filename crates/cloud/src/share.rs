//! Addresses at which anyone fetches one thing of a store, with no account
//! there and with no key of whoever gave the address away.
//!
//! A bucket is not asked: whoever has a key signs the address of an object
//! with it, for some time, and it cannot be taken back. A drive makes a
//! link, which lasts until it is taken back.

use crate::Store;
use crate::native::written_time;
use crate::reach::check_cloud_path;
use model::artifact::Timestamp;
use model::place::Failure;
use opendal::raw::{normalize_path, percent_encode_path};
use reqsign_azure_storage::{ServiceSasResource, ServiceSharedAccessSignature};
use reqwest::Url;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a signed address lasts if nobody says.
const A_DAY: Duration = Duration::from_hours(24);

/// For how long Amazon and Google take an address that was signed.
const A_WEEK: Duration = Duration::from_hours(7 * 24);

/// For how long one is signed for Azure, which has no limit of its own.
const TEN_YEARS: Duration = Duration::from_hours(3650 * 24);

/// What signs an address of a bucket for someone else.
#[derive(Clone)]
pub(crate) enum Lends {
    /// The same key that signs the parts of an object, see [`Store::parts`].
    TheKey,
    /// The key of an account in Azure, which reads one blob and nothing else.
    Azure {
        /// Where the blobs of the container are, without a `/` at the end.
        address: String,
        container: String,
        account: String,
        key: String,
    },
}

impl std::fmt::Debug for Lends {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lends")
    }
}

impl Lends {
    pub(crate) fn azure(endpoint: &str, container: &str, account: &str, key: &str) -> Self {
        Self::Azure {
            address: format!("{}/{container}", endpoint.trim_end_matches('/')),
            container: container.to_owned(),
            account: account.to_owned(),
            key: key.to_owned(),
        }
    }

    fn most(&self) -> Duration {
        match self {
            Self::TheKey => A_WEEK,
            Self::Azure { .. } => TEN_YEARS,
        }
    }
}

/// An address that was given away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shared {
    /// Where anyone fetches it.
    pub url: String,
    /// When that ends, as RFC 3339 writes a time. `None` if it lasts until
    /// it is taken back.
    pub until: Option<String>,
}

impl Store {
    /// Lets anyone who has the address it gives fetch what is at `path`, for
    /// as long as `lasts`. That is a day if it is not said and the address
    /// is signed, and until [`Store::unshare`] in a drive.
    ///
    /// # Errors
    ///
    /// Fails if nothing is there, if the store cannot do it for as long, or
    /// if it does not let whoever asks.
    pub async fn share(&self, path: &str, lasts: Option<Duration>) -> Result<Shared, Failure> {
        let path = check_cloud_path(path)?;
        let named = self.named(path);
        if lasts.is_some_and(|lasts| lasts.is_zero()) {
            return Err(Failure::Fatal(
                "A link that ends at once is of no use. Give `--expires` a longer time.".into(),
            ));
        }
        let Some(native) = &self.native else {
            return self.sign(path, lasts.unwrap_or(A_DAY)).await;
        };
        let item = native.stat(path).await?;
        let item = item.ok_or_else(|| native.absent(path))?;
        let until = lasts.map(end_of).transpose()?;
        let shared = native.share(&item, path, until.as_deref()).await?;
        if until.is_some() && shared.until.is_none() {
            return Err(Failure::Fatal(format!(
                "{named} has a link now that does not end, which is not what was asked for. \
                 `mux link --remove {named}` takes it back."
            )));
        }
        Ok(shared)
    }

    /// Takes back every address that a drive gave for what is at `path`.
    ///
    /// # Errors
    ///
    /// Fails if there is none, or if it is a signed one: those last as long
    /// as they last.
    pub async fn unshare(&self, path: &str) -> Result<(), Failure> {
        let path = check_cloud_path(path)?;
        let named = self.named(path);
        let Some(native) = &self.native else {
            return Err(Failure::Fatal(format!(
                "A signed address of {named} cannot be taken back. It ends by itself, or when the \
                 object or the key that signed it is gone."
            )));
        };
        let item = native.stat(path).await?;
        let item = item.ok_or_else(|| native.absent(path))?;
        if native.unshare(&item, path).await? {
            return Ok(());
        }
        Err(Failure::Absent(format!("{named} has no link.")))
    }

    async fn sign(&self, path: &str, lasts: Duration) -> Result<Shared, Failure> {
        let named = self.named(path);
        if self.dav.is_some() {
            return Err(Failure::Fatal(
                "A WebDAV server has no links to give away. `mux serve` shows a file to browsers."
                    .into(),
            ));
        }
        let Some(lends) = &self.lends else {
            return Err(Failure::Fatal(format!(
                "An address of {named} can be signed only with a key. {}",
                self.refused
            )));
        };
        let most = lends.most();
        if lasts > most {
            return Err(Failure::Fatal(format!(
                "An address of {named} lasts {} days at most. Give `--expires` less.",
                most.as_secs() / A_DAY.as_secs()
            )));
        }
        let failed =
            |e: &opendal::Error, done| crate::objects::failure(e, &named, done, self.refused);
        match self.operator.stat(path).await {
            Ok(found) if found.is_file() => {}
            Err(e) if e.kind() != opendal::ErrorKind::NotFound => return Err(failed(&e, "read")),
            _ if self.is_folder(path).await? => {
                return Err(Failure::Fatal(format!(
                    "{named} is a folder, and only one object can be signed. Name one in it."
                )));
            }
            _ => return Err(Failure::Absent(format!("Nothing is at {named}."))),
        }
        let until = end_of(lasts)?;
        let url = match lends {
            Lends::TheKey => {
                let Some(bucket) = &self.parts else {
                    return Err(Failure::Fatal(format!(
                        "{named} is in a bucket that is kept in one zone, and mux signs no \
                         addresses of those. Copy it to another bucket first."
                    )));
                };
                let signed = bucket.lent(&normalize_path(path), lasts).await;
                signed.map_err(|e| match failed(&e, "signed") {
                    // Whoever signs in to Google as a person has no key.
                    Failure::Fatal(why) if self.before.starts_with("gs:") => {
                        Failure::Fatal(format!(
                            "{why}. Addresses in Google Cloud Storage are signed by a service \
                             account: name the file with its key in GOOGLE_APPLICATION_CREDENTIALS."
                        ))
                    }
                    why => why,
                })?
            }
            Lends::Azure {
                address,
                container,
                account,
                key,
            } => {
                let blob = normalize_path(path);
                let url = format!("{address}/{}", percent_encode_path(&blob));
                let container = container.clone();
                let blob = ServiceSasResource::Blob { container, blob };
                let signed = of_one_blob(&url, blob, (account, key), &until);
                signed.map_err(|why| {
                    Failure::Fatal(format!("{named} cannot be signed: {why}. {}", self.refused))
                })?
            }
        };
        Ok(Shared {
            url,
            until: Some(until),
        })
    }
}

/// The address `url` of a blob with what lets anyone read it `until` then.
/// `OpenDAL` can sign one too, but for an hour, whatever it is asked.
fn of_one_blob(
    url: &str,
    blob: ServiceSasResource,
    (account, key): (&str, &str),
    until: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let (account, key) = (account.to_owned(), key.to_owned());
    let read = "r".to_owned();
    let signature = ServiceSharedAccessSignature::new(account, key, blob, read, until.parse()?);
    let mut url = Url::parse(url)?;
    url.query_pairs_mut().extend_pairs(signature.token()?);
    Ok(url.into())
}

/// When something ends that begins now.
fn end_of(lasts: Duration) -> Result<String, Failure> {
    let ends = SystemTime::now().checked_add(lasts);
    let ends = ends.and_then(|ends| ends.duration_since(UNIX_EPOCH).ok());
    let written = ends.and_then(|since| {
        written_time(Timestamp {
            seconds: i64::try_from(since.as_secs()).ok()?,
            nanos: 0,
        })
    });
    written.ok_or_else(|| Failure::Fatal("`--expires` is longer than a calendar.".into()))
}
