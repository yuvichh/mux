//! What a client changes through the server.

use super::*;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// A folder of this machine that sometimes takes nothing.
struct Moody {
    disk: fs::Disk,
    /// What saving a file ends with, if it is not to be done.
    breaks: Mutex<Option<Failure>>,
    /// How much room it says there is.
    space: Mutex<Result<Room, Failure>>,
}

impl Keeper for Moody {
    fn space(&self) -> Pending<'_, Room> {
        let space = self.space.lock().unwrap().clone();
        Box::pin(std::future::ready(space))
    }

    fn room(&self, path: &str) -> Result<String, Failure> {
        self.disk.room(path)
    }

    fn put_aside(&self, room: &str, path: &str) -> String {
        self.disk.put_aside(room, path)
    }

    fn fetch<'a>(&'a self, path: &'a str, room: &'a str) -> Pending<'a, ()> {
        self.disk.fetch(path, room)
    }

    fn save<'a>(&'a self, room: &'a str, path: &'a str) -> Pending<'a, ()> {
        match self.breaks.lock().unwrap().take() {
            Some(failure) => Box::pin(std::future::ready(Err(failure))),
            None => self.disk.save(room, path),
        }
    }

    fn make_folder<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        self.disk.make_folder(path)
    }

    fn remove<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, ()> {
        self.disk.remove(path, is_folder)
    }

    fn remove_empty<'a>(&'a self, path: &'a str) -> Pending<'a, ()> {
        self.disk.remove_empty(path)
    }

    fn rename<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()> {
        self.disk.rename(from, to, is_folder)
    }

    fn copy<'a>(&'a self, from: &'a str, to: &'a str, is_folder: bool) -> Pending<'a, ()> {
        self.disk.copy(from, to, is_folder)
    }

    fn record<'a>(&'a self, path: &'a str, metadata: EntryMetadata) -> Pending<'a, ()> {
        self.disk.record(path, metadata)
    }

    fn look<'a>(&'a self, path: &'a str, is_folder: bool) -> Pending<'a, Shown> {
        self.disk.look(path, is_folder)
    }
}

async fn look(place: &Path) -> Result<Shown, Failure> {
    fs::Disk::new(place).look("", true).await
}

/// A server that may change the folder it shows.
struct Changing {
    server: Running,
    tmp: tempfile::TempDir,
    root: PathBuf,
    disk: Arc<Moody>,
}

impl Changing {
    async fn start(paths: &[&str]) -> Self {
        Self::asking(paths, None).await
    }

    async fn asking(paths: &[&str], login: Option<&str>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        std::fs::create_dir(&root).unwrap();
        for path in paths {
            if path.ends_with('/') {
                std::fs::create_dir_all(root.join(path)).unwrap();
            } else {
                std::fs::write(root.join(path), path).unwrap();
            }
        }
        let login = login.map(|login| Login::parse(login).unwrap());
        let listening = Server::bind("0", login).await.unwrap();
        let at = listening.at;
        let times = Arc::new(AtomicUsize::new(0));
        let (count, place) = (times.clone(), root.clone());
        let list: Lister = Box::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            let place = place.clone();
            Box::pin(async move { look(&place).await })
        });
        let disk = Arc::new(Moody {
            disk: fs::Disk::new(&root),
            breaks: Mutex::default(),
            space: Mutex::new(Ok(Room::default())),
        });
        let first = look(&root).await.unwrap();
        let next = Arc::new(Mutex::new(Ok(first.clone())));
        tokio::spawn(listening.run(first, list, Some(disk.clone())));
        Self {
            server: Running { at, next, times },
            tmp,
            root,
            disk,
        }
    }

    async fn ask(&self, method: &str, path: &str, headers: &[&str], body: &str) -> Answered {
        let body = body.as_bytes();
        let host = "localhost";
        self.server.send(host, method, path, headers, body).await
    }

    async fn status(&self, method: &str, path: &str, headers: &[&str]) -> u16 {
        self.ask(method, path, headers, "").await.status
    }

    async fn put(&self, path: &str, headers: &[&str], body: &str) -> u16 {
        self.ask("PUT", path, headers, body).await.status
    }

    /// Asks for a lock on `path`, and gives its token.
    async fn lock(&self, path: &str, headers: &[&str]) -> Result<String, u16> {
        let answer = self.ask("LOCK", path, headers, LOCK).await;
        if !matches!(answer.status, 200 | 201) {
            return Err(answer.status);
        }
        let token = answer.header("lock-token").unwrap();
        let token = token.trim_matches(['<', '>']).to_owned();
        assert!(answer.text().contains(&token));
        assert!(answer.text().contains("<D:owner>ann</D:owner>"));
        Ok(token)
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn on_disk(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.at(path)).ok()
    }

    /// What is shown at `path`.
    async fn read(&self, path: &str) -> Option<String> {
        let answer = self.server.get(path, &[]).await;
        (answer.status == 200).then(|| answer.text().to_owned())
    }

    /// What is in the folder at `path`, as WebDAV lists it.
    async fn list(&self, path: &str) -> Vec<String> {
        let answer = self.server.ask("PROPFIND", path, &["Depth: 1"]).await;
        assert_eq!(answer.status, 207, "{path}");
        let hrefs = answer.text().split("<D:href>/").skip(1);
        let hrefs = hrefs.map(|rest| rest.split('<').next().unwrap().to_owned());
        hrefs.skip(1).collect()
    }

    /// How many files that arrived are still there.
    fn rooms(&self) -> usize {
        let mut folders = vec![self.root.clone()];
        let mut found = 0;
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    folders.push(entry.path());
                } else if entry.path().extension().is_some_and(|it| it == "mux-part") {
                    found += 1;
                }
            }
        }
        found
    }
}

