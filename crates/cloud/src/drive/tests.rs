//! Drive v3 over a loopback socket. Each case scripts the exact sequence
//! of responses, including a disconnect between two commands.
use super::*;
use crate::stored::PART;
use fs::Folder;
use model::artifact::DEFAULT_CHUNK_SIZE;
use model::filter::{Rules, Selection};
use ring::digest::{SHA256, digest};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn server() -> (Drive, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut drive =
        Drive::new(&|name| (name == "MUX_GDRIVE_ACCESS_TOKEN").then(|| "test".to_owned())).unwrap();
    drive.base = format!("http://{}", listener.local_addr().unwrap());
    (drive, listener)
}

fn drive_store(drive: Drive) -> crate::Store {
    let place = model::location::Cloud {
        scheme: "gdrive".into(),
        bucket: String::new(),
        path: String::new(),
        folder: true,
    };
    let mut store = crate::Store::over(crate::Operator::new(crate::memory()).unwrap(), &place);
    store.native = Some(Arc::new(drive));
    store
}

async fn answer(
    listener: &TcpListener,
    request: &str,
    status: u16,
    headers: &str,
    body: &str,
) -> (String, Vec<u8>) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut raw = Vec::new();
    while !raw.ends_with(b"\r\n\r\n") {
        raw.push(socket.read_u8().await.unwrap());
    }
    let head = String::from_utf8(raw).unwrap();
    assert!(head.starts_with(request), "{head}");
    let head = head.to_ascii_lowercase();
    assert!(head.contains("authorization: bearer test"));
    let len = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap_or("0")
        .parse()
        .unwrap();
    let mut sent = vec![0; len];
    socket.read_exact(&mut sent).await.unwrap();
    let response = format!(
        "HTTP/1.1 {status} Answer\r\n{headers}Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
    (head, sent)
}

async fn root(listener: &TcpListener) {
    answer(
        listener,
        "GET /drive/v3/files/root?",
        200,
        "",
        r#"{"id":"home"}"#,
    )
    .await;
}

fn file(sha: &str, size: usize) -> serde_json::Value {
    json!({"id":"old", "name":"data", "mimeType":"application/octet-stream", "size":size.to_string(), "sha256Checksum":sha, "version":"1"})
}

async fn send(drive: &Drive, temp: &Path) -> Result<(), Failure> {
    let scanned = fs::scan(&temp.join("data"), DEFAULT_CHUNK_SIZE).unwrap();
    let size = scanned.tree.total_size();
    let folder = Folder::whole(Arc::new(scanned.tree), scanned.root);
    let upload = Upload {
        key: "data",
        place: "gdrive://data",
        folder: Some(&folder),
        file: 0,
        size,
        modified: None,
        staging: &temp.join("stage"),
        progress: &Arc::default(),
    };
    let drive: &dyn Native = drive;
    let old = drive.file("data").await?;
    drive.put(upload, old.as_ref()).await
}

use std::path::Path;

