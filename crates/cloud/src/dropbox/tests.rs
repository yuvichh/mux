//! Dropbox as version 2 of its API has it, for a tree in memory.

use super::*;
use crate::tests::drives::{Arriving, Node, Reply, Request, World};

/// How many entries are in one answer to a listing.
const PAGE: usize = 2;

pub(crate) fn at(host: &str) -> Dropbox {
    let said = |name: &str| (name == "MUX_DROPBOX_ACCESS_TOKEN").then(|| "test".to_owned());
    let mut dropbox = Dropbox::new(&said).unwrap();
    dropbox.api = format!("{host}/api");
    dropbox.content = format!("{host}/content");
    dropbox
}

fn no(summary: &str) -> Reply {
    Reply::json(
        409,
        &json!({"error_summary": format!("{summary}/.."), "error": {".tag": "path"}}),
    )
}

fn hash(bytes: &[u8]) -> String {
    let mut hasher = engine::digest::Hasher::new(DigestKind::Dropbox);
    hasher.update(bytes);
    model::hex::encode(hasher.finish().bytes())
}

fn rev(node: &Node) -> String {
    node.version.to_string()
}

fn said_of(node: &Node, lies: bool) -> Value {
    let Some(bytes) = &node.bytes else {
        return json!({".tag": "folder", "name": node.name(), "id": format!("id:{}", node.id)});
    };
    let bytes = if lies { &b"other"[..] } else { bytes };
    json!({
        ".tag": "file", "name": node.name(), "id": format!("id:{}", node.id),
        "rev": rev(node), "size": node.bytes.as_ref().map(Vec::len),
        "client_modified": node.modified, "server_modified": "2026-12-01T00:00:00Z",
        "content_hash": hash(bytes), "is_downloadable": true,
    })
}

/// The path in an argument, which has a `/` before it if it is not the top.
fn key(path: &Value) -> String {
    let path = path.as_str().unwrap();
    assert!(path.is_empty() || path.starts_with('/'), "{path}");
    path.trim_start_matches('/').to_owned()
}

fn commit(world: &mut World, args: &Value, bytes: &[u8]) -> Reply {
    assert_eq!(args["strict_conflict"], true);
    let path = key(&args["path"]);
    let there = world.find(&path).cloned();
    let allowed = match (&args["mode"], &there) {
        (Value::String(add), None) => add == "add",
        (mode, Some(there)) => {
            mode[".tag"] == "update" && mode["update"] == rev(there) && there.bytes.is_some()
        }
        _ => false,
    };
    if !allowed {
        return no("path/conflict/file");
    }
    let modified = args["client_modified"].as_str();
    let node = world.put(
        &path,
        Some(bytes),
        modified.unwrap_or("2026-12-01T00:00:00Z"),
    );
    let mut said = said_of(&node, world.lies);
    // What was written is said with no word for what it is.
    said.as_object_mut().unwrap().remove(".tag");
    Reply::json(200, &said)
}

fn listed(world: &World, path: &str, from: usize) -> Reply {
    let all = world.inside(path);
    let page: Vec<Value> = all
        .iter()
        .skip(from)
        .take(PAGE)
        .map(|n| said_of(n, world.lies))
        .collect();
    let more = from + PAGE < all.len();
    let cursor = format!("{}:{path}", from + PAGE);
    Reply::json(
        200,
        &json!({"entries": page, "cursor": cursor, "has_more": more}),
    )
}

