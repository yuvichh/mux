//! Reaching a store: which one a place is in, and what the environment
//! says of it.
//!
//! Each store is told what its own tools are told, under the names they
//! use, so that a machine where `aws` or `az` works needs nothing more.

use crate::multipart::{GOOGLE_SCOPE, Keys, Multipart};
use crate::native::Native;
use crate::patient::Patient;
use crate::sent::Counting;
use crate::share::Lends;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::{StreamExt, TryStreamExt};
use model::artifact::{DigestKind, FileDigest};
use model::location::Cloud;
use model::parts;
use model::place::{Arrived, Failure, Room};
use opendal::services::{Azblob, Gcs, S3};
use opendal::{HttpTransporter, Metadata, OperationContext, Operator};
use reqsign_aws_v4 as aws;
use reqsign_core::{Context, ProvideCredentialChain, Signer};
use reqsign_google as google;
use std::sync::Arc;
use std::time::Duration;

/// A bucket, a container or a drive that has been reached and can be
/// asked.
#[derive(Debug, Clone)]
pub struct Store {
    pub(crate) operator: Operator,
    /// A drive that is spoken to itself, and not by way of `operator`,
    /// which then holds nothing.
    pub(crate) native: Option<Arc<dyn Native>>,
    pub(crate) dav: Option<std::sync::Arc<crate::webdav::Dav>>,
    /// How the store is written, before a path in it: `s3://bucket`.
    pub(crate) before: String,
    /// What to do when the store refuses access.
    pub(crate) refused: &'static str,
    /// Whether the store is asked as anyone may ask it, with no key.
    pub(crate) unsigned: bool,
    /// What signs an address for someone else, if there is a key that can.
    pub(crate) lends: Option<Lends>,
    /// Counts the bytes that have left for the store.
    pub(crate) sent: Arc<Arrived>,
    /// The bucket as one that takes the parts of an object in any order, if
    /// it does.
    pub(crate) parts: Option<Arc<Multipart>>,
}

/// What a store says of an object that may be the MD5 of its bytes.
/// `before` is how the store is written. Google Cloud Storage gives the MD5
/// as what it is. In S3 it is the `ETag` of an object that was sent whole
/// and is not encrypted with a key of its own, and nothing tells such an
/// object from others. If it was sent in parts, the `ETag` is the MD5 of
/// their MD5s, and says how many there were. The MD5 of a blob in Azure is
/// what its sender said, and nobody checked.
pub(crate) fn hint(before: &str, said: &Metadata) -> Option<FileDigest> {
    if before.starts_with("gs:") {
        let md5 = STANDARD.decode(said.content_md5()?).ok()?;
        return FileDigest::of(DigestKind::Md5, &md5);
    }
    if !before.starts_with("s3:") {
        return None;
    }
    let tag = said.etag()?.trim_matches('"');
    let (md5, kind) = match tag.split_once('-') {
        None => (tag, DigestKind::Md5),
        Some((md5, count)) => {
            let part = parts::sent_in(said.content_length(), count.parse().ok()?)?;
            (md5, DigestKind::Md5OfParts(part))
        }
    };
    FileDigest::of(kind, &model::hex::decode(md5)?)
}

/// Whether anything is below `prefix`. One request tells: a limit is how
/// much comes in each answer, and a list is all of the answers.
async fn holds_any(operator: &Operator, prefix: &str) -> opendal::Result<bool> {
    let mut below = operator.lister_with(prefix).limit(1).await?;
    Ok(below.try_next().await?.is_some())
}

impl Store {
    /// A local identifier for the namespace in which a URL is resolved.
    /// Bind the last successful sync to the account of a drive, custom
    /// endpoint or storage account, even if two URLs are written identically.
    ///
    /// # Errors
    ///
    /// Returns an error if a drive cannot say whose it is.
    pub async fn namespace(place: &Cloud) -> Result<model::artifact::Hash, Failure> {
        let said = from_the_environment;
        if let Some(native) = crate::native::reach(&place.scheme, &said)? {
            return Ok(model::artifact::Hash::of(
                native.account().await?.as_bytes(),
            ));
        }
        let id = match place.scheme.as_str() {
            "webdav" => return Ok(crate::webdav::Dav::new(&said)?.namespace),
            "s3" => said("AWS_ENDPOINT_URL_S3").or_else(|| said("AWS_ENDPOINT_URL")),
            "gs" => said("STORAGE_EMULATOR_HOST"),
            "az" => {
                said("AZURE_STORAGE_CONNECTION_STRING").or_else(|| said("AZURE_STORAGE_ACCOUNT"))
            }
            _ => None,
        };
        Ok(model::artifact::Hash::of(id.unwrap_or_default().as_bytes()))
    }