#[tokio::test]
async fn resume_uses_the_offset_drive_kept_even_after_a_restart() {
    let (drive, listener) = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let bytes = vec![42; PART + 13];
    std::fs::write(tmp.path().join("data"), &bytes).unwrap();
    let sha = model::hex::encode(digest(&SHA256, &bytes).as_ref());
    let location = format!(
        "Location: {}/upload/drive/v3/files?upload_id=secret\r\n",
        drive.base
    );
    let count = bytes.len();
    let replies = tokio::spawn(async move {
        root(&listener).await;
        answer(
            &listener,
            "GET /drive/v3/files?",
            200,
            "",
            r#"{"files":[]}"#,
        )
        .await;
        let (head, fields) = answer(
            &listener,
            "POST /upload/drive/v3/files?",
            200,
            &location,
            "",
        )
        .await;
        assert!(head.contains("uploadtype=resumable"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fields).unwrap()["parents"][0],
            "home"
        );
        let (head, chunk) = answer(
            &listener,
            "PUT /upload/",
            308,
            "Range: bytes=0-8388607\r\n",
            "",
        )
        .await;
        assert!(head.contains(&format!("content-range: bytes 0-8388607/{count}")));
        assert_eq!(chunk, bytes[..PART]);
        answer(&listener, "PUT /upload/", 503, "", "").await;
        root(&listener).await;
        answer(
            &listener,
            "GET /drive/v3/files?",
            200,
            "",
            r#"{"files":[]}"#,
        )
        .await;
        let (head, empty) = answer(
            &listener,
            "PUT /upload/",
            308,
            "Range: bytes=0-8388609\r\n",
            "",
        )
        .await;
        assert!(head.contains(&format!("content-range: bytes */{count}")));
        assert_eq!(empty, b"");
        let (head, last) = answer(
            &listener,
            "PUT /upload/",
            200,
            "",
            &file(&sha, count).to_string(),
        )
        .await;
        assert!(head.contains(&format!("content-range: bytes 8388610-8388620/{count}")));
        assert_eq!(last, bytes[PART + 2..]);
    });
    let error = send(&drive, tmp.path()).await.unwrap_err();
    assert!(matches!(error, Failure::Unreachable(_)));
    assert!(!error.to_string().contains("secret"));
    let (mut next, _) = server().await;
    next.base = drive.base;
    send(&next, tmp.path()).await.unwrap();
    replies.await.unwrap();
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn an_empty_update_uses_the_old_id_and_rejects_an_incorrect_digest() {
    let (drive, listener) = server().await;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("data"), []).unwrap();
    let replies = tokio::spawn(async move {
        root(&listener).await;
        answer(
            &listener,
            "GET /drive/v3/files?",
            200,
            "",
            &json!({"files":[file("wrong",3)]}).to_string(),
        )
        .await;
        let (head, _) = answer(
            &listener,
            "PATCH /upload/drive/v3/files/old?",
            200,
            "",
            &file("wrong", 0).to_string(),
        )
        .await;
        assert!(head.contains("uploadtype=multipart"));
    });
    assert!(matches!(
        send(&drive, tmp.path()).await,
        Err(Failure::Corrupt(_))
    ));
    replies.await.unwrap();
}

#[tokio::test]
async fn ambiguous_names_on_different_pages_stop_a_write() {
    let (drive, listener) = server().await;
    let replies = tokio::spawn(async move {
        root(&listener).await;
        answer(
            &listener,
            "GET /drive/v3/files?",
            200,
            "",
            &json!({"files":[file("a",1)],"nextPageToken":"next"}).to_string(),
        )
        .await;
        let (head, _) = answer(
            &listener,
            "GET /drive/v3/files?",
            200,
            "",
            &json!({"files":[file("b",1)]}).to_string(),
        )
        .await;
        assert!(head.contains("pagetoken=next"));
    });
    assert!(
        drive
            .find("data")
            .await
            .unwrap_err()
            .to_string()
            .contains("duplicates")
    );
    replies.await.unwrap();
    assert_eq!(escaped("it's\\here"), "it\\'s\\\\here");
}

/// The last chunk is committed only when Drive acknowledges the file.
/// A large upload can outlast the supplier timeout many times over.
#[tokio::test(flavor = "multi_thread")]
async fn a_drive_upload_making_progress_outlasts_the_source_timeout() {
    let (drive, listener) = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let bytes = vec![42; 3 * 256 * 1024];
    let sha = model::hex::encode(digest(&SHA256, &bytes).as_ref());
    let count = bytes.len();
    let path = tmp.path().join("data");
    std::fs::write(&path, bytes).unwrap();
    let scanned = fs::scan(&path, DEFAULT_CHUNK_SIZE).unwrap();
    let source = Arc::new(Folder::whole(Arc::new(scanned.tree), scanned.root));
    let location = format!(
        "Location: {}/upload/drive/v3/files?upload_id=test\r\n",
        drive.base
    );
    let replies = tokio::spawn(async move {
        root(&listener).await;
        for _ in 0..2 {
            answer(
                &listener,
                "GET /drive/v3/files?",
                200,
                "",
                r#"{"files":[]}"#,
            )
            .await;
        }
        answer(
            &listener,
            "POST /upload/drive/v3/files?",
            200,
            &location,
            "",
        )
        .await;
        for end in [262_143, 524_287] {
            tokio::time::sleep(Duration::from_millis(550)).await;
            answer(
                &listener,
                "PUT /upload/",
                308,
                &format!("Range: bytes=0-{end}\r\n"),
                "",
            )
            .await;
        }
        tokio::time::sleep(Duration::from_millis(550)).await;
        answer(
            &listener,
            "PUT /upload/",
            200,
            "",
            &file(&sha, count).to_string(),
        )
        .await;
    });
    let store = drive_store(drive);
    let staging = tmp.path().join("staging");
    let result = engine::copy(
        vec![source],
        None,
        DEFAULT_CHUNK_SIZE,
        |tree| Arc::new(crate::Stored::inside(&store, tree.clone(), "", &staging)),
        engine::Options {
            stall_timeout: Duration::from_secs(1),
            ..engine::Options::default()
        },
        Arc::new(|_| {}),
    )
    .await;
    replies.await.unwrap();
    assert_eq!(result.unwrap().fetched, count as u64);
}

