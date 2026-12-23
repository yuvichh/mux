mod changes;

use super::*;
use crate::{Options, Origin};
use engine::conformance::{Memory, Sample, check_source};
use futures_util::future::join_all;
use model::artifact::{
    Entry, EntryKind, EntryMetadata, FileDigest, MIN_CHUNK_SIZE, PERMISSION_BITS, Timestamp, Tree,
};
use model::place::{Foreknown, Source};
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// `Tue, 17 Nov 2026 10:00:00 GMT`.
const CHANGED: i64 = 1_794_909_600;

/// Entries for a tree: one that ends in `/` is a folder, one with ` -> ` in
/// it is a link, and any other is a file whose bytes are its own path.
fn entries(paths: &[&str], changed: Option<i64>) -> (Vec<(Entry, EntryMetadata)>, Vec<Vec<u8>>) {
    let mut paths: Vec<&str> = paths.to_vec();
    paths.sort_by_key(|path| path.trim_end_matches('/').split(" -> ").next());
    let entries = std::iter::once("/").chain(paths).map(|path| {
        let mut mode = 0o644;
        let (path, kind, bytes) = if let Some((path, target)) = path.split_once(" -> ") {
            mode = PERMISSION_BITS;
            let target = target.to_owned();
            (path, EntryKind::Symlink { target }, Vec::new())
        } else if let Some(path) = path.strip_suffix('/') {
            (path, EntryKind::Directory, Vec::new())
        } else {
            let size = path.len() as u64;
            (path, EntryKind::File { size }, path.as_bytes().to_vec())
        };
        let modified = changed
            .filter(|_| !matches!(kind, EntryKind::Symlink { .. }))
            .map(|seconds| Timestamp { seconds, nanos: 5 });
        let path = path.to_owned();
        (
            (Entry { path, kind }, EntryMetadata { mode, modified }),
            bytes,
        )
    });
    entries.unzip()
}

/// These entries, held in memory.
fn holding(name: &str, (entries, files): (Vec<(Entry, EntryMetadata)>, Vec<Vec<u8>>)) -> Shown {
    let tree = Arc::new(Tree::new(name, MIN_CHUNK_SIZE, entries).unwrap());
    let known = vec![Foreknown::default(); tree.entries().len()];
    Shown {
        source: Arc::new(Memory::holding(tree.clone(), &files).unwrap()),
        tree,
        known,
    }
}

fn shown(paths: &[&str]) -> Shown {
    holding("site", entries(paths, Some(CHANGED)))
}

/// A server of the tests, and what it shows from the next listing on.
struct Running {
    at: SocketAddr,
    next: Arc<Mutex<Result<Shown, Failure>>>,
    /// How many times it was listed again.
    times: Arc<AtomicUsize>,
}

struct Answered {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Answered {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (found, value) = line.split_once(": ")?;
            found.eq_ignore_ascii_case(name).then_some(value)
        })
    }

    fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }
}

impl Running {
    async fn start(shown: Shown) -> Self {
        Self::asking(shown, "0", None).await
    }