    pub(crate) fn named(&self, key: &str) -> String {
        if self.before.ends_with('/') {
            format!("{}{key}", self.before)
        } else {
            crate::join(&self.before, key)
        }
    }

    /// A store that is reached already, as `operator` reaches it, for the
    /// place `place`. The root of `operator` is the bucket of `place`, or
    /// what it has for one.
    pub fn over(operator: Operator, place: &Cloud) -> Self {
        Self {
            operator,
            native: None,
            dav: None,
            before: before(place),
            refused: "",
            unsigned: false,
            lends: None,
            sent: Arc::default(),
            parts: None,
        }
    }

    /// Reaches the store `place` is in, to write to it, with what the
    /// environment says of it. Nothing is asked of the store yet.
    ///
    /// A request is signed if a key can be had: one that is in sight, or
    /// one that a cloud gives the machines it runs. A cloud gives a key for
    /// its own stores and not for another's, and which it is cannot be
    /// seen: so on a machine in a cloud with no key in sight, the store is
    /// asked one thing with whatever key can be found, and is spoken to
    /// that way from then on only if it took the question for a signed
    /// one. Otherwise it is spoken to as anyone speaks to it, and says
    /// itself whether that will do.
    ///
    /// # Errors
    ///
    /// Returns a failure if the environment does not say what the store
    /// needs to be told.
    pub async fn reach(place: &Cloud) -> Result<Self, Failure> {
        let said = from_the_environment;
        let reached = store(place, &said, Signing::IfAKeyIsSeen).await?;
        if reached.unsigned && is_in_a_cloud().await {
            let signed = store(place, &said, Signing::Always).await?;
            let asked = holds_any(&signed.operator, "/").await;
            if was_signed(asked.as_ref().map(|_| ()).map_err(opendal::Error::kind)) {
                return Ok(signed);
            }
        }
        Ok(reached)
    }

    /// Whether anything is below `path` there, which is what makes a
    /// folder of it: a store has no folders of its own. `path` has no `/`
    /// at either end.
    ///
    /// # Errors
    ///
    /// Returns a failure if the store cannot be reached or refuses.
    pub async fn is_folder(&self, path: &str) -> Result<bool, Failure> {
        if self.dav.is_some() {
            return Ok(crate::webdav::stat(&self.operator, path)
                .await?
                .is_some_and(|meta| meta.is_dir()));
        }
        if let Some(native) = &self.native {
            return Ok(native.stat(path).await?.is_some_and(|item| item.folder));
        }
        let prefix = format!("{path}/");
        match holds_any(&self.operator, &prefix).await {
            Ok(found) => Ok(found),
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => Ok(false),
            Err(e) => {
                let place = format!("{}/{path}", self.before);
                Err(crate::objects::failure(&e, &place, "read", self.refused))
            }
        }
    }

    /// How much room there is at `path`: in all of a drive, or what a
    /// server gives that folder. `None` for a bucket, which has no end and
    /// does not say how much is in it.
    ///
    /// # Errors
    ///
    /// Returns a failure if the store cannot be reached or refuses.
    pub async fn room(&self, path: &str) -> Result<Option<Room>, Failure> {
        let room = if let Some(dav) = &self.dav {
            dav.room(&self.operator, path).await?
        } else if let Some(native) = &self.native {
            native.room().await?
        } else {
            return Ok(None);
        };
        if room == Room::default() {
            return Err(Failure::Fatal(format!(
                "{} does not say how much room it has.",
                self.named(path)
            )));
        }
        Ok(Some(room.complete()))
    }