#[test]
fn drive_times_round_trip_to_milliseconds_on_either_side_of_the_epoch() {
    for seconds in [-1, 0, 1_700_000_000] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("data");
        std::fs::write(&path, b"").unwrap();
        let scanned = fs::scan(&path, DEFAULT_CHUNK_SIZE).unwrap();
        let folder = Folder::whole(Arc::new(scanned.tree), scanned.root);
        let upload = Upload {
            key: "data",
            place: "gdrive://data",
            folder: Some(&folder),
            file: 0,
            size: 0,
            modified: Some(Timestamp {
                seconds,
                nanos: 987_654_321,
            }),
            staging: tmp.path(),
            progress: &Arc::default(),
        };
        let mut item = file("checksum", 0);
        item["modifiedTime"] = upload.metadata("data", "folder", true)["modifiedTime"].clone();
        let answer: Item = serde_json::from_value(item).unwrap();
        assert_eq!(
            answer.modified(),
            Some(Timestamp {
                seconds,
                nanos: 987_000_000
            })
        );
    }
}

#[tokio::test]
async fn a_session_can_only_send_data_to_the_drive_upload_api() {
    let (drive, _listener) = server().await;
    for bad in [
        "https://example.org/upload/drive/v3/files?upload_id=secret".to_owned(),
        format!(
            "{}/upload/drive/v3/files-other?upload_id=secret",
            drive.base
        ),
        format!(
            "{}/upload/drive/v3/files/id/permissions?upload_id=secret",
            drive.base
        ),
        format!("{}/drive/v3/files", drive.base),
    ] {
        let error = drive.session(&bad).unwrap_err();
        assert!(!error.to_string().contains("secret"));
    }
    for good in ["/upload/drive/v3/files", "/upload/drive/v3/files/abc_123-4"] {
        assert!(
            drive
                .session(&format!("{}{good}?upload_id=session", drive.base))
                .is_ok()
        );
    }
}