    async fn asking(shown: Shown, listen: &str, login: Option<&str>) -> Self {
        let login = login.map(|login| Login::parse(login).unwrap());
        let server = Server::bind(listen, login).await.unwrap();
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, server.at.port()));
        let next = Arc::new(Mutex::new(Ok(shown.clone())));
        let times = Arc::new(AtomicUsize::new(0));
        let (list, count) = (next.clone(), times.clone());
        let list: Lister = Box::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            Box::pin(std::future::ready(list.lock().unwrap().clone()))
        });
        tokio::spawn(server.run(shown, list, None));
        Self { at, next, times }
    }

    async fn ask(&self, method: &str, path: &str, headers: &[&str]) -> Answered {
        self.ask_as("localhost", method, path, headers).await
    }

    async fn ask_as(&self, host: &str, method: &str, path: &str, headers: &[&str]) -> Answered {
        self.send(host, method, path, headers, b"").await
    }

    async fn send(
        &self,
        host: &str,
        method: &str,
        path: &str,
        headers: &[&str],
        body: &[u8],
    ) -> Answered {
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n");
        if !body.is_empty() {
            let _ = write!(request, "Content-Length: {}\r\n", body.len());
        }
        for header in headers.iter().chain(&["Connection: close"]) {
            request.push_str(header);
            request.push_str("\r\n");
        }
        let mut stream = TcpStream::connect(self.at).await.unwrap();
        stream
            .write_all((request + "\r\n").as_bytes())
            .await
            .unwrap();
        // One that is refused may be answered before all of it is sent.
        let _ = stream.write_all(body).await;
        let mut answer = Vec::new();
        // An answer that is broken off resets the connection.
        let _ = stream.read_to_end(&mut answer).await;
        let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let body = answer.split_off(end + 4);
        let head = String::from_utf8(answer).unwrap();
        Answered {
            status: head.split(' ').nth(1).unwrap().parse().unwrap(),
            head,
            body,
        }
    }

    async fn get(&self, path: &str, headers: &[&str]) -> Answered {
        self.ask("GET", path, headers).await
    }
}

#[tokio::test]
async fn a_file_that_is_served_is_a_source_to_mux() {
    let sample = Sample::of(&[("", Some(5 * (1 << 20) + 7))]).unwrap();
    let tree = sample.artifact.tree().clone();
    let sha256 = digest(&SHA256, &sample.files[0]);
    let known = Foreknown {
        validator: Vec::new(),
        digest: Some(FileDigest::Sha256(sha256.as_ref().try_into().unwrap())),
        hint: None,
    };
    let server = Running::start(Shown {
        source: Arc::new(Memory::holding(tree.clone(), &sample.files).unwrap()),
        tree,
        known: vec![known.clone()],
    })
    .await;
    let url = format!("http://{}/sample", server.at);
    let origin = Origin::find(&url, &Options::default()).await.unwrap();
    assert!(origin.capabilities().random_access);
    check_source(&origin, &sample).await.unwrap();
    // What the place knows of the file is known at the other end.
    let described = origin.describe().await.unwrap();
    assert_eq!(described.known[0].digest, known.digest);
}

#[tokio::test]
async fn a_file_is_sent_with_what_tells_its_version() {
    let server = Running::start(shown(&["notes.txt", "empty", "é b"])).await;
    let whole = server.get("/notes.txt", &[]).await;
    assert_eq!((whole.status, whole.text()), (200, "notes.txt"));
    for (name, value) in [
        ("content-length", "9"),
        ("content-type", "text/plain; charset=utf-8"),
        ("last-modified", "Tue, 17 Nov 2026 10:00:00 GMT"),
        ("accept-ranges", "bytes"),
        ("cache-control", "no-cache"),
        ("x-content-type-options", "nosniff"),
    ] {
        assert_eq!(whole.header(name), Some(value), "{name}");
    }
    assert!(whole.header("etag").unwrap().starts_with('"'));
    let head = server
        .ask("HEAD", "/notes.txt", &["Range: bytes=1-2"])
        .await;
    assert_eq!((head.status, head.body.len()), (200, 0));
    assert_eq!(head.header("content-length"), Some("9"));
    assert_eq!(head.header("etag"), whole.header("etag"));
    // A name is written with escapes, and a query is not a part of it.
    assert_eq!(server.get("/%C3%A9%20b?x=1", &[]).await.text(), "é b");
}