    /// Up to `most` names of what is right in the folder `path`: enough to
    /// see what kind of names they are. None if there is no such folder.
    ///
    /// # Errors
    ///
    /// Returns a failure if the store cannot be reached or refuses.
    pub async fn some_names(&self, path: &str, most: usize) -> Result<Vec<String>, Failure> {
        let mut names: Vec<String> = if self.dav.is_some() {
            crate::webdav::names(&self.operator, path).await?
        } else if let Some(native) = &self.native {
            let folder = native.stat(path).await?.filter(|item| item.folder);
            let Some(folder) = folder else {
                return Ok(Vec::new());
            };
            let children = native.children(&folder, path).await?;
            children.into_iter().map(|item| item.name).collect()
        } else {
            let prefix = crate::prefix(path);
            let failed = |e: &opendal::Error| {
                crate::objects::failure(e, &self.named(path), "listed", self.refused)
            };
            // No more is listed than is used: a bucket can hold any number
            // of things in one place.
            let listed = match self.operator.lister_with(&prefix).limit(most).await {
                Ok(lister) => lister.take(most).try_collect().await,
                Err(e) => Err(e),
            };
            let listed: Vec<opendal::Entry> = match listed {
                Err(e) if e.kind() == opendal::ErrorKind::NotFound => Vec::new(),
                listed => listed.map_err(|e| failed(&e))?,
            };
            let names = listed.iter().filter_map(|entry| {
                let name = entry.path().strip_prefix(&prefix)?;
                Some(name.trim_end_matches('/').to_owned())
            });
            names.filter(|name| !name.is_empty()).collect()
        };
        names.truncate(most);
        Ok(names)
    }

    /// Create a directory at `path` (a real folder in a drive, a directory marker in a bucket).
    ///
    /// # Errors
    ///
    /// Returns a failure if the path is invalid or the provider refuses.
    pub async fn mkdir(&self, path: &str) -> Result<(), Failure> {
        let trimmed = check_cloud_path(path)?;
        if self.dav.is_some() {
            crate::webdav::check_path(trimmed)?;
        }
        if let Some(native) = &self.native {
            return native.mkdir(trimmed).await;
        }
        let marker = crate::prefix(trimmed);
        self.operator
            .create_dir(&marker)
            .await
            .map_err(|e| crate::objects::failure(&e, &self.named(trimmed), "created", self.refused))
    }