#[tokio::test]
async fn an_expired_session_restarts_at_byte_zero() {
    let (drive, listener) = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let data = b"start over";
    std::fs::write(tmp.path().join("data"), data).unwrap();
    let sha = model::hex::encode(digest(&SHA256, data).as_ref());
    let base = drive.base.clone();
    let replies = tokio::spawn(async move {
        root(&listener).await;
        for id in ["old", "new"] {
            answer(
                &listener,
                "GET /drive/v3/files?",
                200,
                "",
                r#"{"files":[]}"#,
            )
            .await;
            if id == "new" {
                let (head, body) = answer(
                    &listener,
                    "PUT /upload/drive/v3/files?upload_id=old ",
                    404,
                    "",
                    "",
                )
                .await;
                assert!(head.contains("content-range: bytes */10"));
                assert_eq!(body, b"");
            }
            let location = format!("Location: {base}/upload/drive/v3/files?upload_id={id}\r\n");
            answer(
                &listener,
                "POST /upload/drive/v3/files?",
                200,
                &location,
                "",
            )
            .await;
            let status = if id == "old" { 503 } else { 200 };
            let (head, body) = answer(
                &listener,
                &format!("PUT /upload/drive/v3/files?upload_id={id} "),
                status,
                "",
                &file(&sha, data.len()).to_string(),
            )
            .await;
            assert!(head.contains("content-range: bytes 0-9/10"));
            assert_eq!(body, data);
        }
    });
    assert!(matches!(
        send(&drive, tmp.path()).await,
        Err(Failure::Unreachable(_))
    ));
    send(&drive, tmp.path()).await.unwrap();
    replies.await.unwrap();
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn a_drive_sync_cannot_remove_a_file_that_changed_after_the_listing() {
    let (drive, listener) = server().await;
    let replies = tokio::spawn(async move {
        root(&listener).await;
        let mut item = file("sha", 12);
        for version in ["1", "2"] {
            item["version"] = json!(version);
            answer(
                &listener,
                "GET /drive/v3/files?",
                200,
                "",
                &json!({"files":[item]}).to_string(),
            )
            .await;
        }
    });
    let store = drive_store(drive);
    let listed = store.inventory("", "root").await.unwrap();
    assert_eq!(listed.tree().unwrap().total_size(), 12);
    let refused = listed.remove("data", false, true).await;
    assert!(matches!(refused, Err(Failure::Changed(_))), "{refused:?}");
    replies.await.unwrap();
}

/// A document that lives only in Drive cannot be copied. It can be removed,
/// and is in the bin then.
#[tokio::test]
async fn a_document_that_is_no_file_can_be_removed() {
    let (drive, listener) = server().await;
    let document = "application/vnd.google-apps.document";
    let notes = json!({"id":"doc", "name":"Notes", "mimeType":document, "version":"1"});
    let listing = json!({ "files": [notes] }).to_string();
    let replies = tokio::spawn(async move {
        root(&listener).await;
        for _ in 0..2 {
            answer(&listener, "GET /drive/v3/files?", 200, "", &listing).await;
        }
        let (_, body) = answer(&listener, "PATCH /drive/v3/files/doc ", 200, "", "{}").await;
        let asked: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(asked, json!({"trashed":true}));
    });
    let store = drive_store(drive);
    let mut all = Selection::of_all(&Rules::default());
    let listed = store.inventory_filtered("", "root", &mut all).await;
    let listed = listed.unwrap();
    assert!(all.leftovers.unwrap().iter().eq(["Notes"]));
    listed.remove("Notes", false, true).await.unwrap();
    replies.await.unwrap();
}

#[tokio::test]
async fn drive_sync_backs_up_by_id_before_moving_the_original_to_the_bin() {
    let (drive, listener) = server().await;
    let replies = tokio::spawn(async move {
        root(&listener).await;
        let lookup = "GET /drive/v3/files?";
        let listing = json!({"files":[file("sha", 12)]}).to_string();
        // Initial listing, then confirmation of the version before backup.
        for _ in 0..2 {
            answer(&listener, lookup, 200, "", &listing).await;
        }
        for (name, id) in [(".mux-trash", "trash"), ("123", "run")] {
            let dir = json!({"name":name, "id":id, "mimeType":FOLDER});
            answer(
                &listener,
                lookup,
                200,
                "",
                &json!({"files":[dir]}).to_string(),
            )
            .await;
        }
        let (_, body) = answer(
            &listener,
            "POST /drive/v3/files/old/copy ",
            200,
            "",
            r#"{"id":"backup"}"#,
        )
        .await;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            json!({"name":"data","parents":["run"]})
        );
        answer(&listener, lookup, 200, "", &listing).await;
        let (_, body) = answer(&listener, "PATCH /drive/v3/files/old ", 200, "", "{}").await;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            json!({"trashed":true})
        );
    });
    let listing = drive_store(drive).inventory("", "root").await.unwrap();
    listing.backup("data", ".mux-trash/123/data").await.unwrap();
    listing.remove("data", false, true).await.unwrap();
    replies.await.unwrap();
}