pub(crate) fn answer(world: &mut World, request: &Request, _host: &str) -> Reply {
    assert_eq!(request.method, "POST");
    assert_eq!(request.header("authorization"), Some("Bearer test"));
    // One with nothing in it has to say so too.
    let length = request.body.len().to_string();
    assert_eq!(request.header("content-length"), Some(length.as_str()));
    if let Some(what) = request.path.strip_prefix("/content/files/") {
        let args = request.header("dropbox-api-arg").unwrap();
        assert!(args.is_ascii());
        return content(world, request, what, &serde_json::from_str(args).unwrap());
    }
    let args = request.json();
    let moved = |world: &mut World, copy: bool| {
        let (from, to) = (key(&args["from_path"]), key(&args["to_path"]));
        let Some(node) = world.find(&from).cloned() else {
            return no("from_lookup/not_found");
        };
        if world.find(&to).is_some_and(|there| there.id != node.id) {
            return no("to/conflict/file");
        }
        if copy {
            world.put(&to, node.bytes.as_deref(), &node.modified);
        } else {
            world.rename(&from, &to);
        }
        Reply::json(
            200,
            &json!({"metadata": said_of(world.find(&to).unwrap(), world.lies)}),
        )
    };
    match request.path.strip_prefix("/api/").unwrap() {
        "users/get_current_account" => {
            assert_eq!(args, Value::Null);
            Reply::json(200, &json!({"account_id": "whose"}))
        }
        "users/get_space_usage" => {
            assert_eq!(args, Value::Null);
            Reply::json(200, &world.quota)
        }
        "files/get_metadata" => {
            assert_ne!(args["path"], "");
            match world.find(&key(&args["path"])) {
                Some(node) => Reply::json(200, &said_of(node, world.lies)),
                None => no("path/not_found"),
            }
        }
        "files/list_folder" => {
            let path = key(&args["path"]);
            match world.find(&path) {
                Some(node) if node.bytes.is_none() => listed(world, &path, 0),
                _ => no("path/not_found"),
            }
        }
        "files/list_folder/continue" => {
            let (from, path) = args["cursor"].as_str().unwrap().split_once(':').unwrap();
            listed(world, path, from.parse().unwrap())
        }
        "files/create_folder_v2" => {
            let path = key(&args["path"]);
            if let Some(node) = world.find(&path) {
                let kind = if node.bytes.is_none() {
                    "folder"
                } else {
                    "file"
                };
                return no(&format!("path/conflict/{kind}"));
            }
            let mut above = crate::native::split(&path).0;
            while !above.is_empty() {
                if world.find(above).is_some_and(|node| node.bytes.is_some()) {
                    return no("path/conflict/file_ancestor");
                }
                above = crate::native::split(above).0;
            }
            let node = world.put(&path, None, "");
            Reply::json(200, &json!({"metadata": said_of(&node, world.lies)}))
        }
        what if what.starts_with("sharing/") => links(world, what, &args),
        "files/copy_v2" => moved(world, true),
        "files/move_v2" => moved(world, false),
        "files/delete_v2" => {
            let path = key(&args["path"]);
            let Some(node) = world.find(&path) else {
                return no("path_lookup/not_found");
            };
            if !args["parent_rev"].is_null() && args["parent_rev"] != rev(node) {
                return no("path_write/conflict/file");
            }
            world.take(&path);
            Reply::json(200, &json!({"metadata": {}}))
        }
        other => panic!("{other}"),
    }
}

/// The links to things, each of which has the id of the thing in it.
fn links(world: &mut World, what: &str, args: &Value) -> Reply {
    let link = |id: &str, ends: &Option<String>| {
        let url = format!("https://www.dropbox.com/scl/fi/{id}/name?rlkey=x&dl=0");
        let mut link = json!({".tag": "file", "url": url, "id": format!("id:{id}")});
        if let Some(ends) = ends {
            link["expires"] = json!(ends);
        }
        link
    };
    let of_url = || {
        let url = args["url"].as_str().unwrap();
        url.split('/').nth(5).unwrap().to_owned()
    };
    let ends = args["settings"]["expires"].as_str().map(str::to_owned);
    if ends.is_some() && world.endless {
        return no("settings_error/not_authorized");
    }
    let id = if args["url"].is_null() {
        world.find(&key(&args["path"])).unwrap().id.clone()
    } else {
        of_url()
    };
    match what {
        "sharing/create_shared_link_with_settings" => {
            assert_eq!(args["settings"]["audience"], "public");
            assert_eq!(args["settings"]["access"], "viewer");
            if world.links.contains_key(&id) {
                return no("shared_link_already_exists");
            }
            world.links.insert(id.clone(), ends.clone());
            Reply::json(200, &link(&id, &ends))
        }
        "sharing/list_shared_links" => {
            assert_eq!(args["direct_only"], true);
            let found = world.links.get(&id).map(|ends| link(&id, ends));
            let found: Vec<Value> = found.into_iter().collect();
            Reply::json(200, &json!({"links": found, "has_more": false}))
        }
        "sharing/modify_shared_link_settings" => {
            world.links.insert(id.clone(), ends.clone()).unwrap();
            Reply::json(200, &link(&id, &ends))
        }
        "sharing/revoke_shared_link" => {
            world.links.remove(&id).unwrap();
            Reply::plain(200, "null")
        }
        other => panic!("{other}"),
    }
}