    /// Remove an empty directory at `path`.
    ///
    /// # Errors
    ///
    /// Fails if `path` is missing, not a directory, or contains any files.
    pub async fn rmdir(&self, path: &str) -> Result<(), Failure> {
        let trimmed = check_cloud_path(path)?;
        if let Some(dav) = &self.dav {
            return dav.rmdir(&self.operator, trimmed).await;
        }
        if let Some(native) = &self.native {
            return native.rmdir(trimmed).await;
        }
        let marker = crate::prefix(trimmed);
        let listed = match self.operator.list_with(&marker).recursive(true).await {
            Ok(listed) => listed,
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                return Err(crate::objects::failure(
                    &e,
                    &self.named(trimmed),
                    "listed",
                    self.refused,
                ));
            }
        };
        if listed
            .iter()
            .any(|e| e.path() != marker && e.metadata().is_file())
        {
            return Err(Failure::Fatal(format!(
                "{} is not empty. Use `mux rm -r` to remove a folder and its contents.",
                self.named(trimmed)
            )));
        }
        let has_marker =
            listed.iter().any(|e| e.path() == marker) || self.operator.stat(&marker).await.is_ok();
        if !has_marker {
            return Err(Failure::Absent(format!(
                "Nothing is at {}.",
                self.named(trimmed)
            )));
        }
        self.operator
            .delete(&marker)
            .await
            .map_err(|e| crate::objects::failure(&e, &self.named(trimmed), "removed", self.refused))
    }

    /// Create an empty file at `path` or update its modification time to `at`
    /// without truncating existing contents.
    ///
    /// # Errors
    ///
    /// Fails if `path` is a folder or cannot be written.
    pub async fn touch(&self, path: &str, at: model::artifact::Timestamp) -> Result<(), Failure> {
        if path.ends_with('/') {
            return Err(Failure::Fatal(
                "Give a file path without a trailing `/` for `mux touch`.".into(),
            ));
        }
        let trimmed = check_cloud_path(path)?;
        if let Some(native) = &self.native {
            return native.touch(trimmed, at).await;
        }
        if let Some(dav) = &self.dav {
            return dav.touch(self, trimmed).await;
        }
        if self.is_folder(trimmed).await? {
            return Err(Failure::Fatal(format!(
                "{} is a folder. Choose a file path.",
                self.named(trimmed)
            )));
        }
        let existing = match self.operator.stat(trimmed).await {
            Ok(meta) if meta.is_file() => Some(meta.content_length()),
            Ok(_) => None,
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(crate::objects::failure(
                    &e,
                    &self.named(trimmed),
                    "read",
                    self.refused,
                ));
            }
        };
        let body = match existing {
            Some(len) if len > 0 => self
                .operator
                .read(trimmed)
                .await
                .map_err(|e| {
                    crate::objects::failure(&e, &self.named(trimmed), "read", self.refused)
                })?
                .to_vec(),
            _ => Vec::new(),
        };
        let capability = self.operator.info().capability();
        let mut writing = self.operator.writer_with(trimmed);
        if capability.write_with_user_metadata {
            let mtime = format!("{}.{:09}", at.seconds, at.nanos);
            writing = writing.user_metadata([(crate::stored::TIME.to_owned(), mtime)]);
        }
        let mut writer = writing.await.map_err(|e| {
            crate::objects::failure(&e, &self.named(trimmed), "written", self.refused)
        })?;
        if !body.is_empty() {
            writer.write(body).await.map_err(|e| {
                crate::objects::failure(&e, &self.named(trimmed), "written", self.refused)
            })?;
        }
        writer.close().await.map_err(|e| {
            crate::objects::failure(&e, &self.named(trimmed), "written", self.refused)
        })?;
        Ok(())
    }

    /// Server-side move within the same Drive or bucket. Returns pairs of
    /// `(from_path, to_path)` moved (or planned when `dry_run` is true).
    ///
    /// # Errors
    ///
    /// Fails if `from` is absent, paths overlap, or the provider refuses.
    pub async fn move_path(
        &self,
        from: &str,
        to: &str,
        dry_run: bool,
    ) -> Result<Vec<(String, String)>, Failure> {
        let from = check_cloud_path(from)?;
        let to = check_cloud_path(to)?;
        if from == to {
            return Ok(Vec::new());
        }
        if let Some(dav) = &self.dav {
            dav.move_path(self, from, to, dry_run).await?;
            return Ok(vec![(self.named(from), self.named(to))]);
        }
        if let Some(native) = &self.native {
            native.move_to(from, to, dry_run).await?;
            return Ok(vec![(self.named(from), self.named(to))]);
        }
        let is_file = match self.operator.stat(from).await {
            Ok(meta) => meta.is_file(),
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => false,
            Err(e) => {
                return Err(crate::objects::failure(
                    &e,
                    &self.named(from),
                    "read",
                    self.refused,
                ));
            }
        };
        if is_file {
            if !dry_run {
                self.operator.copy(from, to).await.map_err(|e| {
                    crate::objects::failure(&e, &self.named(from), "moved", self.refused)
                })?;
                self.operator.delete(from).await.map_err(|e| {
                    crate::objects::failure(&e, &self.named(from), "removed", self.refused)
                })?;
            }
            return Ok(vec![(self.named(from), self.named(to))]);
        }
        if model::mirror::overlap(from, to) {
            return Err(Failure::Fatal(format!(
                "Cannot move {} into itself.",
                self.named(from)
            )));
        }
        let (below, into) = (crate::prefix(from), crate::prefix(to));
        let listed = self
            .operator
            .list_with(&below)
            .recursive(true)
            .await
            .map_err(|e| crate::objects::failure(&e, &self.named(from), "listed", self.refused))?;
        let mut pairs = Vec::new();
        for entry in &listed {
            if !entry.metadata().is_file() && !entry.metadata().is_dir() {
                continue;
            }
            // A folder that was made there is an object too.
            if let Some(suffix) = entry.path().strip_prefix(&below) {
                pairs.push((entry.path().to_owned(), format!("{into}{suffix}")));
            }
        }
        if pairs.is_empty() {
            return Err(Failure::Absent(format!(
                "Nothing is at {}.",
                self.named(from)
            )));
        }
        if !dry_run {
            let failed = |e: &opendal::Error, key: &str, done: &str| {
                crate::objects::failure(e, &self.named(key), done, self.refused)
            };
            let pairs = &pairs;
            let copied = (0..pairs.len()).map(|at| async move {
                let (from, to) = &pairs[at];
                let made = if from.ends_with('/') {
                    self.operator.create_dir(to).await
                } else {
                    self.operator.copy(from, to).await.map(drop)
                };
                made.map_err(|e| failed(&e, from, "moved"))
            });
            at_once(copied).await?;
            // What is in a folder goes before the folder.
            let order = (0..pairs.len()).rev();
            let (folders, files): (Vec<_>, Vec<_>) =
                order.partition(|&at| pairs[at].0.ends_with('/'));
            for round in [files, folders] {
                let removed = round.into_iter().map(|at| async move {
                    let from = &pairs[at].0;
                    let removed = self.operator.delete(from).await;
                    removed.map_err(|e| failed(&e, from, "removed"))
                });
                at_once(removed).await?;
            }
        }
        Ok(pairs
            .into_iter()
            .map(|(a, b)| (self.named(&a), self.named(&b)))
            .collect())
    }
}