#[tokio::test]
async fn objects_from_drive_exposes_native_sha256_and_reads_ranges() {
    use model::artifact::FileDigest;
    use model::place::Source;

    let (drive, listener) = server().await;
    let payload = b"hello drive checksum";
    let sha = model::hex::encode(digest(&SHA256, payload).as_ref());
    let expected: FileDigest = format!("sha256:{sha}").parse().unwrap();
    let sha_for_server = sha.clone();
    let replies = tokio::spawn(async move {
        root(&listener).await;
        let listing = json!({"files":[file(&sha_for_server, payload.len())]}).to_string();
        answer(&listener, "GET /drive/v3/files?", 200, "", &listing).await;
        // Metadata check + ranged media download on Source::read (not on describe/digest).
        answer(
            &listener,
            "GET /drive/v3/files/old?",
            200,
            "",
            &file(&sha_for_server, payload.len()).to_string(),
        )
        .await;
        let (head, _) = answer(
            &listener,
            "GET /drive/v3/files/old?alt=media ",
            206,
            "",
            "drive",
        )
        .await;
        assert!(head.contains("range: bytes=6-10"), "{head}");
    });

    let place = model::location::Cloud {
        scheme: "gdrive".into(),
        bucket: String::new(),
        path: String::new(),
        folder: true,
    };
    let op = crate::Operator::new(crate::memory()).unwrap();
    let objects = crate::Objects::from_drive(
        op,
        Arc::new(drive),
        &place,
        crate::Asked::default(),
        &mut model::filter::Selection::default(),
    )
    .await
    .unwrap();
    let desc = objects.describe().await.unwrap();
    assert_eq!(desc.known[1].digest, Some(expected));
    assert_eq!(desc.known[1].validator, b"1");
    let tree = model::artifact::Tree::new("gdrive", DEFAULT_CHUNK_SIZE, desc.entries).unwrap();
    // digest() returns the Drive sha256Checksum immediately without issuing any HTTP media GET.
    let computed = engine::inspect::digest(&objects, &tree, &desc.known, 1)
        .await
        .unwrap();
    assert_eq!(computed, expected);
    // Reading a byte range verifies metadata version and fetches only bytes 6..=10.
    let slice = objects.read(1, 6, 5).await.unwrap();
    assert_eq!(slice, b"drive");
    replies.await.unwrap();
}

#[tokio::test]
async fn drive_says_how_much_is_used_and_how_much_may_be() {
    let (drive, listener) = server().await;
    let replies = tokio::spawn(async move {
        let about = "GET /drive/v3/about?fields=storageQuota ";
        for body in [
            r#"{"storageQuota":{"limit":"100","usage":"30","usageInDrive":"10"}}"#,
            r#"{"storageQuota":{"usage":"30","usageInDrive":"10"}}"#,
            r#"{"storageQuota":{"limit":"20","usage":"30"}}"#,
        ] {
            answer(&listener, about, 200, "", body).await;
        }
    });
    let store = drive_store(drive);
    let mut said = Vec::new();
    for _ in 0..3 {
        let room = store.room("a folder").await.unwrap().unwrap();
        said.push((room.total, room.used, room.free));
    }
    let used = Some(30);
    let whole = (Some(100), used, Some(70));
    assert_eq!(said, [whole, (None, used, None), (Some(20), used, Some(0))]);
    replies.await.unwrap();
}