const LOCK: &str = "<D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:exclusive/></D:lockscope>\
     <D:locktype><D:write/></D:locktype><D:owner>ann</D:owner></D:lockinfo>";

/// A client learns how much room there is if it asks for that by its name,
/// and all else that is known if the place does not say.
#[tokio::test]
async fn whoever_asks_how_much_room_there_is_is_told() {
    let site = Changing::start(&["a/", "b"]).await;
    let by_name = "<propfind xmlns=\"DAV:\"><prop><quota-available-bytes/></prop></propfind>";
    let asked = async |path: &str, body: &str| {
        let answer = site.ask("PROPFIND", path, &["Depth: 0"], body).await;
        assert_eq!(answer.status, 207);
        answer.text().to_owned()
    };
    assert!(!asked("/", by_name).await.contains("quota"));
    *site.disk.space.lock().unwrap() = Ok(Room {
        total: Some(100),
        used: Some(30),
        free: None,
    });
    for path in ["/", "/a/"] {
        let said = asked(path, by_name).await;
        let both = "<D:quota-available-bytes>70</D:quota-available-bytes>\
                    <D:quota-used-bytes>30</D:quota-used-bytes>";
        assert!(said.contains(both), "{said}");
    }
    assert!(!asked("/b", by_name).await.contains("quota"), "a file");
    let other = "<x:propfind xmlns:x=\"other\"><x:quota-available-bytes/></x:propfind>";
    for body in ["", other, "<propfind xmlns=\"DAV:\"><allprop/></propfind>"] {
        assert!(!asked("/", body).await.contains("quota"), "{body}");
    }
    *site.disk.space.lock().unwrap() = Err(Failure::Unreachable("it is away".into()));
    assert!(!asked("/", by_name).await.contains("quota"));
}

#[tokio::test]
async fn what_is_changed_is_there_and_shown_at_once() {
    let site = Changing::start(&["a/", "a/x", "b"]).await;
    let made = site.ask("PUT", "/a/new%20%231", &[], "first").await;
    assert_eq!(made.status, 201);
    let shown = site.server.get("/a/new%20%231", &[]).await;
    assert_eq!(shown.text(), "first");
    assert!(made.header("etag").is_some());
    assert_eq!(made.header("etag"), shown.header("etag"));
    assert_eq!(site.put("/a/new%20%231", &[], "second, longer").await, 204);
    assert_eq!(site.on_disk("a/new #1").unwrap(), "second, longer");
    assert_eq!(site.read("/a/new%20%231").await.unwrap(), "second, longer");
    assert_eq!(site.put("/empty", &[], "").await, 201);
    assert_eq!(site.read("/empty").await.unwrap(), "");

    assert_eq!(site.status("MKCOL", "/a/sub/", &[]).await, 201);
    assert_eq!(site.put("/a/sub/y", &[], "y").await, 201);
    assert_eq!(site.list("/a/").await, ["a/new%20%231", "a/sub/", "a/x"]);
    assert_eq!(site.list("/").await, ["a/", "b", "empty"]);

    assert_eq!(site.status("DELETE", "/b", &[]).await, 204);
    assert_eq!(site.status("DELETE", "/a", &[]).await, 204);
    assert_eq!(site.list("/").await, ["empty"]);
    assert!(!site.at("a").exists() && !site.at("b").exists());
    assert_eq!(site.read("/a/x").await, None);
    // Nothing of this needed the place to be listed again.
    assert_eq!(site.server.times.load(Ordering::Relaxed), 0);
    assert_eq!(site.rooms(), 0);
}

