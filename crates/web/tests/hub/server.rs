//! A Hub and a different origin for signed downloads. Require the token at
//! the first and reject it at the second. A branch is never a download URL.
#[allow(
    dead_code,
    reason = "reuse the web test server's HTTP request and range parsers"
)]
#[path = "../origin/server.rs"]
mod http;

use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

pub(super) const COMMIT: &str = "0123456789012345678901234567890123456789";
pub(super) const TOKEN: &str = "hf_secret_for_tests";
pub(super) const SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

pub(super) struct File {
    pub path: String,
    pub bytes: Vec<u8>,
    pub digest: Option<String>,
}

pub(super) async fn start(files: Vec<File>) -> String {
    let files = Arc::new(files);
    let hub = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cdn = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/hub/", hub.local_addr().unwrap());
    let target = format!("http://{}", cdn.local_addr().unwrap());
    for (listener, redirect) in [(hub, Some(target)), (cdn, None)] {
        let files = files.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let files = files.clone();
                let redirect = redirect.clone();
                tokio::spawn(async move { answer(socket, &files, redirect.as_deref()).await });
            }
        });
    }
    endpoint
}

fn metadata(files: &[File]) -> Vec<u8> {
    let siblings: Vec<_> = files.iter().enumerate().rev().map(|(i, file)| {
        let mut item = json!({"rfilename":file.path, "blobId":format!("{i:040x}"), "size":file.bytes.len()});
        if let Some(hash) = &file.digest {
            item["lfs"] = json!({"sha256":hash,"size":file.bytes.len()});
        }
        item
    }).collect();
    let revision: Value = json!({"sha":COMMIT, "siblings":siblings});
    serde_json::to_vec(&revision).unwrap()
}

async fn answer(mut socket: TcpStream, files: &[File], redirect: Option<&str>) {
    let Some(head) = http::read_head(&mut socket).await else {
        return;
    };
    let path = head.split_whitespace().nth(1).unwrap();
    let header = |key: &str| {
        head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case(key).then_some(value.trim())
        })
    };
    let mut extra = String::new();
    let auth = header("authorization");
    let (status, body) = if let Some(target) = redirect {
        if auth != Some(&format!("Bearer {TOKEN}")) {
            (401, b"private-error".to_vec())
        } else if matches!(
            path,
            "/hub/api/models/org/sample/revision/main?blobs=true"
                | "/hub/api/datasets/org/sample/revision/v1?blobs=true"
                | "/hub/api/spaces/org/sample/revision/main?blobs=true"
                | "/hub/api/models/org/sample/revision/refs%2Fpr%2F8?blobs=true"
        ) {
            (200, metadata(files))
        } else if let Some(name) = ["", "datasets/", "spaces/"].iter().find_map(|prefix| {
            path.strip_prefix(&format!("/hub/{prefix}org/sample/resolve/{COMMIT}/"))
        }) {
            let commit = if name == "changed" { "other" } else { COMMIT };
            extra = format!(
                "X-Repo-Commit: {commit}\r\nLocation: {target}/{name}?sig=private-link\r\n"
            );
            (302, vec![])
        } else {
            (404, vec![])
        }
    } else if auth.is_some() || header("referer").is_some() {
        (403, vec![])
    } else if let Some(file) = files.iter().find(|file| {
        path == format!(
            "/{}?sig=private-link",
            file.path.replace(' ', "%20").replace('#', "%23")
        )
    }) {
        let size = file.bytes.len();
        let Some(http::Asked::Part(first, last)) =
            header("range").and_then(|value| http::parse_range(value, size))
        else {
            return;
        };
        extra = format!("Content-Range: bytes {first}-{last}/{size}\r\n");
        if file.path == "wrong-range" {
            (200, file.bytes.clone())
        } else if file.path == "missing" {
            (404, vec![])
        } else {
            (206, file.bytes[first..=last].to_vec())
        }
    } else {
        (404, vec![])
    };
    let reply = format!(
        "HTTP/1.1 {status} Hub\r\n{extra}Connection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    socket.write_all(reply.as_bytes()).await.unwrap();
    socket.write_all(&body).await.unwrap();
}