/// Has several requests answered at a time, and stops at the first that fails.
async fn at_once<W>(asked: impl Iterator<Item = W>) -> Result<(), Failure>
where
    W: Future<Output = Result<(), Failure>>,
{
    let answers = futures_util::stream::iter(asked).buffered(crate::stored::ASKED_AT_ONCE);
    answers.try_for_each(|()| std::future::ready(Ok(()))).await
}

pub(crate) fn check_cloud_path(path: &str) -> Result<&str, Failure> {
    let trimmed = path.trim_matches('/');
    let name = trimmed.rsplit('/').next().unwrap_or_default();
    if trimmed.is_empty()
        || !model::artifact::is_safe_component(name)
        || trimmed.split('/').any(|p| p == ".." || p == ".")
    {
        return Err(Failure::Fatal(
            "Give a non-empty cloud path without `.` or `..`.".into(),
        ));
    }
    Ok(trimmed)
}

/// Whether a question to a store that was to be signed with whatever key
/// could be found was signed: the store answered it, or refused what was
/// asked, which it does to a request it can tell the sender of. Any other
/// way of failing is taken for there being no key to sign with.
fn was_signed(asked: Result<(), opendal::ErrorKind>) -> bool {
    matches!(asked, Ok(()) | Err(opendal::ErrorKind::PermissionDenied))
}

/// How the store of `place` is written, before a path in it.
pub(crate) fn before(place: &Cloud) -> String {
    let store = Cloud {
        path: String::new(),
        folder: true,
        ..place.clone()
    };
    store.to_string()
}

/// What the environment of this process says under `name`, if it says
/// anything, and otherwise what `mux login` kept of it.
pub(crate) fn from_the_environment(name: &str) -> Option<String> {
    let said = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    said(name).or_else(|| crate::login::kept(name, said))
}

/// Whether requests are signed with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signing {
    /// Only if a key is in sight: in the environment, or in a file the
    /// store's own tools leave on this machine. A store that is open to
    /// everyone is then read without one, at once.
    IfAKeyIsSeen,
    /// Always, with whatever key can be found anywhere, which on a machine
    /// in the store's own cloud is asked of that machine.
    Always,
}

/// What the environment says under a name, if it says anything.
pub(crate) type Said<'a> = dyn Fn(&str) -> Option<String> + Sync + 'a;

const S3_REFUSED: &str = "Keys are read from AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, or from \
     the profile AWS_PROFILE names, as `aws` reads them. A store that is not Amazon's is named \
     in AWS_ENDPOINT_URL.";
const GCS_REFUSED: &str = "A key is read from the file GOOGLE_APPLICATION_CREDENTIALS names, or \
     from what `gcloud auth application-default login` leaves on this machine.";
const AZURE_REFUSED: &str = "The account is read from AZURE_STORAGE_ACCOUNT, and its key from \
     AZURE_STORAGE_KEY or a token from AZURE_STORAGE_SAS_TOKEN, as `az` reads them.";