#[tokio::test]
async fn what_cannot_be_done_is_refused_and_changes_nothing() {
    let site = Changing::start(&["a/", "a/x", "b"]).await;
    for (method, path, headers, status) in [
        ("PUT", "/none/x", &[][..], 409),
        ("PUT", "/b/x", &[], 409),
        ("PUT", "/a", &[], 405),
        ("PUT", "/", &[], 405),
        ("PUT", "/new/", &[], 405),
        ("PUT", "/a/../b", &[], 400),
        ("PUT", "/a%2Fx", &[], 400),
        // Names that not every system can have, or that mux uses itself.
        ("PUT", "/a%5Cx", &[], 403),
        ("PUT", "/new.mux-part", &[], 403),
        ("MKCOL", "/a%5Cx", &[], 403),
        ("MOVE", "/b", &["Destination: /new.mux-part"], 403),
        ("PUT", "/b", &["Content-Range: bytes 0-0/5"], 400),
        ("PUT", "/b", &["If: nonsense"], 400),
        ("MKCOL", "/a", &[], 405),
        ("MKCOL", "/b", &[], 405),
        ("MKCOL", "/none/x", &[], 409),
        ("MKCOL", "/", &[], 403),
        ("DELETE", "/", &[], 403),
        ("DELETE", "/none", &[], 404),
        ("MOVE", "/b", &[], 400),
        ("MOVE", "/b", &["Destination: http://elsewhere/c"], 502),
        ("MOVE", "/b", &["Destination: /none/c"], 409),
        ("MOVE", "/b", &["Destination: /b"], 403),
        ("MOVE", "/a", &["Destination: /a/in"], 403),
        ("MOVE", "/none", &["Destination: /c"], 404),
        ("COPY", "/a/x", &["Destination: /a"], 403),
        ("COPY", "/b", &["Destination: /a/x", "Overwrite: F"], 412),
        ("COPY", "/a", &["Destination: /c", "Depth: 1"], 400),
        ("UNLOCK", "/b", &[], 400),
        ("UNLOCK", "/b", &["Lock-Token: <urn:uuid:x>"], 409),
        ("PATCH", "/b", &[], 405),
        ("POST", "/b", &[], 405),
    ] {
        let answer = site.ask(method, path, headers, "").await;
        assert_eq!(answer.status, status, "{method} {path} {headers:?}");
    }
    let with_body = site.ask("MKCOL", "/new", &[], "<x/>").await;
    assert_eq!(with_body.status, 415);
    assert_eq!(site.ask("LOCK", "/b", &[], "<x/>").await.status, 400);
    let odd = site.ask("LOCK", "/new.mux-part", &[], LOCK).await;
    assert_eq!(odd.status, 403);
    let shared = LOCK.replace("exclusive", "shared");
    assert_eq!(site.ask("LOCK", "/b", &[], &shared).await.status, 403);
    let folder = site.ask("LOCK", "/b", &["Depth: 1"], LOCK).await;
    assert_eq!(folder.status, 400);
    assert_eq!(site.list("/").await, ["a/", "b"]);
    assert_eq!(site.on_disk("b").unwrap(), "b");
    assert_eq!(site.on_disk("a/x").unwrap(), "a/x");
}

