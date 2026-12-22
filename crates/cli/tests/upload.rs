//! Drives the real binary against a web server that takes files.
#![cfg(feature = "web")]

#[path = "../../web/tests/origin/server.rs"]
#[allow(dead_code, reason = "only what reads a request is used here")]
mod http;
#[path = "../../web/tests/oci/server.rs"]
#[allow(dead_code, reason = "one artifact is read from it")]
mod registry;

use registry::{Registry, Shelf, sha};
use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One request that brought a file.
#[derive(Clone)]
struct Taken {
    address: String,
    head: String,
    bytes: Vec<u8>,
}

struct Taker {
    host: String,
    taken: Arc<Mutex<Vec<Taken>>>,
}

impl Taker {
    /// A server that reads what it is sent and answers `answer`, or hangs
    /// up after this many bytes of a file.
    async fn start(answer: &'static str, hangs_up_after: Option<usize>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let taken = Arc::new(Mutex::new(Vec::new()));
        let kept = taken.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    let head = http::read_head(&mut socket).await?;
                    let size = head.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        let size = name.eq_ignore_ascii_case("content-length");
                        size.then(|| value.trim().parse::<usize>().unwrap())
                    })?;
                    let mut bytes = vec![0; hangs_up_after.unwrap_or(size)];
                    socket.read_exact(&mut bytes).await.ok()?;
                    if hangs_up_after.is_some() {
                        return None;
                    }
                    let mut words = head.split_whitespace();
                    assert_eq!(words.next(), Some("PUT"));
                    let address = words.next()?.to_owned();
                    kept.lock().unwrap().push(Taken {
                        address,
                        head,
                        bytes,
                    });
                    let answer = format!("HTTP/1.1 {answer}\r\nContent-Length: 0\r\n\r\n");
                    socket.write_all(answer.as_bytes()).await.ok()
                });
            }
        });
        Self { host, taken }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.host)
    }

    fn taken(&self) -> Vec<Taken> {
        self.taken.lock().unwrap().clone()
    }
}