/// Reaches the store `place` is in. Nothing is asked of it yet, except
/// which region a bucket of Amazon's is in when the environment does not
/// say.
pub(crate) async fn store(
    place: &Cloud,
    said: &Said<'_>,
    signing: Signing,
) -> Result<Store, Failure> {
    if place.scheme == "webdav" {
        return crate::webdav::Dav::new(said)?.store(place);
    }
    if let Some(native) = crate::native::reach(&place.scheme, said)? {
        let nothing = Operator::new(crate::memory());
        let nothing = nothing.map_err(|e| not_set_up(&place.scheme, &e))?;
        let mut store = Store::over(nothing, place);
        store.native = Some(native);
        return Ok(store);
    }
    // Every request goes through the client the rest of mux uses: the
    // certificates this system trusts, and a proxy named in the
    // environment. One that goes wrong is made again.
    let client = web::client(&web::Options::default())?;
    let sent = Arc::default();
    let way = Patient::new(Counting::new(client.clone(), Arc::clone(&sent))?);
    let way = HttpTransporter::new(way);
    let always = signing == Signing::Always;
    let (bucket, refused) = match place.scheme.as_str() {
        "s3" => (
            s3(place, said, always || has_aws_keys(said), &client, &way).await?,
            S3_REFUSED,
        ),
        "gs" => (
            gcs(place, said, always || has_google_keys(said), &way)?,
            GCS_REFUSED,
        ),
        "az" => (azure(place, said)?, AZURE_REFUSED),
        other => {
            return Err(Failure::Fatal(format!(
                "{other}:// is not a store this build of mux reaches"
            )));
        }
    };
    let context = OperationContext::new().with_http_transport(way);
    Ok(Store {
        operator: bucket.operator.with_context(context),
        dav: None,
        native: None,
        before: before(place),
        refused,
        unsigned: bucket.unsigned,
        lends: bucket.lends,
        sent,
        parts: bucket.parts.map(Arc::new),
    })
}

/// A bucket as it is spoken to.
struct Bucket {
    operator: Operator,
    unsigned: bool,
    /// See [`Store::lends`].
    lends: Option<Lends>,
    /// See [`Store::parts`].
    parts: Option<Multipart>,
}

/// Where a cloud answers the machines it runs, when they ask who they are
/// and for a key. Amazon's, Google's and Microsoft's all answer there.
const OF_THE_CLOUD: (&str, u16) = ("169.254.169.254", 80);

/// How long that address is waited for. On a machine in a cloud it answers
/// in a few thousandths of a second, and anywhere else nothing does.
const WAIT_FOR_THE_CLOUD: Duration = Duration::from_secs(1);

/// Whether this machine is one a cloud runs, and so may be given a key by
/// it: whether anything answers at the address such a machine asks at.
pub(crate) async fn is_in_a_cloud() -> bool {
    let asking = tokio::net::TcpStream::connect(OF_THE_CLOUD);
    matches!(
        tokio::time::timeout(WAIT_FOR_THE_CLOUD, asking).await,
        Ok(Ok(_))
    )
}

/// A store that could not be set up, which is a mistake in what it was
/// told and not something to try again.
fn not_set_up(scheme: &str, error: &opendal::Error) -> Failure {
    Failure::Fatal(format!("{scheme}:// cannot be set up: {error}"))
}

/// The region `us-east-1`, which a store that only speaks as S3 does takes
/// for any bucket, and which Amazon's oldest buckets are in.
const FIRST_REGION: &str = "us-east-1";

/// What the name of a bucket ends in that is kept in one zone. Such a
/// bucket has an address and a way to sign of its own.
const IN_ONE_ZONE: &str = "--x-s3";

/// Where the buckets of `region` are, if the environment names the place
/// `endpoint` for them: Amazon's own if it names none, or that one.
fn of_s3(endpoint: Option<&str>, region: &str, bucket: &str) -> String {
    let endpoint = endpoint.unwrap_or("https://s3.amazonaws.com");
    let endpoint = if endpoint.starts_with("http") {
        endpoint.to_owned()
    } else {
        format!("https://{endpoint}")
    };
    // The bucket may be named in it already, as Amazon writes addresses.
    let endpoint = endpoint.replace(&format!("//{bucket}."), "//");
    match endpoint.trim_end_matches('/') {
        "https://s3.amazonaws.com" => format!("https://s3.{region}.amazonaws.com"),
        endpoint => endpoint.to_owned(),
    }
}