#[tokio::test]
async fn a_part_and_a_condition_are_answered_as_the_model_decides() {
    const DATE: &str = "Tue, 17 Nov 2026 10:00:00 GMT";
    const BEFORE: &str = "Tue, 17 Nov 2026 09:59:59 GMT";
    let server = Running::start(shown(&["0123456789"])).await;
    let tag = server.get("/0123456789", &[]).await;
    let tag = tag.header("etag").unwrap().to_owned();
    let ask = |headers: Vec<String>| {
        let server = &server;
        async move {
            let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
            let answer = server.get("/0123456789", &headers).await;
            let range = answer.header("content-range").map(ToOwned::to_owned);
            (answer.status, answer.text().to_owned(), range)
        }
    };
    let range = "Range: bytes=2-4".to_owned();
    let part = (206, "234".to_owned(), Some("bytes 2-4/10".to_owned()));
    let whole = (200, "0123456789".to_owned(), None);
    let none = |status| (status, String::new(), None);
    for (headers, expected) in [
        (vec![range.clone()], part.clone()),
        (
            vec!["Range: bytes=-1".into()],
            (206, "9".into(), Some("bytes 9-9/10".into())),
        ),
        (
            vec!["Range: bytes=10-".into()],
            (416, String::new(), Some("bytes */10".into())),
        ),
        (vec!["Range: bytes=0-1,3-4".into()], whole.clone()),
        (
            vec![range.clone(), format!("If-Range: {tag}")],
            part.clone(),
        ),
        (
            vec![range.clone(), format!("If-Range: {DATE}")],
            part.clone(),
        ),
        (
            vec![range.clone(), format!("If-Range: {BEFORE}")],
            whole.clone(),
        ),
        (
            vec![range.clone(), "If-Range: \"other\"".into()],
            whole.clone(),
        ),
        (
            vec![format!("If-None-Match: \"other\", W/{tag}")],
            none(304),
        ),
        (vec!["If-None-Match: *".into()], none(304)),
        (vec!["If-None-Match: \"other\"".into()], whole.clone()),
        (vec![format!("If-Modified-Since: {DATE}")], none(304)),
        (vec![format!("If-Modified-Since: {BEFORE}")], whole.clone()),
        (vec!["If-Modified-Since: yesterday".into()], whole.clone()),
        // A tag is believed before a time.
        (
            vec![
                "If-None-Match: \"other\"".into(),
                format!("If-Modified-Since: {DATE}"),
            ],
            whole.clone(),
        ),
        (vec![format!("If-Match: {tag}"), range.clone()], part),
        (vec![format!("If-Match: W/{tag}")], none(412)),
        (vec!["If-Match: \"other\"".into()], none(412)),
        (vec![format!("If-Unmodified-Since: {BEFORE}")], none(412)),
        (vec![format!("If-Unmodified-Since: {DATE}")], whole),
    ] {
        assert_eq!(ask(headers.clone()).await, expected, "{headers:?}");
    }
}

#[tokio::test]
async fn a_file_of_which_nothing_is_known_has_no_tag() {
    let server = Running::start(holding("site", entries(&["x"], None))).await;
    let answer = server
        .get("/x", &["If-Range: \"\"", "Range: bytes=0-0"])
        .await;
    assert_eq!((answer.status, answer.text()), (200, "x"));
    assert_eq!(answer.header("etag"), None);
    assert_eq!(answer.header("last-modified"), None);
}