#[tokio::test]
async fn things_are_moved_and_copied_with_all_that_is_in_them() {
    let site = Changing::start(&["a/", "a/in/", "a/in/x", "b", "c/", "c/old"]).await;
    let to = |to: &str| format!("Destination: http://localhost{to}");
    let copy = ["COPY", "/a/", &to("/d/")].map(str::to_owned);
    assert_eq!(site.status(&copy[0], &copy[1], &[&copy[2]]).await, 201);
    assert_eq!(site.read("/d/in/x").await.unwrap(), "a/in/x");
    assert_eq!(site.status("MOVE", "/a", &[&to("/e%20f")]).await, 201);
    assert_eq!(site.read("/e%20f/in/x").await.unwrap(), "a/in/x");
    assert_eq!(site.read("/a/in/x").await, None);
    // A folder in the place of another is not mixed with it.
    assert_eq!(site.status("MOVE", "/d", &[&to("/c")]).await, 204);
    assert_eq!(site.list("/c/").await, ["c/in/"]);
    assert!(!site.at("c/old").exists());
    // A file in the place of a file, and of a folder.
    assert_eq!(site.status("COPY", "/b", &[&to("/c/in/x")]).await, 204);
    assert_eq!(site.read("/c/in/x").await.unwrap(), "b");
    assert_eq!(site.status("MOVE", "/b", &[&to("/c")]).await, 204);
    assert_eq!(site.list("/").await, ["c", "e%20f/"]);
    // Only the folder, without what is in it.
    let alone = [to("/g"), "Depth: 0".into()];
    let alone: Vec<&str> = alone.iter().map(String::as_str).collect();
    assert_eq!(site.status("COPY", "/e%20f", &alone).await, 201);
    assert_eq!(site.list("/g/").await, [""; 0]);
    assert_eq!(site.server.times.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_condition_that_is_not_met_leaves_things_as_they_are() {
    let site = Changing::start(&["a/", "b"]).await;
    let first = site.server.get("/b", &[]).await;
    let tag = first.header("etag").unwrap();
    let only = |tag: &str| format!("If-Match: {tag}");
    assert_eq!(site.put("/b", &[&only("\"other\"")], "x").await, 412);
    assert_eq!(site.put("/b", &["If-None-Match: *"], "x").await, 412);
    assert_eq!(site.put("/new", &["If-Match: *"], "x").await, 412);
    let listed = format!("If: ([{tag}] <urn:uuid:none>) ([\"other\"])");
    assert_eq!(site.put("/b", &[&listed], "x").await, 412);
    assert_eq!(site.status("DELETE", "/b", &[&only("\"x\"")]).await, 412);
    let elsewhere = "If: </b> ([\"x\"])";
    assert_eq!(site.status("DELETE", "/a", &[elsewhere]).await, 412);
    assert_eq!(site.on_disk("b").unwrap(), "b");

    assert_eq!(site.put("/new", &["If-None-Match: *"], "x").await, 201);
    assert_eq!(site.put("/b", &[&only(tag)], "second").await, 204);
    // That is another version now.
    assert_eq!(site.put("/b", &[&only(tag)], "third").await, 412);
    let not = "If: (Not <DAV:no-lock>)";
    assert_eq!(site.put("/b", &[not], "fourth").await, 204);
    assert_eq!(site.on_disk("b").unwrap(), "fourth");
}

#[tokio::test]
async fn only_the_holder_of_a_lock_changes_what_is_locked() {
    let site = Changing::start(&["a/", "a/x", "b"]).await;
    let token = site.lock("/b", &["Timeout: Second-600"]).await.unwrap();
    assert_eq!(site.lock("/b", &[]).await, Err(423));
    let shows = format!("If: (<{token}>)");
    let to = "Destination: /c";
    let set = "<D:propertyupdate xmlns:D=\"DAV:\"><D:set><D:prop><Z:t xmlns:Z=\"urn:z\">1</Z:t>\
               </D:prop></D:set></D:propertyupdate>";
    for (method, path, headers) in [
        ("PUT", "/b", &[][..]),
        ("DELETE", "/b", &[]),
        ("MOVE", "/b", &[to]),
        ("COPY", "/a/x", &["Destination: /b"]),
        ("PUT", "/b", &["If: (Not <DAV:no-lock>)"]),
    ] {
        assert_eq!(site.status(method, path, headers).await, 423, "{method}");
    }
    assert_eq!(site.ask("PROPPATCH", "/b", &[], set).await.status, 423);
    let listed = site.server.ask("PROPFIND", "/b", &["Depth: 0"]).await;
    assert!(listed.text().contains(&token) && listed.text().contains("Second-600"));
    // It is copied, for that does not change it.
    assert_eq!(site.status("COPY", "/b", &[to]).await, 201);
    assert_eq!(site.put("/b", &[&shows], "mine").await, 204);
    let patched = site.ask("PROPPATCH", "/b", &[&shows], set).await;
    assert_eq!(patched.status, 207);
    assert!(patched.text().contains("<P:t xmlns:P=\"urn:z\"/>"));
    assert!(patched.text().contains("403 Forbidden"));

    let again = site
        .ask("LOCK", "/b", &[&shows, "Timeout: Second-5"], "")
        .await;
    assert_eq!(again.status, 200);
    assert!(again.text().contains("Second-5<"));
    assert_eq!(site.status("LOCK", "/b", &[]).await, 412);
    let back = format!("Lock-Token: <{token}>");
    assert_eq!(site.status("UNLOCK", "/a", &[&back]).await, 409);
    assert_eq!(site.status("UNLOCK", "/b", &[&back]).await, 204);
    assert_eq!(site.put("/b", &[], "free").await, 204);
    assert_eq!(site.put("/b", &[&shows], "gone").await, 412);

    // A folder, and what lies in it.
    let token = site.lock("/a/", &[]).await.unwrap();
    assert_eq!(site.put("/a/x", &[], "no").await, 423);
    assert_eq!(site.status("MKCOL", "/a/sub", &[]).await, 423);
    assert_eq!(site.status("MOVE", "/a", &["Destination: /d"]).await, 423);
    let shows = format!("If: </a> (<{token}>)");
    assert_eq!(site.put("/a/x", &[&shows], "yes").await, 204);
    assert_eq!(site.status("DELETE", "/a", &[&shows]).await, 204);
    // The lock went with it.
    assert_eq!(site.status("MKCOL", "/a", &[]).await, 201);
    assert_eq!(site.put("/a/x", &[], "anyone").await, 201);

    // What is not there yet is made with the lock.
    let token = site.lock("/fresh", &["Depth: 0"]).await.unwrap();
    assert_eq!(site.on_disk("fresh").unwrap(), "");
    assert_eq!(site.put("/fresh", &[], "no").await, 423);
    let shows = format!("If: (<{token}>)");
    assert_eq!(site.put("/fresh", &[&shows], "yes").await, 204);
    assert_eq!(site.lock("/none/x", &[]).await, Err(409));
    assert_eq!(site.rooms(), 0);
}

#[tokio::test]
async fn a_file_that_is_cut_off_on_its_way_changes_nothing() {
    let site = Changing::start(&["b"]).await;
    let mut stream = TcpStream::connect(site.server.at).await.unwrap();
    let head = "PUT /b HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1000\r\n\r\n";
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(b"the first of it").await.unwrap();
    while site.rooms() == 0 {
        tokio::task::yield_now().await;
    }
    drop(stream);
    while site.rooms() > 0 {
        tokio::task::yield_now().await;
    }
    assert_eq!(site.on_disk("b").unwrap(), "b");
    assert_eq!(site.read("/b").await.unwrap(), "b");

    // Likewise if the place does not take it. Why is not for the client.
    for (failure, status) in [
        (Failure::Unreachable("/home/ann".into()), 503),
        (Failure::Fatal("/home/ann".into()), 500),
    ] {
        *site.disk.breaks.lock().unwrap() = Some(failure);
        let answer = site.ask("PUT", "/b", &[], "other").await;
        assert_eq!(answer.status, status);
        assert!(!answer.text().contains("/home"));
        assert_eq!(site.read("/b").await.unwrap(), "b");
    }
    assert_eq!(site.rooms(), 0);
}

#[tokio::test]
async fn a_client_is_told_before_it_sends_a_file_for_nothing() {
    let site = Changing::start(&["b"]).await;
    let ask = async |path: &str| {
        let mut stream = TcpStream::connect(site.server.at).await.unwrap();
        let head = format!(
            "PUT {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\n\
             Expect: 100-continue\r\nIf-None-Match: *\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut first = vec![0; 12];
        stream.read_exact(&mut first).await.unwrap();
        (stream, String::from_utf8(first).unwrap())
    };
    assert_eq!(ask("/b").await.1, "HTTP/1.1 412");
    let (mut stream, first) = ask("/new").await;
    assert_eq!(first, "HTTP/1.1 100");
    stream.write_all(b"abc").await.unwrap();
    let mut rest = String::new();
    stream.read_to_string(&mut rest).await.unwrap();
    assert!(rest.contains("HTTP/1.1 201"), "{rest}");
    assert_eq!(site.on_disk("new").unwrap(), "abc");
}

#[tokio::test]
async fn a_file_keeps_the_time_it_is_said_to_have() {
    let site = Changing::start(&[]).await;
    for (said, millis, answered) in [
        ("1794909600", 1_794_909_600_000, Some("accepted")),
        ("1794909600.25", 1_794_909_600_250, Some("accepted")),
        ("-1.5", -500, Some("accepted")),
    ] {
        let header = format!("X-OC-Mtime: {said}");
        let answer = site.ask("PUT", "/f", &[&header], "x").await;
        assert_eq!(answer.header("x-oc-mtime"), answered);
        let there = std::fs::metadata(site.at("f")).unwrap();
        let at = there.modified().unwrap();
        let since = match at.duration_since(UNIX_EPOCH) {
            Ok(after) => i64::try_from(after.as_millis()).unwrap(),
            Err(before) => -i64::try_from(before.duration().as_millis()).unwrap(),
        };
        assert_eq!(since, millis, "{said}");
    }
    let answer = site.ask("PUT", "/f", &["X-OC-Mtime: soon"], "x").await;
    assert_eq!((answer.status, answer.header("x-oc-mtime")), (204, None));
}

#[tokio::test]
async fn what_changes_elsewhere_meanwhile_is_not_lost() {
    let site = Changing::start(&["a/", "a/x"]).await;
    std::fs::write(site.at("a/beside"), "beside").unwrap();
    assert_eq!(site.put("/a/new", &[], "new").await, 201);
    assert_eq!(site.list("/a/").await, ["a/new", "a/x"]);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(site.list("/a/").await, ["a/beside", "a/new", "a/x"]);
    // One that is gone is not there for a client either.
    std::fs::remove_file(site.at("a/x")).unwrap();
    assert_eq!(site.status("DELETE", "/a/x", &[]).await, 404);
    assert_eq!(site.list("/a/").await, ["a/beside", "a/new"]);
}

/// While a large place is listed again, files go on being saved in it. Both
/// what the listing found and what was saved meanwhile are shown then.
#[tokio::test]
async fn what_is_changed_while_the_place_is_listed_is_not_lost() {
    use crate::serve::shelf::{Change, Found, Shelf};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("site");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("old"), "old").unwrap();
    let has_looked = Arc::new(tokio::sync::Notify::new());
    let goes_on = Arc::new(tokio::sync::Notify::new());
    let (place, looked, waits) = (root.clone(), has_looked.clone(), goes_on.clone());
    let list: Lister = Box::new(move || {
        let (place, looked, waits) = (place.clone(), looked.clone(), waits.clone());
        Box::pin(async move {
            let found = look(&place).await;
            looked.notify_one();
            waits.notified().await;
            found
        })
    });
    let shelf = Shelf::new(look(&root).await.unwrap(), list).unwrap();
    std::fs::write(root.join("beside"), "beside").unwrap();
    let listing = tokio::spawn({
        let shelf = shelf.clone();
        async move { shelf.again().await }
    });
    has_looked.notified().await;
    std::fs::write(root.join("new"), "new").unwrap();
    std::fs::remove_file(root.join("old")).unwrap();
    let new = look(&root.join("new")).await.unwrap();
    shelf.change(Change::Put("new".into(), new));
    shelf.change(Change::Made("made".into()));
    shelf.change(Change::Cut("old".into()));
    let names = |listing: &crate::serve::shelf::Listing| {
        let items = listing.items(0).into_iter();
        items.map(|item| item.name.to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(names(&*shelf.current().await), ["made", "new"]);
    goes_on.notify_one();
    let listed = listing.await.unwrap();
    assert_eq!(names(&listed), ["beside", "made", "new"]);
    // What is read of the new file is read of that file.
    let Some(Found::File(entry)) = listed.find("new") else {
        panic!("it is there")
    };
    let (source, file) = listed.source(entry).unwrap();
    assert_eq!(source.describe().await.unwrap().entries[file].0.size(), 3);
    assert_eq!(source.describe().await.unwrap().name, "new");
}

/// Many clients at once, some on the same file: each file is one that a
/// client sent, whole, and the listing is what is on disk.
#[tokio::test(flavor = "multi_thread")]
async fn clients_that_change_things_at_once_do_not_mix_them() {
    let site = Changing::start(&["a/"]).await;
    let put = async |client: usize, round: usize| {
        let body = client.to_string().repeat(10_000);
        let own = site.put(&format!("/a/{client}-{round}"), &[], &body).await;
        assert_eq!(own, 201);
        assert!(matches!(site.put("/a/all", &[], &body).await, 201 | 204));
        let folder = format!("/a/f{round}");
        let made = site.status("MKCOL", &folder, &[]).await;
        assert!(matches!(made, 201 | 405), "{made}");
        site.status("DELETE", &folder, &[]).await
    };
    let clients = (0..8).map(|client| async move {
        for round in 0..5 {
            put(client, round).await;
        }
    });
    join_all(clients).await;
    let all = site.on_disk("a/all").unwrap();
    assert_eq!(all.len(), 10_000);
    assert!(all.bytes().all(|byte| byte == all.as_bytes()[0]));
    let mut there: Vec<_> = std::fs::read_dir(site.at("a"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    there.sort();
    let listed: Vec<String> = site.list("/a/").await;
    let listed: Vec<&str> = listed.iter().map(|path| &path["a/".len()..]).collect();
    assert_eq!(listed, there);
    assert_eq!(there.len(), 41);
    assert_eq!(site.rooms(), 0);
}

#[tokio::test]
async fn who_may_not_read_may_not_write() {
    let site = Changing::asking(&["b"], Some("ann:secret")).await;
    assert_eq!(site.put("/b", &[], "x").await, 401);
    // `ann:secret`.
    let login = "Authorization: Basic YW5uOnNlY3JldA==";
    assert_eq!(site.put("/b", &[login], "x").await, 204);
    let open = Changing::start(&["b"]).await;
    // A page whose own name leads to this machine.
    let answer = open.server.send("evil.example", "PUT", "/b", &[], b"x");
    assert_eq!(answer.await.status, 421);
    assert_eq!(open.on_disk("b").unwrap(), "b");
    let offered = open.server.ask("OPTIONS", "/", &[]).await;
    assert_eq!(offered.header("dav"), Some("1, 2"));
    assert!(offered.header("allow").unwrap().contains("LOCK"));
    // A browser asks first whether a page from elsewhere may do this, and
    // is not told that it may.
    assert!(!offered.head.to_lowercase().contains("access-control"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_is_changed_as_a_program_on_that_machine_would_change_it() {
    use std::os::unix::fs::symlink;
    let site = Changing::start(&["a/", "a/x", "b"]).await;
    let outside = site.tmp.path().join("outside");
    std::fs::write(&outside, "outside").unwrap();
    symlink("a", site.at("way")).unwrap();
    symlink("a/x", site.at("to-x")).unwrap();
    symlink(&outside, site.at("a/out")).unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;

    // What is saved at a link to a file is saved in that file.
    assert_eq!(site.put("/to-x", &[], "through").await, 204);
    assert_eq!(site.on_disk("a/x").unwrap(), "through");
    assert!(site.at("to-x").is_symlink());
    assert_eq!(site.put("/way/new", &[], "new").await, 201);
    assert_eq!(site.on_disk("a/new").unwrap(), "new");
    // One that leads out of the place is not gone through.
    assert!(matches!(site.put("/a/out", &[], "mine").await, 201 | 204));
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside");
    // A link is removed and moved itself.
    assert_eq!(site.status("DELETE", "/way", &[]).await, 204);
    assert_eq!(site.on_disk("a/new").unwrap(), "new");
    let to = &["Destination: /moved"];
    assert_eq!(site.status("MOVE", "/to-x", to).await, 201);
    assert!(site.at("moved").is_symlink());
    assert_eq!(site.read("/moved").await.unwrap(), "through");
    assert_eq!(site.read("/to-x").await, None);
}
