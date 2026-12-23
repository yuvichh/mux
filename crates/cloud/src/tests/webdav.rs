//! Loopback DAV share, rooted below the origin. A directory has no body.

use super::bucket::{decoded, read_head};
use super::{Asked, Cloud, Hash, Objects, Sample, Store, Stored, Tree, check, check_source, paths};
use crate::webdav::Dav;
use model::place::{Failure, Room, Source};
use opendal::raw::percent_encode_path;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type Files = BTreeMap<String, Option<Vec<u8>>>;

fn at(path: &str) -> Cloud {
    Cloud {
        scheme: "webdav".into(),
        bucket: String::new(),
        ..super::at(path)
    }
}

fn config(pairs: &[(&str, &str)]) -> Result<Dav, Failure> {
    Dav::new(&|key| {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| (*v).into())
    })
}

#[test]
fn the_endpoint_and_account_bind_sync_state_but_credentials_are_private() {
    let endpoint = ("MUX_WEBDAV_ENDPOINT", "https://example.org/dav");
    let user = ("MUX_WEBDAV_USERNAME", "alice");
    let password = ("MUX_WEBDAV_PASSWORD", "private");
    let token = ("MUX_WEBDAV_TOKEN", "private");
    for invalid in [
        vec![],
        vec![(endpoint.0, "file:///tmp")],
        vec![(endpoint.0, "https://u:private@example.org/")],
        vec![(endpoint.0, "https://example.org/?private")],
        vec![endpoint, user],
        vec![endpoint, password],
        vec![endpoint, user, password, token],
    ] {
        let error = config(&invalid).unwrap_err().to_string();
        assert!(error.contains("MUX_WEBDAV_"));
        assert!(!error.contains("private"));
    }
    let basic = config(&[endpoint, user, password]).unwrap();
    let bearer = config(&[endpoint, token]).unwrap();
    assert!(!format!("{bearer:?}").contains("private"));
    assert_ne!(basic.namespace, bearer.namespace);
    assert_ne!(
        basic.namespace,
        config(&[endpoint, (user.0, "bob"), password])
            .unwrap()
            .namespace
    );
    assert_ne!(
        basic.namespace,
        config(&[(endpoint.0, "https://example.org/else"), user, password])
            .unwrap()
            .namespace
    );
    assert_eq!(
        basic.namespace,
        config(&[endpoint, user, (password.0, "new")])
            .unwrap()
            .namespace
    );
}

async fn share() -> (Store, Arc<Mutex<Files>>) {
    let (store, files, _) = counted_share().await;
    (store, files)
}

/// A share, and how many requests it has answered.
async fn counted_share() -> (Store, Arc<Mutex<Files>>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/share/", listener.local_addr().unwrap());
    let dav = config(&[
        ("MUX_WEBDAV_ENDPOINT", &endpoint),
        ("MUX_WEBDAV_TOKEN", "test"),
    ])
    .unwrap();
    let files = Arc::new(Mutex::new(Files::from([(String::new(), None)])));
    let (serving, asked) = (files.clone(), Arc::new(AtomicUsize::new(0)));
    let counter = asked.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            // Each connection is for one request.
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(answer(socket, serving.clone()));
        }
    });
    (dav.store(&at("")).unwrap(), files, asked)
}

fn etag(body: &[u8]) -> String {
    format!("\"{}\"", Hash::of(body))
}

fn properties(files: &Files, key: &str, children: bool) -> Vec<u8> {
    let mut xml = String::from("<D:multistatus xmlns:D=\"DAV:\">");
    for (path, body) in files {
        let parent = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        if path != key && (!children || parent != key) {
            continue;
        }
        if key == "incomplete" && children || key == "broken-stat" {
            continue;
        }
        let url = percent_encode_path(path);
        let props = body.as_ref().map_or_else(|| "<D:resourcetype><D:collection/></D:resourcetype>".to_owned(), |b| format!("<D:resourcetype/><D:getcontentlength>{}</D:getcontentlength><D:getetag>{}</D:getetag>", b.len(), etag(b)));
        write!(xml, "<D:response><D:href>/share/{url}</D:href><D:propstat><D:prop>{props}<D:getlastmodified>Sun, 01 May 2022 06:39:47 GMT</D:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>").unwrap();
    }
    xml.push_str("</D:multistatus>");
    xml.into_bytes()
}