#[tokio::test]
async fn a_folder_is_a_page_of_links_that_work() {
    let server = Running::start(shown(&[
        "a/",
        "a/<b>&\"c\".txt",
        "a/x?y #1/",
        "a/x?y #1/deep",
        "gone -> a/none",
        "latest -> a",
        "z",
    ]))
    .await;
    // The links on the page lead below it only with a `/` at its end.
    let moved = server.get("/a", &[]).await;
    assert_eq!((moved.status, moved.header("location")), (301, Some("/a/")));
    let top = server.get("/", &[]).await;
    assert_eq!(top.header("content-type"), Some("text/html; charset=utf-8"));
    assert!(top.header("content-security-policy").is_some());
    let rows = |page: &Answered| -> Vec<String> {
        let page = page.text().to_owned();
        let links = page.split("<td><a href=\"").skip(1);
        links
            .map(|row| row.split('"').next().unwrap().to_owned())
            .collect()
    };
    // Folders come first, and a link that leads nowhere is not there.
    assert_eq!(rows(&top), ["a/", "latest/", "z"]);
    assert!(top.text().contains("<td>1 B<td>17 Nov 2026 10:00"));
    let below = server.get("/latest/", &[]).await;
    assert_eq!(rows(&below), ["x%3Fy%20%231/", "%3Cb%3E%26%22c%22.txt"]);
    assert!(below.text().contains("&lt;b&gt;&amp;&quot;c&quot;.txt"));
    assert!(!below.text().contains("<b>"));
    let file = server.get("/latest/%3Cb%3E%26%22c%22.txt", &[]).await;
    assert_eq!(file.text(), "a/<b>&\"c\".txt");
    let deep = server.get("/a/x%3Fy%20%231/", &[]).await;
    assert!(
        deep.text()
            .contains("<a href=\"../../\">site</a>/<a href=\"../\">a</a>/")
    );
    assert_eq!(rows(&deep), ["deep"]);
}