/// What is open to anyone has a permission that says so, and what a person
/// or a domain was given is not taken from them.
#[tokio::test]
async fn drive_opens_a_file_to_anyone_and_takes_that_back() {
    let (drive, listener) = server().await;
    let replies = tokio::spawn(async move {
        root(&listener).await;
        let one = json!({"files": [file("x", 5)]}).to_string();
        let lookup = "GET /drive/v3/files?";
        answer(&listener, lookup, 200, "", &one).await;
        let open = "POST /drive/v3/files/old/permissions?fields=id ";
        let (_, sent) = answer(&listener, open, 200, "", r#"{"id":"anyoneWithLink"}"#).await;
        let sent: serde_json::Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(sent, json!({"role": "reader", "type": "anyone"}));
        let links = "GET /drive/v3/files/old?fields=webContentLink,webViewLink ";
        let said = r#"{"webContentLink":"https://fetch","webViewLink":"https://look"}"#;
        answer(&listener, links, 200, "", said).await;

        let all = "GET /drive/v3/files/old/permissions?";
        let said = r#"{"permissions":[{"id":"1","type":"user"},{"id":"any","type":"anyone"},
            {"id":"2","type":"domain"}]}"#;
        answer(&listener, lookup, 200, "", &one).await;
        answer(&listener, all, 200, "", said).await;
        let gone = "DELETE /drive/v3/files/old/permissions/any ";
        answer(&listener, gone, 204, "", "").await;

        answer(&listener, lookup, 200, "", &one).await;
        let said = r#"{"permissions":[{"id":"1","type":"user"}]}"#;
        answer(&listener, all, 200, "", said).await;
        // One that is to end is refused before anything is opened.
        answer(&listener, lookup, 200, "", &one).await;
    });
    let store = drive_store(drive);
    let shared = store.share("data", None).await.unwrap();
    assert_eq!(shared.url, "https://fetch");
    assert_eq!(shared.until, None);
    store.unshare("data").await.unwrap();
    let none = store.unshare("data").await;
    assert_eq!(
        none,
        Err(Failure::Absent("gdrive://data has no link.".into()))
    );
    let ends = store.share("data", Some(Duration::from_hours(1))).await;
    let Err(Failure::Fatal(why)) = ends else {
        panic!("{ends:?}")
    };
    assert!(why.contains("mux link --remove gdrive://data"), "{why}");
    replies.await.unwrap();
}

#[tokio::test]
async fn drive_touch_and_server_side_move_use_native_api() {
    let (drive, listener) = server().await;
    let replies = tokio::spawn(async move {
        root(&listener).await;
        let lookup = "GET /drive/v3/files?";
        // touch: find("draft.txt") -> None, then an empty file with its time.
        answer(&listener, lookup, 200, "", r#"{"files":[]}"#).await;
        let mut made = file(
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            0,
        );
        made["name"] = json!("draft.txt");
        let upload = "POST /upload/drive/v3/files?";
        let (_, created) = answer(&listener, upload, 200, "", &made.to_string()).await;
        let created = String::from_utf8(created).unwrap();
        assert!(created.contains(r#""name":"draft.txt""#), "{created}");
        assert!(
            created.contains(r#""modifiedTime":"2023-11-14T22:15:23Z""#),
            "{created}"
        );

        // move_to("draft.txt", "Archive/final.txt", false):
        // 1) find("draft.txt") -> item id="old", name="draft.txt"
        let mut draft = file("sha", 4);
        draft["name"] = json!("draft.txt");
        answer(
            &listener,
            lookup,
            200,
            "",
            &json!({"files":[draft]}).to_string(),
        )
        .await;
        // 2) find("Archive/final.txt") -> directory("Archive", false) -> Archive id="arch"
        let arch = json!({"id":"arch","name":"Archive","mimeType":FOLDER});
        answer(
            &listener,
            lookup,
            200,
            "",
            &json!({"files":[arch]}).to_string(),
        )
        .await;
        // child("arch", "final.txt") -> None
        answer(&listener, lookup, 200, "", r#"{"files":[]}"#).await;
        // 3) PATCH /drive/v3/files/old?addParents=arch&removeParents=home
        let (head, body) = answer(
            &listener,
            "PATCH /drive/v3/files/old?",
            200,
            "",
            r#"{"id":"old"}"#,
        )
        .await;
        assert!(head.contains("addparents=arch"), "{head}");
        assert!(head.contains("removeparents=home"), "{head}");
        let patched: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(patched["name"], "final.txt");
    });

    let at = Timestamp {
        seconds: 1_700_000_123,
        nanos: 0,
    };
    let drive: &dyn Native = &drive;
    drive.touch("draft.txt", at).await.unwrap();
    let moved = drive.move_to("draft.txt", "Archive/final.txt", false).await;
    moved.unwrap();
    replies.await.unwrap();
}
