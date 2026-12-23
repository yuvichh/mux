//! OneDrive as Microsoft Graph has it, for a tree in memory.

use super::*;
use crate::tests::drives::{Arriving, Node, Reply, Request, World};

/// How many entries are in one answer to a listing.
const PAGE: usize = 2;

pub(crate) fn at(host: &str) -> OneDrive {
    let said = |name: &str| (name == "MUX_ONEDRIVE_ACCESS_TOKEN").then(|| "test".to_owned());
    let mut drive = OneDrive::new(&said).unwrap();
    drive.base = format!("{host}/graph");
    drive
}

fn hash(bytes: &[u8]) -> String {
    let mut hasher = engine::digest::Hasher::new(DigestKind::QuickXor);
    hasher.update(bytes);
    STANDARD.encode(hasher.finish().bytes())
}

fn tag(node: &Node) -> String {
    format!("\"{{{}}},{}\"", node.id, node.version)
}

fn said_of(node: &Node, host: &str, lies: bool) -> Value {
    let mut said = json!({
        "id": node.id, "name": node.name(), "eTag": tag(node), "size": 12,
        "lastModifiedDateTime": "2026-12-01T00:00:00Z",
        "fileSystemInfo": {"lastModifiedDateTime": node.modified},
    });
    if let Some(bytes) = &node.bytes {
        let quick = hash(if lies { b"other" } else { bytes });
        said["size"] = json!(bytes.len());
        said["file"] = json!({"hashes": {"quickXorHash": quick}});
        said["@microsoft.graph.downloadUrl"] = json!(format!("{host}/key/{}", node.version));
    } else {
        said["folder"] = json!({"childCount": 3});
    }
    said
}

fn no(status: u16, code: &str) -> Reply {
    Reply::json(status, &json!({"error": {"code": code}}))
}

/// Whether a request that is for one version finds that version.
fn is_still(request: &Request, there: Option<&Node>) -> bool {
    let wanted = request.header("if-match");
    wanted.is_none_or(|wanted| there.is_some_and(|there| tag(there) == wanted))
}

/// Puts a file as `item` says, if it may.
fn written(world: &mut World, path: &str, item: &Value, bytes: &[u8], host: &str) -> Reply {
    if world.find(path).is_some() && item[CONFLICT] != "replace" {
        return no(409, "nameAlreadyExists");
    }
    let at = item["fileSystemInfo"]["lastModifiedDateTime"].as_str();
    let node = world.put(path, Some(bytes), at.unwrap_or("2026-12-01T00:00:00Z"));
    Reply::json(201, &said_of(&node, host, world.lies))
}

/// What is meant, by its path or by its id, and what of it.
fn meant<'a>(world: &World, path: &'a str) -> Option<(String, &'a str)> {
    if let Some(rest) = path.strip_prefix("/items/") {
        let (id, more) = rest.split_once('/').unwrap_or((rest, ""));
        return Some((world.of_id(id)?.path.clone(), more));
    }
    let rest = path.strip_prefix("/root").unwrap();
    let Some(rest) = rest.strip_prefix(":/") else {
        return Some((String::new(), rest.trim_start_matches('/')));
    };
    let (key, more) = rest.split_once(":/").unwrap_or((rest, ""));
    Some((key.to_owned(), more))
}