fn content(world: &mut World, request: &Request, what: &str, args: &Value) -> Reply {
    let session = args["cursor"]["session_id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let astray = |world: &World| {
        let has = world.arriving.get(&session)?.bytes.len();
        (args["cursor"]["offset"] != has).then(|| {
            let error = json!({".tag": "incorrect_offset", "correct_offset": has});
            Reply::json(
                409,
                &json!({"error_summary": "incorrect_offset/..", "error": error}),
            )
        })
    };
    match what {
        "download" => {
            let rev = args["path"].as_str().unwrap().strip_prefix("rev:").unwrap();
            match world.versions.get(&rev.parse().unwrap()) {
                Some(bytes) => request.part_of(bytes),
                None => no("path/not_found"),
            }
        }
        "upload" => commit(world, args, &request.body),
        "upload_session/start" => {
            let id = format!("s{}", world.asked.len());
            let arriving = Arriving {
                bytes: Vec::new(),
                said: Value::Null,
            };
            world.arriving.insert(id.clone(), arriving);
            Reply::json(200, &json!({"session_id": id}))
        }
        _ if !world.arriving.contains_key(&session) => no("not_found"),
        _ if !request.body.is_empty() && !world.takes_a_part() => Reply::plain(503, "later"),
        "upload_session/append_v2" => {
            if let Some(astray) = astray(world) {
                return astray;
            }
            let arriving = world.arriving.get_mut(&session).unwrap();
            arriving.bytes.extend_from_slice(&request.body);
            Reply::plain(200, "null")
        }
        "upload_session/finish" => {
            if let Some(astray) = astray(world) {
                return astray;
            }
            let mut arrived = world.arriving.remove(&session).unwrap();
            arrived.bytes.extend_from_slice(&request.body);
            commit(world, &args["commit"], &arrived.bytes)
        }
        other => panic!("{other}"),
    }
}

/// The digest of no bytes, and one of more than a block, as Dropbox's own
/// description of it gives the way to make one.
#[test]
fn a_header_holds_only_plain_letters() {
    let args = json!({"path": "/Größe \u{1f600}/\u{7f}\"x\""});
    let text = plain(&args);
    assert!(
        text.bytes().all(|byte| (b' '..=b'~').contains(&byte)),
        "{text}"
    );
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), args);
}

/// A document that lives only in Dropbox has no bytes to copy, and what
/// Dropbox says of a file has to be whole.
#[test]
fn what_dropbox_says_is_read_or_refused() {
    let read = |value: Value| serde_json::from_value::<Entry>(value).unwrap().item();
    let paper = json!({".tag": "file", "name": "x.paper", "size": 4, "rev": "1",
        "is_downloadable": false});
    let paper = read(paper).unwrap();
    assert_eq!((paper.folder, paper.size), (false, None));
    for odd in [
        json!({".tag": "deleted", "name": "x"}),
        json!({".tag": "file", "name": "x", "size": 4}),
        json!({".tag": "file", "name": "x", "rev": "1"}),
    ] {
        assert!(matches!(read(odd), Err(Failure::Corrupt(_))));
    }
}

#[tokio::test]
async fn the_time_of_a_file_that_is_there_cannot_be_changed() {
    let (host, world) = crate::tests::drives::serve(answer).await;
    world
        .lock()
        .unwrap()
        .put("a", Some(b"x"), "2026-11-17T10:00:00Z");
    let dropbox = at(&host);
    let native: &dyn Native = &dropbox;
    let at = Timestamp {
        seconds: 1,
        nanos: 0,
    };
    let refused = native.touch("a", at).await.unwrap_err();
    assert!(
        refused.to_string().contains("only with its bytes"),
        "{refused}"
    );
}
