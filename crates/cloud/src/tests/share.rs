//! Addresses of a bucket that whoever has them can fetch from.

use super::bucket::{Bucket, decoded};
use super::{at, kind, naming};
use crate::reach::{self, Signing};
use crate::{Shared, Store};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use model::location::Cloud;
use model::place::Failure;
use ring::hmac;
use std::time::Duration;

const KEYS: [(&str, &str); 2] = [
    ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
    ("AWS_SECRET_ACCESS_KEY", "an example of a key"),
];

async fn reached(bucket: &Bucket, scheme: &str, said: &[(&str, &str)]) -> Store {
    let place = Cloud {
        scheme: scheme.into(),
        ..at("")
    };
    let said = naming(bucket, said);
    let store = reach::store(&place, &said, Signing::IfAKeyIsSeen).await;
    store.unwrap()
}

/// What `name` is in the query of an address.
fn of(url: &str, name: &str) -> String {
    let (_, query) = url.split_once('?').unwrap();
    let mut each = query.split('&').filter_map(|one| one.split_once('='));
    let found = each.find(|(named, _)| *named == name);
    decoded(found.unwrap_or_else(|| panic!("no {name} in {url}")).1)
}

/// The body of the answer at `url`, to someone who has only that.
async fn fetched(url: &str) -> Vec<u8> {
    let client = web::client(&web::Options::default()).unwrap();
    let answer = client.get(url).send().await.unwrap();
    answer.bytes().await.unwrap().to_vec()
}

fn why(result: Result<Shared, Failure>) -> String {
    match result {
        Err(Failure::Fatal(why)) => why,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn whoever_has_a_signed_address_fetches_the_object_with_no_key() {
    let bucket = Bucket::start("box", 1000).await;
    bucket.put("in/a #1?%+ü", b"12345");
    bucket.lock();
    let store = reached(&bucket, "s3", &KEYS).await;
    let shared = store.share("in/a #1?%+ü", None).await.unwrap();
    assert_eq!(of(&shared.url, "X-Amz-Expires"), "86400");
    assert!(shared.until.unwrap().ends_with('Z'));
    assert_eq!(fetched(&shared.url).await, b"12345");
    let (bare, _) = shared.url.split_once('?').unwrap();
    assert!(fetched(bare).await.starts_with(b"<?xml"), "it was refused");

    let hour = Duration::from_hours(1);
    let shared = store.share("in/a #1?%+ü", Some(hour)).await.unwrap();
    assert_eq!(of(&shared.url, "X-Amz-Expires"), "3600");
}

#[tokio::test]
async fn an_address_that_would_not_work_is_not_given() {
    let bucket = Bucket::start("box", 1000).await;
    bucket.put("in/file", b"12345");
    let store = reached(&bucket, "s3", &KEYS).await;
    assert_eq!(kind(&store.share("in/none", None).await), "absent");
    let folder = why(store.share("in", None).await);
    assert!(folder.contains("is a folder"), "{folder}");
    let week = Duration::from_hours(7 * 24);
    assert!(store.share("in/file", Some(week)).await.is_ok());
    let longer = Some(week + Duration::from_secs(1));
    let longer = why(store.share("in/file", longer).await);
    assert!(longer.contains("7 days at most"), "{longer}");
    let at_once = why(store.share("in/file", Some(Duration::ZERO)).await);
    assert!(at_once.contains("--expires"), "{at_once}");
    let Err(Failure::Fatal(back)) = store.unshare("in/file").await else {
        panic!("it was taken back")
    };
    assert!(back.contains("cannot be taken back"), "{back}");

    let store = reached(&bucket, "s3", &[]).await;
    let no_key = why(store.share("in/file", None).await);
    assert!(no_key.contains("AWS_ACCESS_KEY_ID"), "{no_key}");
}

/// What Azure is given is made here again, in the way its documentation of
/// a service SAS says: it allows to read one blob, and nothing else.
#[tokio::test]
async fn an_address_in_azure_reads_one_blob_until_it_ends() {
    // An address with the account in its path is what an emulator has.
    let bucket = Bucket::start("me/box", 1000).await;
    bucket.put("in/a file+1", b"12345");
    let key = STANDARD.encode("an example of a key");
    let endpoint = format!("{}/me", bucket.endpoint());
    let all = format!("AccountName=me;AccountKey={key};BlobEndpoint={endpoint};");
    let said = [("AZURE_STORAGE_CONNECTION_STRING", all.as_str())];
    let store = reached(&bucket, "az", &said).await;

    let ten_days = Duration::from_hours(240);
    let shared = store.share("in/a file+1", Some(ten_days)).await.unwrap();
    let at = |name| of(&shared.url, name);
    assert_eq!((at("sp"), at("sr")), ("r".into(), "b".into()));
    let ends = at("se");
    assert_eq!(shared.until.as_deref(), Some(ends.as_str()));
    let signed = format!(
        "r\n\n{ends}\n/blob/me/box/in/a file+1\n\n\n\n{}\nb\n\n\n\n\n\n\n",
        at("sv")
    );
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"an example of a key");
    let signature = hmac::sign(&key, signed.as_bytes());
    assert_eq!(at("sig"), STANDARD.encode(signature));

    assert_eq!(fetched(&shared.url).await, b"12345");
}

/// The address would hold the token, and with it all that the token allows.
#[tokio::test]
async fn a_token_for_azure_is_not_given_away() {
    let bucket = Bucket::start("box", 1000).await;
    let said = [
        ("AZURE_STORAGE_ACCOUNT", "me"),
        ("AZURE_STORAGE_SAS_TOKEN", "sv=1&sp=rwdl&sig=secret"),
    ];
    let store = reached(&bucket, "az", &said).await;
    let why = why(store.share("in/file", None).await);
    assert!(why.contains("AZURE_STORAGE_KEY"), "{why}");
    assert!(!why.contains("secret"), "{why}");
}