pub(crate) fn answer(world: &mut World, request: &Request, host: &str) -> Reply {
    if !matches!(request.method.as_str(), "GET" | "DELETE") {
        let length = request.body.len().to_string();
        assert_eq!(request.header("content-length"), Some(length.as_str()));
    }
    if let Some(key) = request.path.strip_prefix("/key/") {
        assert_eq!(request.header("authorization"), None);
        return with_a_key(world, request, key, host);
    }
    assert_eq!(request.header("authorization"), Some("Bearer test"));
    let path = request.path.strip_prefix("/graph/me/drive").unwrap();
    if path.is_empty() {
        return Reply::json(200, &json!({"id": "whose", "quota": world.quota}));
    }
    let Some((key, more)) = meant(world, path) else {
        return no(404, "itemNotFound");
    };
    let there = world.find(&key).cloned();
    if !is_still(request, there.as_ref()) {
        return no(412, "resourceModified");
    }
    match (request.method.as_str(), more, &there) {
        ("PUT", "content", _) => {
            let (_, behaviour) = request.query.split_once('=').unwrap();
            written(
                world,
                &key,
                &json!({ CONFLICT: behaviour }),
                &request.body,
                host,
            )
        }
        ("POST", "createUploadSession", _) => {
            let item = &request.json()["item"];
            if there.is_some() && item[CONFLICT] != "replace" {
                return no(409, "nameAlreadyExists");
            }
            let id = format!("s{}", world.asked.len());
            let arriving = Arriving {
                bytes: Vec::new(),
                said: json!([key, item, there.map(|node| tag(&node))]),
            };
            world.arriving.insert(id.clone(), arriving);
            Reply::json(200, &json!({"uploadUrl": format!("{host}/key/{id}")}))
        }
        (_, _, None) => no(404, "itemNotFound"),
        ("GET", "", Some(node)) => Reply::json(200, &said_of(node, host, world.lies)),
        ("GET", "children", Some(node)) => {
            let from = request
                .query
                .split_once("skip=")
                .map_or(0, |(_, n)| n.parse().unwrap());
            let all = world.inside(&key);
            let page = all.iter().skip(from).take(PAGE);
            let page: Vec<Value> = page.map(|node| said_of(node, host, world.lies)).collect();
            let mut said = json!({"value": page});
            if from + PAGE < all.len() {
                let next = format!("{host}/graph/me/drive/items/{}/children", node.id);
                said["@odata.nextLink"] = json!(format!("{next}?skip={}", from + PAGE));
            }
            Reply::json(200, &said)
        }
        ("POST", "children", Some(_)) => {
            let asked = request.json();
            assert_eq!(asked[CONFLICT], "fail");
            let path = crate::join(&key, asked["name"].as_str().unwrap());
            if world.find(&path).is_some() {
                return no(409, "nameAlreadyExists");
            }
            let node = world.put(&path, None, "2026-12-01T00:00:00Z");
            Reply::json(201, &said_of(&node, host, world.lies))
        }
        (method, "createLink" | "permissions" | "permissions/any one", Some(node)) => {
            opened(world, method, request, &node.id)
        }
        ("POST", "copy", Some(node)) => {
            let to = target(world, &request.json());
            world.put(&to, node.bytes.as_deref(), &node.modified);
            Reply {
                headers: vec![("Location".into(), format!("{host}/key/copying"))],
                ..Reply::plain(202, "")
            }
        }
        ("PATCH", "", Some(node)) => changed(world, request, &key, node),
        ("DELETE", "", Some(_)) => {
            world.take(&key);
            Reply::plain(204, "")
        }
        other => panic!("{:?}", other.1),
    }
}

/// Gives what is at `key` another time, or another place.
fn changed(world: &mut World, request: &Request, key: &str, node: &Node) -> Reply {
    let asked = request.json();
    if let Some(at) = asked["fileSystemInfo"]["lastModifiedDateTime"].as_str() {
        world.set_time(key, at);
    } else {
        assert_eq!(request.query, format!("{CONFLICT}=fail"));
        let to = target(world, &asked);
        if world.find(&to).is_some_and(|there| there.id != node.id) {
            return no(409, "nameAlreadyExists");
        }
        world.rename(key, &to);
    }
    Reply::json(200, &json!({}))
}

/// Opens the item `id` to anyone, says whom it is open to, or closes it.
fn opened(world: &mut World, method: &str, request: &Request, id: &str) -> Reply {
    match method {
        "POST" => {
            let asked = request.json();
            assert_eq!(asked["type"], "view");
            assert_eq!(asked["scope"], "anonymous");
            let ends = asked["expirationDateTime"].as_str().map(str::to_owned);
            let ends = ends.filter(|_| !world.endless);
            world.links.insert(id.to_owned(), ends);
            Reply::json(201, &open_to(world, id).pop().unwrap())
        }
        "GET" => Reply::json(200, &json!({"value": open_to(world, id)})),
        _ => {
            assert_eq!(method, "DELETE");
            world.links.remove(id).unwrap();
            Reply::plain(204, "")
        }
    }
}

/// Whom the item `id` is open to: whose it is, a group by a link of its own,
/// and whoever has the link if there is one.
fn open_to(world: &World, id: &str) -> Vec<Value> {
    let mut all = vec![
        json!({"id": "whose", "roles": ["owner"], "grantedToV2": {}}),
        json!({"id": "group", "roles": ["read"], "link": {"scope": "organization",
            "webUrl": "https://1drv.ms/group"}}),
    ];
    if let Some(ends) = world.links.get(id) {
        let link = json!({"type": "view", "scope": "anonymous",
            "webUrl": format!("https://1drv.ms/{id}")});
        let mut one = json!({"id": "any one", "roles": ["read"], "link": link});
        if let Some(ends) = ends {
            one["expirationDateTime"] = json!(ends);
        }
        all.push(one);
    }
    all
}

fn target(world: &World, asked: &Value) -> String {
    let parent = asked["parentReference"]["id"].as_str().unwrap();
    let parent = world.of_id(parent).unwrap();
    assert!(parent.bytes.is_none());
    crate::join(&parent.path, asked["name"].as_str().unwrap())
}