async fn s3(
    place: &Cloud,
    said: &Said<'_>,
    signed: bool,
    client: &reqwest::Client,
    way: &HttpTransporter,
) -> Result<Bucket, Failure> {
    let named = [
        "AWS_ENDPOINT_URL_S3",
        "AWS_ENDPOINT_URL",
        "AWS_ENDPOINT",
        "AWS_S3_ENDPOINT",
    ];
    let endpoint = named.into_iter().find_map(said);
    let region = said("AWS_REGION").or_else(|| said("AWS_DEFAULT_REGION"));
    let region = match (region, &endpoint) {
        (Some(region), _) => region,
        (None, Some(_)) => FIRST_REGION.to_owned(),
        (None, None) => region_of(&place.bucket, client).await,
    };
    let mut store = S3::default()
        .root("/")
        .bucket(&place.bucket)
        .region(&region);
    let in_one_zone = place.bucket.ends_with(IN_ONE_ZONE);
    if !in_one_zone {
        store = store.endpoint(&of_s3(endpoint.as_deref(), &region, &place.bucket));
    } else if let Some(endpoint) = &endpoint {
        store = store.endpoint(endpoint);
    }
    if !signed {
        store = store.skip_signature();
    }
    // Keys that are named are used as they are named. Any others are found
    // where `aws` leaves them.
    let mut keys = ProvideCredentialChain::new().push(aws::DefaultCredentialProvider::new());
    if let (Some(id), Some(secret)) = (said("AWS_ACCESS_KEY_ID"), said("AWS_SECRET_ACCESS_KEY")) {
        store = store.access_key_id(&id).secret_access_key(&secret);
        let mut named = aws::StaticCredentialProvider::new(&id, &secret);
        if let Some(token) = said("AWS_SESSION_TOKEN") {
            store = store.session_token(&token);
            named = named.with_session_token(&token);
        }
        keys = keys.push_front(named);
    }
    let parts = (!in_one_zone).then(|| {
        let address = of_s3(endpoint.as_deref(), &region, &place.bucket);
        let keys = if signed {
            let signing = aws::RequestSigner::new("s3", &region);
            Keys::Amazon(Signer::new(Context::new(), keys, signing))
        } else {
            Keys::None
        };
        Multipart::amazon(way.clone(), format!("{address}/{}", place.bucket), keys)
    });
    Ok(Bucket {
        operator: Operator::new(store).map_err(|e| not_set_up("s3", &e))?,
        unsigned: !signed,
        lends: signed.then_some(Lends::TheKey),
        parts,
    })
}

/// Whether the environment or this machine gives keys for Amazon's
/// stores, as `aws` would find them.
fn has_aws_keys(said: &Said<'_>) -> bool {
    let named = [
        "AWS_ACCESS_KEY_ID",
        "AWS_PROFILE",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        "AWS_ROLE_ARN",
    ];
    if named.into_iter().any(|name| said(name).is_some()) {
        return true;
    }
    let files = [
        (said("AWS_SHARED_CREDENTIALS_FILE"), ".aws/credentials"),
        (said("AWS_CONFIG_FILE"), ".aws/config"),
    ];
    files
        .into_iter()
        .any(|(named, usual)| is_there(named, usual, said))
}

/// Whether the file a tool leaves its keys in is on this machine: the one
/// the environment names, or else the usual one in the home folder.
fn is_there(named: Option<String>, usual: &str, said: &Said<'_>) -> bool {
    let home = || said("HOME").or_else(|| said("USERPROFILE"));
    let path = named.or_else(|| Some(format!("{}/{usual}", home()?)));
    path.is_some_and(|path| std::path::Path::new(&path).is_file())
}

/// Whether the environment or this machine gives a key for Google's
/// stores, as `gcloud` would find it.
fn has_google_keys(said: &Said<'_>) -> bool {
    let usual = ".config/gcloud/application_default_credentials.json";
    said("GOOGLE_APPLICATION_CREDENTIALS").is_some() || is_there(None, usual, said)
}

/// The region a bucket of Amazon's is in, which Amazon says to anyone who
/// asks, whether or not they may read the bucket.
async fn region_of(bucket: &str, client: &reqwest::Client) -> String {
    let asked = client
        .head(format!("https://{bucket}.s3.amazonaws.com/"))
        .send()
        .await;
    let said = asked.ok().and_then(|answer| {
        let region = answer.headers().get("x-amz-bucket-region")?;
        Some(region.to_str().ok()?.to_owned())
    });
    said.unwrap_or_else(|| FIRST_REGION.to_owned())
}