async fn mux(args: &[&str], input: Option<&[u8]>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mux"));
    command.args(args).stdin(Stdio::piped());
    // Not the logins of whoever runs the tests.
    command.env("DOCKER_CONFIG", "/no/such/folder");
    command.env_remove("REGISTRY_AUTH_FILE");
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let input = input.unwrap_or_default().to_vec();
    tokio::task::spawn_blocking(move || {
        let mut running = command.spawn().unwrap();
        // A command that does not read it may be gone already.
        let _ = running.stdin.take().unwrap().write_all(&input);
        running.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

fn said(output: &Output) -> String {
    let (out, err) = (&output.stdout, &output.stderr);
    String::from_utf8_lossy(out).into_owned() + &String::from_utf8_lossy(err)
}

fn payload() -> Vec<u8> {
    (0..2_500_000u32)
        .map(|i| (i ^ (i >> 9)).to_le_bytes()[0])
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_sent_whole_to_a_signed_address_that_is_not_shown() {
    let server = Taker::start("201 Created", None).await;
    let tmp = tempfile::tempdir().unwrap();
    let (large, empty) = (tmp.path().join("large #1.bin"), tmp.path().join("empty"));
    std::fs::write(&large, payload()).unwrap();
    std::fs::write(&empty, b"").unwrap();
    let (large, empty) = (large.to_str().unwrap(), empty.to_str().unwrap());

    let one = server.url("/up/x.bin?sig=signed-key");
    let sent = mux(&["cp", large, &one], None).await;
    assert!(sent.status.success(), "{}", said(&sent));
    let line = String::from_utf8(sent.stdout.clone()).unwrap();
    assert_eq!(
        line,
        format!("{}\t2500000\tconsistent\n", server.url("/up/x.bin"))
    );
    assert!(!said(&sent).contains("signed-key"));

    // Several, each under its own name.
    let into = server.url("/up/?sig=signed-key");
    let sent = mux(&["--json", "cp", large, empty, &into], None).await;
    assert!(sent.status.success(), "{}", said(&sent));
    assert!(!said(&sent).contains("signed-key"));
    let lines = String::from_utf8(sent.stdout).unwrap();
    let done = format!(
        r#""event":"done","path":"{}","bytes":0"#,
        server.url("/up/empty")
    );
    assert!(lines.contains(&done), "{lines}");
    let whole = r#""event":"progress","bytes":2500000,"of":2500000"#;
    assert!(lines.contains(whole), "{lines}");

    let taken = server.taken();
    let addresses: Vec<&str> = taken.iter().map(|taken| taken.address.as_str()).collect();
    let expected = [
        "/up/x.bin?sig=signed-key",
        "/up/large%20%231.bin?sig=signed-key",
        "/up/empty?sig=signed-key",
    ];
    assert_eq!(addresses, expected);
    assert_eq!(taken[0].bytes, payload());
    assert_eq!(taken[1].bytes, payload());
    assert_eq!(taken[2].bytes, b"");
    // A signature may cover the kind of the content, so none is made up.
    assert!(!taken[0].head.to_ascii_lowercase().contains("content-type"));
}

/// What arrives from elsewhere is sent on, and only if it has the digest
/// that is known of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_from_elsewhere_is_checked_before_a_byte_is_sent() {
    let server = Taker::start("200 OK", None).await;
    let mut shelf = Shelf::default();
    shelf.artifact(
        "v1",
        &[("right", b"these bytes"), ("wrong", b"other bytes")],
    );
    shelf
        .blobs
        .insert(sha(b"other bytes"), b"wrong bytes".to_vec());
    let from = Registry::start(shelf).await;
    let file = |name: &str| format!("oci://{}/org/sample:v1/{name}", from.host);
    let to = server.url("/x");
    let sent = mux(&["cp", &file("right"), &to], None).await;
    assert!(sent.status.success(), "{}", said(&sent));
    assert!(said(&sent).contains("verified"), "{}", said(&sent));
    let refused = mux(&["cp", &file("wrong"), &to], None).await;
    assert!(!refused.status.success());

    let piped = mux(&["cp", "-", &to], Some(b"from a pipe")).await;
    assert!(piped.status.success(), "{}", said(&piped));
    let taken: Vec<Vec<u8>> = server
        .taken()
        .into_iter()
        .map(|taken| taken.bytes)
        .collect();
    assert_eq!(taken, [b"these bytes".to_vec(), b"from a pipe".to_vec()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_does_not_take_a_file_is_said_with_what_to_do() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("file");
    std::fs::write(&file, payload()).unwrap();
    let file = file.to_str().unwrap();
    for (answer, code, why) in [
        ("403 Forbidden", 1, "one that is signed"),
        ("405 Method Not Allowed", 1, "does not take files with PUT"),
        (
            "307 Temporary Redirect",
            1,
            "Give the address that takes it",
        ),
        ("503 Service Unavailable", 4, "Try again later"),
    ] {
        let server = Taker::start(answer, None).await;
        let refused = mux(&["cp", file, &server.url("/x?sig=signed-key")], None).await;
        assert_eq!(
            refused.status.code(),
            Some(code),
            "{answer}: {}",
            said(&refused)
        );
        assert!(said(&refused).contains(why), "{answer}: {}", said(&refused));
        assert!(!said(&refused).contains("signed-key"));
        assert_eq!(refused.stdout, b"");
    }
    let server = Taker::start("200 OK", Some(100_000)).await;
    let cut_off = mux(&["cp", file, &server.url("/x?sig=signed-key")], None).await;
    assert_eq!(cut_off.status.code(), Some(4), "{}", said(&cut_off));
    assert!(!said(&cut_off).contains("signed-key"));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_one_file_is_refused_before_anything_is_sent() {
    let server = Taker::start("200 OK", None).await;
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().to_str().unwrap();
    let file = tmp.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let file = file.to_str().unwrap();
    let (one, into) = (server.url("/x"), server.url("/up/"));
    for args in [
        &["cp", folder, &one][..],
        &["cp", file, file, &one],
        &["cp", "-", &into],
        &["cp", file, &one, "--seed"],
        &["cp", file, &one, "--dry-run"],
        &["sync", file, &one],
    ] {
        let refused = mux(args, Some(b"input")).await;
        assert_eq!(
            refused.status.code(),
            Some(2),
            "{args:?}: {}",
            said(&refused)
        );
    }
    assert!(server.taken().is_empty());
}