/// What is asked at an address that is a key by itself.
fn with_a_key(world: &mut World, request: &Request, key: &str, host: &str) -> Reply {
    if key == "copying" {
        let asked = world
            .asked
            .iter()
            .filter(|line| line.ends_with(key))
            .count();
        let state = if asked % 2 == 1 {
            "inProgress"
        } else {
            "completed"
        };
        return Reply::json(200, &json!({"status": state}));
    }
    if !key.starts_with('s') {
        return request.part_of(&world.versions[&key.parse().unwrap()]);
    }
    let taken = request.method == "GET" || world.takes_a_part();
    let Some(arriving) = world.arriving.get_mut(key) else {
        return no(404, "itemNotFound");
    };
    if !taken {
        return Reply::plain(503, "later");
    }
    let has = arriving.bytes.len();
    let next = |at: usize| json!({"nextExpectedRanges": [format!("{at}-")]});
    if request.method == "GET" {
        return Reply::json(200, &next(has));
    }
    let range = request.header("content-range").unwrap();
    let (range, size) = range
        .strip_prefix("bytes ")
        .unwrap()
        .split_once('/')
        .unwrap();
    let (from, to) = range.split_once('-').unwrap();
    let [from, to, size] = [from, to, size].map(|n| n.parse::<usize>().unwrap());
    assert_eq!((from, to + 1), (has, has + request.body.len()));
    arriving.bytes.extend_from_slice(&request.body);
    if to + 1 < size {
        assert_eq!(request.body.len() % (320 * 1024), 0);
        return Reply::json(202, &next(to + 1));
    }
    let arrived = world.arriving.remove(key).unwrap();
    let (path, item, old) = (&arrived.said[0], &arrived.said[1], &arrived.said[2]);
    let path = path.as_str().unwrap();
    let now = world.find(path).map(tag);
    if now.as_deref() != old.as_str() {
        return no(412, "resourceModified");
    }
    written(world, path, item, &arrived.bytes, host)
}

/// Digests that Microsoft's own code gives.
#[test]
fn a_digest_is_the_one_onedrive_has() {
    for (bytes, digest) in [
        (&[][..], "AAAAAAAAAAAAAAAAAAAAAAAAAAA="),
        (&[0x4a], "SgAAAAAAAAAAAAAAAQAAAAAAAAA="),
        (&[0xb5, 0xb4], "taAFAAAAAAAAAAAAAgAAAAAAAAA="),
    ] {
        assert_eq!(hash(bytes), digest);
    }
}

/// An address OneDrive gives is a key, and is followed only if nobody on
/// the way can read it. An id goes into an address, and is only an id.
#[test]
fn an_address_and_an_id_are_looked_at_before_they_are_used() {
    let allowed = |url: &str| web_key(&Url::parse(url).unwrap());
    assert!(allowed("https://my.microsoftpersonalcontent.com/up?key"));
    assert!(!allowed("http://example.org/up?key"));
    let drive = at("http://127.0.0.1:1");
    assert!(drive.of_id("01ABC!s2f.4-_").is_ok());
    for odd in ["", "a/b", "a?b", "a:b", "é"] {
        assert!(drive.of_id(odd).is_err(), "{odd}");
    }
    assert_eq!(
        drive.at("a b/ü:#", "children"),
        "http://127.0.0.1:1/graph/me/drive/root:/a%20b/%C3%BC%3A%23:/children"
    );
}

/// A file that changed after it was seen is not read as the one it was, and
/// one that is there takes another time.
#[tokio::test]
async fn a_changed_file_is_not_read_and_a_time_can_be_set() {
    let (host, world) = crate::tests::drives::serve(answer).await;
    let put = |bytes: &[u8]| {
        let mut world = world.lock().unwrap();
        world.put("a", Some(bytes), "2026-11-17T10:00:00Z");
    };
    put(b"first");
    let drive = at(&host);
    let native: &dyn Native = &drive;
    let seen = native.file("a").await.unwrap().unwrap();
    put(b"other");
    let read = native.read_at(&seen, 0, 5, "a".into()).await;
    assert!(matches!(read, Err(Failure::Changed(_))), "{read:?}");
    let at = Timestamp {
        seconds: 1_700_000_000,
        nanos: 0,
    };
    native.touch("a", at).await.unwrap();
    let world = world.lock().unwrap();
    let now = world.find("a").unwrap();
    assert_eq!(now.modified, "2023-11-14T22:13:20Z");
    assert_eq!(now.bytes.as_deref(), Some(&b"other"[..]));
}