async fn answer(mut socket: TcpStream, files: Arc<Mutex<Files>>) {
    let Some(request) = read_head(&mut socket).await else {
        return;
    };
    let header = |name: &str| {
        request.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    };
    let mut words = request.split_whitespace();
    let method = words.next().unwrap();
    let path = decoded(words.next().unwrap());
    let key = path.strip_prefix("/share/").unwrap().trim_end_matches('/');
    let mut sent = vec![0; header("content-length").unwrap_or("0").parse().unwrap()];
    socket.read_exact(&mut sent).await.unwrap();
    let mut extra = String::new();
    let (status, body) = {
        let mut files = files.lock().unwrap();
        let file = files.get(key).and_then(Option::as_ref);
        let depth = header("depth") == Some("1");
        match method {
            _ if header("authorization") != Some("Bearer test") => (401, vec![]),
            _ if header("if-match").is_some_and(|tag| file.is_none_or(|b| etag(b) != tag)) => {
                (412, vec![])
            }
            "PROPFIND" if depth && key == "denied" => (403, vec![]),
            "PROPFIND" if key == "private" => (401, b"sensitive error page".to_vec()),
            "PROPFIND" if String::from_utf8_lossy(&sent).contains("quota-") => {
                assert_eq!(header("depth"), Some("0"));
                assert!(path.ends_with('/') == file.is_none(), "{path}");
                (207, files["quota"].clone().unwrap())
            }
            "PROPFIND" if files.contains_key(key) => (207, properties(&files, key, depth)),
            "MKCOL" | "PUT" => {
                files.insert(key.to_owned(), (method == "PUT").then_some(sent));
                (201, vec![])
            }
            "GET" if key == "ignores-range" => (200, file.unwrap().clone()),
            "GET" => {
                let bytes = file.unwrap();
                let (start, end) = header("range")
                    .unwrap()
                    .strip_prefix("bytes=")
                    .unwrap()
                    .split_once('-')
                    .unwrap();
                let (start, end) = (
                    start.parse::<usize>().unwrap(),
                    end.parse::<usize>().unwrap(),
                );
                extra = format!("Content-Range: bytes {start}-{end}/{}\r\n", bytes.len());
                (206, bytes[start..=end].to_vec())
            }
            "COPY" => {
                assert_eq!(header("overwrite"), Some("F"));
                let dest = decoded(
                    header("destination")
                        .unwrap()
                        .split_once("/share/")
                        .unwrap()
                        .1,
                );
                let old = files[key].clone();
                files.insert(dest, old);
                (201, vec![])
            }
            "DELETE" => {
                files.remove(key);
                (204, vec![])
            }
            _ => (404, vec![]),
        }
    };
    let head = format!(
        "HTTP/1.1 {status} DAV\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n",
        body.len()
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    socket.write_all(&body).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_says_how_much_room_there_is() {
    let (store, files) = share().await;
    let says = |known: &str, unknown: &str| {
        let part = |props: &str, status: &str| {
            format!(
                "<d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 {status}</d:status>\
                 </d:propstat>"
            )
        };
        let (known, unknown) = (part(known, "200 OK"), part(unknown, "404 Not Found"));
        let xml = format!(
            "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\"><d:response>\
             <d:href>/share/</d:href>{unknown}{known}</d:response></d:multistatus>"
        );
        let mut files = files.lock().unwrap();
        files.insert("quota".into(), Some(xml.into_bytes()));
        files.insert("folder".into(), None);
        files.insert("folder/file".into(), Some(b"abc".to_vec()));
    };
    let used = "<d:quota-used-bytes>30</d:quota-used-bytes>";
    let free = "<d:quota-available-bytes>70</d:quota-available-bytes>";
    says(&format!("{used}{free}"), "");
    let whole = Room {
        total: Some(100),
        used: Some(30),
        free: Some(70),
    };
    for path in ["", "folder", "folder/file"] {
        assert_eq!(store.room(path).await, Ok(Some(whole)), "{path}");
    }

    // Nextcloud has -3 for a folder without a limit.
    let no_limit = "<d:quota-available-bytes>-3</d:quota-available-bytes>";
    for (known, unknown) in [
        (format!("{used}{no_limit}"), ""),
        (used.to_owned(), "<d:quota-available-bytes/>"),
    ] {
        says(&known, unknown);
        let only_used = Room {
            used: Some(30),
            ..Room::default()
        };
        assert_eq!(store.room("folder").await, Ok(Some(only_used)));
    }

    says("", "<d:quota-available-bytes/><d:quota-used-bytes/>");
    let nothing = store.room("folder").await.unwrap_err().to_string();
    assert!(nothing.contains("does not say"), "{nothing}");
    let absent = store.room("nowhere").await;
    assert!(matches!(absent, Err(Failure::Absent(_))), "{absent:?}");
    let refused = store.room("private").await.unwrap_err().to_string();
    assert!(!refused.contains("sensitive"), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn webdav_passes_source_and_sink_conformance() {
    let (store, _) = share().await;
    let tmp = tempfile::tempdir().unwrap();
    check(|tree: &Arc<Tree>, name| {
        Arc::new(Stored::inside(
            &store,
            tree.clone(),
            name,
            &tmp.path().join(name),
        ))
    })
    .await
    .unwrap();
    let source = Objects::over(store.operator, &at("any-order/sample"), Asked::default())
        .await
        .unwrap();
    check_source(&source, &Sample::new().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_failed_stat_is_not_an_absent_destination_and_filters_prune_before_listing() {
    use model::filter::{Action, Rules, Selection};
    let (store, files) = share().await;
    files.lock().unwrap().insert("broken-stat".into(), None);
    assert!(store.inventory("broken-stat", "dir").await.is_err());
    files.lock().unwrap().remove("broken-stat");
    let error = store
        .inventory("private", "dir")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("MUX_WEBDAV_TOKEN") && !error.contains("sensitive"));
    files.lock().unwrap().insert("denied".into(), None);
    assert!(store.inventory("", "dir").await.is_err());
    let rules: Rules = [(Action::Exclude, "denied/".parse().unwrap())]
        .into_iter()
        .collect();
    let mut selection = Selection::new(&rules);
    let inventory = store
        .inventory_filtered("", "dir", &mut selection)
        .await
        .unwrap();
    assert!(inventory.tree().is_some());
    assert!(selection.excluded.contains("denied"));

    // Nor is a folder listed that lies too deep.
    let store = store.operator;
    let shallow = |depth| {
        let mut selection = Selection {
            depth,
            ..Selection::default()
        };
        let store = store.clone();
        async move {
            let looked =
                Objects::look_filtered(store, &at(""), Asked::default(), &mut selection).await;
            looked.map_err(|stopped| stopped.why)
        }
    };
    assert_eq!(
        paths(&shallow(Some(1)).await.unwrap()).await,
        ["/", "denied/"]
    );
    assert!(shallow(Some(2)).await.is_err());
}

#[tokio::test]
async fn a_path_that_is_written_as_a_folder_is_listed_at_once() {
    let (store, files, asked) = counted_share().await;
    files.lock().unwrap().extend([
        ("dir".to_owned(), None),
        ("dir/file".to_owned(), Some(b"text".to_vec())),
        ("private".to_owned(), None),
    ]);
    let look = |path: &str, folder| {
        let place = Cloud { folder, ..at(path) };
        let store = store.operator.clone();
        async move { Objects::over(store, &place, Asked::default()).await }
    };
    for (folder, expected) in [(true, 1), (false, 2)] {
        let before = asked.load(Ordering::SeqCst);
        let found = look("dir", folder).await.unwrap();
        assert_eq!(paths(&found).await, ["/", "file"]);
        assert_eq!(asked.load(Ordering::SeqCst) - before, expected);
    }
    // What is no folder is told apart from one that is not there, and from
    // one that cannot be listed.
    let file = look("dir/file", true).await.unwrap_err();
    assert!(matches!(&file, Failure::Fatal(why) if why.contains("Remove the trailing `/`")));
    let nothing = look("nothing", true).await.unwrap_err();
    assert!(matches!(nothing, Failure::Absent(_)), "{nothing}");
    let refused = look("private", true).await.unwrap_err();
    assert!(refused.to_string().contains("MUX_WEBDAV_TOKEN"));
}

#[tokio::test]
async fn webdav_checks_collections_ranges_and_versions_before_removal() {
    let (store, files) = share().await;
    let key = "root/a %é#";
    files.lock().unwrap().extend([
        ("root".into(), None),
        ("root/empty".into(), None),
        (key.into(), Some(b"one".to_vec())),
        ("incomplete".into(), None),
        ("denied".into(), None),
        ("ignores-range".into(), Some(b"abc".to_vec())),
    ]);
    for bad in ["incomplete", "denied"] {
        assert!(store.inventory(bad, "dir").await.is_err());
        assert!(store.rmdir(bad).await.is_err());
        assert!(files.lock().unwrap().contains_key(bad));
    }
    assert!(
        store
            .inventory("missing", "dir")
            .await
            .unwrap()
            .tree()
            .is_none()
    );
    let bad = store.inventory("ignores-range", "file").await.unwrap();
    assert!(bad.read("", 1, 2).await.is_err());
    let source = Objects::over(store.operator.clone(), &at("root/"), Asked::default())
        .await
        .unwrap();
    assert_eq!(paths(&source).await, ["/", "a %é#", "empty/"]);
    let inv = store.inventory("root", "dir").await.unwrap();
    assert!(inv.directories());
    assert_eq!(inv.read("a %é#", 1, 2).await.unwrap(), b"ne");
    inv.make_folder_at("saved").await.unwrap();
    inv.backup("a %é#", "saved/old").await.unwrap();
    assert_eq!(files.lock().unwrap()["saved/old"], Some(b"one".to_vec()));
    files
        .lock()
        .unwrap()
        .insert(key.into(), Some(b"two".to_vec()));
    assert!(matches!(
        inv.remove("a %é#", false, false).await,
        Err(Failure::Changed(_))
    ));
    assert!(source.read(1, 0, 3).await.is_err());
    files.lock().unwrap().insert("root/empty/new".into(), None);
    assert!(inv.remove("empty", true, false).await.is_err());
    assert!(files.lock().unwrap().contains_key("root/empty"));
}