#[tokio::test]
async fn a_folder_with_a_page_of_its_own_is_shown_as_that() {
    let server = Running::start(shown(&["index.html", "sub/", "sub/index.html/"])).await;
    let page = server.get("/", &[]).await;
    assert_eq!(page.text(), "index.html");
    assert_eq!(
        page.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    // A folder of that name is no page.
    assert!(
        server
            .get("/sub/", &[])
            .await
            .text()
            .contains("index.html/</a>")
    );
}

#[tokio::test]
async fn one_file_is_shown_under_its_name() {
    let one = Sample::of(&[("", Some(3))]).unwrap();
    let tree = one.artifact.tree().clone();
    let server = Running::start(Shown {
        source: Arc::new(Memory::holding(tree.clone(), &one.files).unwrap()),
        known: vec![Foreknown::default()],
        tree,
    })
    .await;
    assert!(
        server
            .get("/", &[])
            .await
            .text()
            .contains("href=\"sample\"")
    );
    assert_eq!(server.get("/sample", &[]).await.body, one.files[0]);
    assert_eq!(server.get("/other", &[]).await.status, 404);
    let listed = server.ask("PROPFIND", "/", &["Depth: 1"]).await;
    assert!(listed.text().contains("<D:href>/sample</D:href>"));
}

#[tokio::test]
async fn an_address_that_names_nothing_in_the_folder_finds_nothing() {
    let server = Running::start(shown(&[
        "a/",
        "a/x",
        "a/up -> ..",
        "out -> a/up/../y",
        "loop -> loop",
    ]))
    .await;
    let paths = [
        "/b",
        "/a/x/",
        "/a/x/y",
        "/../a/x",
        "/a/../a/x",
        "/a/%2e%2e/a/x",
        "/a%2Fx",
        "//a/x",
        "/a//x",
        "/a/%zz",
        "/a/%ff",
        "/a/x%00",
        "/out",
        "/loop",
        "/loop/x",
        "/a\\x",
        "*",
    ];
    let answers = join_all(paths.iter().map(|path| server.get(path, &[]))).await;
    for (path, answer) in paths.iter().zip(answers) {
        assert_eq!(answer.status, 404, "{path}");
    }
    // A redirect leads nowhere else, whatever the address looks like.
    assert_eq!(server.get("//elsewhere.example/a", &[]).await.status, 404);
}

#[tokio::test]
async fn webdav_lists_a_folder_and_what_is_in_it() {
    let server = Running::start(shown(&[
        "a/",
        "a/b & c",
        "a/sub/",
        "a/up -> ..",
        "a/x -> b & c",
    ]))
    .await;
    let options = server.ask("OPTIONS", "/", &[]).await;
    assert_eq!((options.status, options.header("dav")), (200, Some("1")));
    let hrefs = |answer: &Answered| -> Vec<String> {
        assert_eq!(answer.status, 207);
        let text = answer.text().to_owned();
        let found = text.split("<D:href>").skip(1);
        found
            .map(|rest| rest.split('<').next().unwrap().to_owned())
            .collect()
    };
    let deep = server.ask("PROPFIND", "/a", &["Depth: 1"]).await;
    // A link to a file is that file. One to a folder is left out: whoever
    // goes through all folders would never come to an end.
    assert_eq!(hrefs(&deep), ["/a/", "/a/b%20%26%20c", "/a/sub/", "/a/x"]);
    assert!(
        deep.text()
            .contains("<D:displayname>b &amp; c</D:displayname>")
    );
    assert!(
        deep.text()
            .contains("<D:getcontentlength>7</D:getcontentlength>")
    );
    assert!(
        deep.text()
            .contains("<D:resourcetype><D:collection/></D:resourcetype>")
    );
    let body = ["Depth: 0", "Content-Length: 0"];
    assert_eq!(hrefs(&server.ask("PROPFIND", "/a/", &body).await), ["/a/"]);
    // The tag that is listed is the one a file is sent with.
    let tag = server.get("/a/x", &[]).await;
    let tag = tag.header("etag").unwrap().replace('"', "&quot;");
    assert!(
        deep.text()
            .contains(&format!("<D:getetag>{tag}</D:getetag>"))
    );
    for depth in [&["Depth: infinity"][..], &[]] {
        let endless = server.ask("PROPFIND", "/", depth).await;
        assert_eq!(endless.status, 403);
        assert!(endless.text().contains("propfind-finite-depth"));
    }
    assert_eq!(
        server.ask("PROPFIND", "/none", &["Depth: 0"]).await.status,
        404
    );
}

#[tokio::test]
async fn nothing_can_be_changed() {
    let server = Running::start(shown(&["x"])).await;
    for method in [
        "PUT",
        "DELETE",
        "MKCOL",
        "MOVE",
        "COPY",
        "PROPPATCH",
        "LOCK",
        "POST",
    ] {
        let refused = server.ask(method, "/x", &["Content-Length: 0"]).await;
        assert_eq!(refused.status, 405, "{method}");
        assert_eq!(
            refused.header("allow"),
            Some("OPTIONS, GET, HEAD, PROPFIND")
        );
    }
    assert_eq!(server.get("/x", &[]).await.text(), "x");
}

#[tokio::test]
async fn a_name_and_a_password_are_asked_for() {
    let with = |given: &str| format!("Authorization: Basic {}", STANDARD.encode(given));
    let server = Running::asking(shown(&["x"]), "0", Some("ann:se:cret")).await;
    for method in ["GET", "HEAD", "PROPFIND", "OPTIONS", "PUT"] {
        let refused = server.ask(method, "/x", &["Depth: 0"]).await;
        assert_eq!(refused.status, 401, "{method}");
        assert!(
            refused
                .header("www-authenticate")
                .unwrap()
                .starts_with("Basic ")
        );
    }
    for wrong in ["ann:secret", "ann:", ":se:cret", "bob:se:cret", ""] {
        assert_eq!(
            server.get("/x", &[&with(wrong)]).await.status,
            401,
            "{wrong}"
        );
    }
    let bearer = with("ann:se:cret").replace("Basic", "Bearer");
    assert_eq!(server.get("/x", &[&bearer]).await.status, 401);
    let right = with("ann:se:cret");
    assert_eq!(server.get("/x", &[&right]).await.text(), "x");
    // Two at once are not one that is right.
    assert_eq!(server.get("/x", &[&right, &with("a:b")]).await.status, 401);
    for text in ["", "ann", "ann:", ":secret"] {
        assert!(Login::parse(text).is_none(), "{text}");
    }
    let login = Login::parse("ann:secret").unwrap();
    assert_eq!(format!("{login:?}"), "Login");
}

#[tokio::test]
async fn a_page_from_elsewhere_cannot_read_what_only_this_machine_may() {
    let server = Running::start(shown(&["x"])).await;
    for (host, status) in [
        ("localhost", 200),
        ("LOCALHOST:8080", 200),
        ("site.localhost:8080", 200),
        ("127.0.0.1:8080", 200),
        ("[::1]:8080", 200),
        ("evil.example", 421),
        ("evil.example:8080", 421),
        ("127.0.0.1.evil.example", 421),
        ("localhost.evil.example", 421),
        ("", 421),
    ] {
        assert_eq!(
            server.ask_as(host, "GET", "/x", &[]).await.status,
            status,
            "{host}"
        );
    }
    // Where other machines may read it, or a password is asked for, a name
    // is as good as another.
    let open = Running::asking(shown(&["x"]), ":0", None).await;
    assert_eq!(
        open.ask_as("nas.example", "GET", "/x", &[]).await.status,
        200
    );
    let guarded = Running::asking(shown(&["x"]), "0", Some("a:b")).await;
    let given = format!("Authorization: Basic {}", STANDARD.encode("a:b"));
    let answer = guarded.ask_as("nas.example", "GET", "/x", &[&given]).await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn a_place_is_listed_again_when_its_listing_has_grown_old() {
    let server = Running::start(shown(&["old"])).await;
    *server.next.lock().unwrap() = Ok(shown(&["new"]));
    assert_eq!(server.get("/new", &[]).await.status, 404);
    assert_eq!(server.times.load(Ordering::Relaxed), 0);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    // However many ask, it is listed once.
    let answers = join_all((0..20).map(|_| server.get("/new", &[]))).await;
    assert!(answers.iter().all(|answer| answer.text() == "new"));
    assert_eq!(server.times.load(Ordering::Relaxed), 1);
    assert_eq!(server.get("/old", &[]).await.status, 404);
    // While it cannot be listed, what there was goes on being shown.
    *server.next.lock().unwrap() = Err(Failure::Unreachable("no way there".into()));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(server.get("/new", &[]).await.text(), "new");
    assert_eq!(server.times.load(Ordering::Relaxed), 2);
}

/// A place whose files are not as they were listed.
#[derive(Debug)]
struct Broken(Failure);

impl Source for Broken {
    fn capabilities(&self) -> model::place::Capabilities {
        model::place::Capabilities {
            random_access: true,
            multiplexed: false,
            near: false,
        }
    }

    fn describe(&self) -> Pending<'_, model::place::Description> {
        Box::pin(std::future::ready(Err(self.0.clone())))
    }

    fn open(&self, _: usize, _: u64, _: u64) -> Pending<'_, Box<dyn model::place::Reader>> {
        Box::pin(std::future::ready(Err(self.0.clone())))
    }
}