/// Where Google's buckets are.
const OF_GOOGLE: &str = "https://storage.googleapis.com";

fn gcs(
    place: &Cloud,
    said: &Said<'_>,
    signed: bool,
    way: &HttpTransporter,
) -> Result<Bucket, Failure> {
    let endpoint = said("STORAGE_EMULATOR_HOST").unwrap_or_else(|| OF_GOOGLE.to_owned());
    let endpoint = endpoint.trim_end_matches('/');
    let mut store = Gcs::default().root("/").bucket(&place.bucket);
    store = store.endpoint(endpoint).scope(GOOGLE_SCOPE);
    let mut keys = Keys::None;
    if signed {
        let found = google::DefaultCredentialProvider::new();
        let signing = google::RequestSigner::new("storage").with_scope(GOOGLE_SCOPE);
        keys = Keys::Google(Signer::new(Context::new(), found, signing));
    } else {
        store = store.skip_signature();
    }
    let address = format!("{endpoint}/{}", place.bucket);
    Ok(Bucket {
        operator: Operator::new(store).map_err(|e| not_set_up("gs", &e))?,
        unsigned: !signed,
        lends: signed.then_some(Lends::TheKey),
        parts: Some(Multipart::google(way.clone(), address, keys)),
    })
}

/// What a connection string of Azure says of `name`.
fn said_in<'a>(all: &'a str, name: &str) -> Option<&'a str> {
    let mut each = all.split(';').filter_map(|one| one.trim().split_once('='));
    each.find(|(named, _)| *named == name).map(|(_, said)| said)
}

fn azure(place: &Cloud, said: &Said<'_>) -> Result<Bucket, Failure> {
    let mut unsigned = false;
    // With a token that was given to this machine nothing is signed: its
    // address would have the token in it, and all that the token allows.
    let mut lends = None;
    let store = if let Some(all) = said("AZURE_STORAGE_CONNECTION_STRING") {
        let known = (said_in(&all, "AccountName"), said_in(&all, "AccountKey"));
        if let (Some(account), Some(key)) = known {
            let address = said_in(&all, "BlobEndpoint").map_or_else(
                || {
                    let way = said_in(&all, "DefaultEndpointsProtocol").unwrap_or("https");
                    let end = said_in(&all, "EndpointSuffix").unwrap_or("core.windows.net");
                    format!("{way}://{account}.blob.{end}")
                },
                str::to_owned,
            );
            lends = Some(Lends::azure(&address, &place.bucket, account, key));
        }
        Azblob::from_connection_string(&all).map_err(|e| not_set_up("az", &e))?
    } else {
        let Some(account) = said("AZURE_STORAGE_ACCOUNT") else {
            return Err(Failure::Fatal(format!(
                "az://{} does not say which storage account the container is in. {AZURE_REFUSED}",
                place.bucket
            )));
        };
        let address = format!("https://{account}.blob.core.windows.net");
        let mut store = Azblob::default().endpoint(&address).account_name(&account);
        if let Some(key) = said("AZURE_STORAGE_KEY") {
            store = store.account_key(&key);
            lends = Some(Lends::azure(&address, &place.bucket, &account, &key));
        } else if let Some(token) = said("AZURE_STORAGE_SAS_TOKEN") {
            store = store.sas_token(&token);
        } else {
            // A container that is open to everyone is read as everyone
            // reads it.
            store = store.skip_signature();
            unsigned = true;
        }
        store
    };
    let store = store.root("/").container(&place.bucket);
    Ok(Bucket {
        operator: Operator::new(store).map_err(|e| not_set_up("az", &e))?,
        unsigned,
        lends,
        parts: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal::ErrorKind;

    /// A machine in a cloud that is not the store's own finds no key for
    /// it, and the store is then spoken to as anyone speaks to it. A key
    /// that the store knows and does not let list is still a key.
    #[test]
    fn a_store_is_spoken_to_signed_only_if_a_key_was_found() {
        assert!(was_signed(Ok(())));
        assert!(was_signed(Err(ErrorKind::PermissionDenied)));
        // What signing says when there is nothing to sign with.
        assert!(!was_signed(Err(ErrorKind::Unexpected)));
        assert!(!was_signed(Err(ErrorKind::ConfigInvalid)));
    }
}