#[tokio::test]
async fn a_file_that_changed_is_found_again_and_one_that_cannot_be_read_is_said_to_be() {
    let secret = || "/home/ann/secret".to_owned();
    for (failure, status) in [
        (Failure::Changed(secret()), 503),
        (Failure::Absent(secret()), 404),
        (Failure::Unreachable(secret()), 502),
        (Failure::Corrupt(secret()), 502),
        (Failure::Fatal(secret()), 500),
    ] {
        let mut broken = shown(&["x"]);
        broken.source = Arc::new(Broken(failure.clone()));
        let server = Running::start(broken.clone()).await;
        let once = matches!(failure, Failure::Changed(_) | Failure::Absent(_));
        let refused = server.get("/x", &[]).await;
        assert_eq!(refused.status, status);
        assert!(!refused.text().contains("/home"), "{}", refused.text());
        assert_eq!(server.times.load(Ordering::Relaxed), usize::from(once));
        if once {
            // Listed again, the file is there as it is now.
            *server.next.lock().unwrap() = Ok(shown(&["x"]));
            assert_eq!(server.get("/x", &[]).await.text(), "x");
        }
    }
}

/// A file that breaks off after its first piece.
#[derive(Debug)]
struct Stopping;

impl Source for Stopping {
    fn capabilities(&self) -> model::place::Capabilities {
        Broken(Failure::Fatal(String::new())).capabilities()
    }

    fn describe(&self) -> Pending<'_, model::place::Description> {
        Box::pin(std::future::ready(Err(Failure::Fatal(String::new()))))
    }

    fn open(&self, _: usize, _: u64, _: u64) -> Pending<'_, Box<dyn model::place::Reader>> {
        let reader: Box<dyn model::place::Reader> = Box::new(Self);
        Box::pin(std::future::ready(Ok(reader)))
    }
}

impl model::place::Reader for Stopping {
    fn read<'a>(&'a mut self, len: u32, _: &'a model::place::Arrived) -> Pending<'a, Vec<u8>> {
        let first = len == 64 * 1024;
        let failure = Failure::Unreachable("the line is dead".into());
        let read = if first {
            Ok(vec![1; len as usize])
        } else {
            Err(failure)
        };
        Box::pin(std::future::ready(read))
    }
}

#[tokio::test]
async fn a_file_that_is_cut_short_is_not_taken_for_whole() {
    let one = Sample::of(&[("", Some(1 << 20))]).unwrap();
    let server = Running::start(Shown {
        tree: one.artifact.tree().clone(),
        source: Arc::new(Stopping),
        known: vec![Foreknown::default()],
    })
    .await;
    let answer = server.get("/sample", &[]).await;
    assert_eq!(answer.header("content-length"), Some("1048576"));
    assert_eq!(answer.body.len(), 64 * 1024);
}

#[tokio::test]
async fn where_to_listen_is_read_as_people_write_it() {
    for (listen, at) in [
        ("8081", "127.0.0.1:8081"),
        (":80", "0.0.0.0:80"),
        ("0.0.0.0", "0.0.0.0:8080"),
        ("192.168.1.5:81", "192.168.1.5:81"),
        ("::1", "[::1]:8080"),
        ("[::1]", "[::1]:8080"),
        ("[::]:90", "[::]:90"),
        ("nas.local", "nas.local:8080"),
        ("nas.local:81", "nas.local:81"),
    ] {
        assert_eq!(spelled_out(listen), at);
    }
    let first = Server::bind("0", None).await.unwrap();
    assert!(!first.is_open() && !first.asks_for_login());
    assert_eq!(first.url(), format!("http://{}/", first.at));
    let taken = Server::bind(&first.at.port().to_string(), None).await;
    let message = taken.unwrap_err().to_string();
    assert!(message.contains("--address 8081"), "{message}");
    let nowhere = Server::bind("8080x", None).await.unwrap_err();
    assert!(nowhere.to_string().contains("0.0.0.0"), "{nowhere}");
    let open = Server::bind(":0", None).await.unwrap();
    assert!(open.is_open() && !open.url().contains("0.0.0.0"));
}

#[tokio::test]
async fn one_connection_carries_many_requests() {
    let server = Running::start(shown(&["x", "yy"])).await;
    let mut stream = TcpStream::connect(server.at).await.unwrap();
    let asks = "PROPFIND / HTTP/1.1\r\nHost: localhost\r\nDepth: 0\r\nContent-Length: 4\r\n\r\n<a/>\
                GET /x HTTP/1.1\r\nHost: localhost\r\nIf-None-Match: *\r\n\r\n\
                HEAD /yy HTTP/1.1\r\nHost: localhost\r\n\r\n\
                GET /yy HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    stream.write_all(asks.as_bytes()).await.unwrap();
    let mut answers = String::new();
    stream.read_to_string(&mut answers).await.unwrap();
    let statuses: Vec<&str> = answers
        .split("HTTP/1.1 ")
        .skip(1)
        .map(|a| &a[..3])
        .collect();
    // The first is the status of the one thing in the list.
    assert_eq!(statuses, ["207", "200", "304", "200", "200"]);
    assert!(answers.ends_with("\r\n\r\nyy"));
}
