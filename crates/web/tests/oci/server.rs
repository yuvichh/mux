//! A container registry, and another host its blobs are sent from.
//!
//! The registry lets in only who shows a token it gave, and each token is
//! good for a few requests. It gives one to anyone, or only to a login if
//! it is locked. The other host sends a blob to whoever has the signed
//! address, and refuses who shows it a token.
#[allow(
    dead_code,
    clippy::duplicate_mod,
    reason = "reuse the web test server's HTTP request and range parsers"
)]
#[path = "../origin/server.rs"]
mod http;

use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

pub(crate) const INDEX: &str = "application/vnd.oci.image.index.v1+json";
pub(crate) const MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
/// `me:secret-word`, as a request carries it.
pub(crate) const LOGIN: &str = "bWU6c2VjcmV0LXdvcmQ=";

/// What a registry holds, and how it goes wrong.
#[derive(Default)]
pub(crate) struct Shelf {
    /// Each manifest by its tag and by its digest.
    pub manifests: HashMap<String, (String, Vec<u8>)>,
    pub blobs: HashMap<String, Vec<u8>>,
    /// Whether a token is given only to a login.
    pub locked: bool,
    /// Whether the whole blob is sent where a part was asked for.
    pub whole_blobs: bool,
    /// How many requests a token is good for. None: any number.
    pub uses: Option<usize>,
}

pub(crate) struct Registry {
    /// Its name in a place: the host and the port.
    pub host: String,
    state: Arc<State>,
}

struct State {
    shelf: Mutex<Shelf>,
    /// How often each token was shown.
    tokens: Mutex<HashMap<String, usize>>,
    /// The address of every request to the registry and the other host.
    asked: Mutex<Vec<String>>,
    host: String,
    elsewhere: String,
}

pub(crate) fn sha(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let hex: Vec<String> = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{}", hex.concat())
}

impl Shelf {
    /// Puts a blob in, and gives what a manifest says of it.
    pub(crate) fn blob(&mut self, kind: &str, bytes: &[u8]) -> Value {
        self.blobs.insert(sha(bytes), bytes.to_vec());
        json!({"mediaType": kind, "digest": sha(bytes), "size": bytes.len()})
    }

    /// Puts a manifest in under its digest, and under `tag` if one is
    /// given, and gives what an index says of it.
    pub(crate) fn manifest(&mut self, tag: Option<&str>, kind: &str, body: &Value) -> Value {
        let bytes = serde_json::to_vec_pretty(body).unwrap();
        let named = json!({"mediaType": kind, "digest": sha(&bytes), "size": bytes.len()});
        for name in tag.map(str::to_owned).into_iter().chain([sha(&bytes)]) {
            self.manifests.insert(name, (kind.into(), bytes.clone()));
        }
        named
    }

    /// An artifact whose layers are files with these names.
    pub(crate) fn artifact(&mut self, tag: &str, files: &[(&str, &[u8])]) -> Value {
        let config = self.blob("application/vnd.oci.empty.v1+json", b"{}");
        let layers = files.iter().map(|(name, bytes)| {
            let mut layer = self.blob("application/octet-stream", bytes);
            layer["annotations"] = json!({"org.opencontainers.image.title": name});
            layer
        });
        let layers: Vec<Value> = layers.collect();
        let body =
            json!({"schemaVersion": 2, "mediaType": MANIFEST, "config": config, "layers": layers});
        self.manifest(Some(tag), MANIFEST, &body)
    }

    /// An image for each of `platforms`, which all share one layer, and the
    /// index that names them.
    pub(crate) fn image(&mut self, tag: &str, platforms: &[&str]) -> Value {
        let mut several = Vec::new();
        for platform in platforms {
            let config = self.blob(
                "application/json",
                format!("{{\"for\":\"{platform}\"}}").as_bytes(),
            );
            let shared = self.blob("application/gzip", b"a layer they share");
            let own = self.blob(
                "application/gzip",
                format!("a layer of {platform}").as_bytes(),
            );
            let body = json!({
                "schemaVersion": 2, "mediaType": MANIFEST,
                "config": config, "layers": [shared, own],
            });
            let mut one = self.manifest(None, MANIFEST, &body);
            let parts: Vec<&str> = platform.split('/').collect();
            one["platform"] = json!({"os": parts[0], "architecture": parts[1]});
            if let Some(variant) = parts.get(2) {
                one["platform"]["variant"] = json!(variant);
            }
            several.push(one);
        }
        let body = json!({"schemaVersion": 2, "mediaType": INDEX, "manifests": several});
        self.manifest(Some(tag), INDEX, &body)
    }
}

impl Registry {
    pub(crate) async fn start(shelf: Shelf) -> Self {
        let registry = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = registry.local_addr().unwrap().to_string();
        let state = Arc::new(State {
            shelf: Mutex::new(shelf),
            tokens: Mutex::default(),
            asked: Mutex::default(),
            host: host.clone(),
            elsewhere: elsewhere.local_addr().unwrap().to_string(),
        });
        for (listener, blobs) in [(registry, false), (elsewhere, true)] {
            let state = state.clone();
            tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let state = state.clone();
                    tokio::spawn(async move { while answer(&mut socket, &state, blobs).await {} });
                }
            });
        }
        Self { host, state }
    }

    pub(crate) fn change(&self, change: impl FnOnce(&mut Shelf)) {
        change(&mut self.state.shelf.lock().unwrap());
    }

    /// How many requests so far had `part` in their address.
    pub(crate) fn asked(&self, part: &str) -> usize {
        let asked = self.state.asked.lock().unwrap();
        asked.iter().filter(|asked| asked.contains(part)).count()
    }
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

fn reply(status: u16, body: &[u8]) -> Reply {
    Reply {
        status,
        headers: Vec::new(),
        body: body.to_vec(),
    }
}

async fn answer(socket: &mut TcpStream, state: &State, blobs: bool) -> bool {
    let Some(head) = http::read_head(socket).await else {
        return false;
    };
    let header = |key: &str| {
        head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case(key)
                .then(|| value.trim().to_owned())
        })
    };
    let address = head.split_whitespace().nth(1).unwrap().to_owned();
    state.asked.lock().unwrap().push(address.clone());
    let auth = header("authorization");
    let auth = auth.as_deref();
    let reply = if blobs {
        a_blob(state, &address, auth, header("range").as_deref())
    } else if address.starts_with("/token?") {
        a_token(state, &address, auth)
    } else {
        of_the_registry(state, &address, auth)
    };
    let mut text = format!(
        "HTTP/1.1 {} Registry\r\nContent-Length: {}\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        let _ = write!(text, "{name}: {value}\r\n");
    }
    text.push_str("\r\n");
    socket.write_all(text.as_bytes()).await.is_ok() && socket.write_all(&reply.body).await.is_ok()
}

fn a_token(state: &State, address: &str, auth: Option<&str>) -> Reply {
    let locked = state.shelf.lock().unwrap().locked;
    let asked_right = address.contains("scope=repository%3Aorg%2Fsample%3Apull")
        && address.contains("service=the+registry%2C+of+tests");
    if !asked_right || (locked && auth != Some(&format!("Basic {LOGIN}"))) {
        return reply(401, b"private-error");
    }
    let mut tokens = state.tokens.lock().unwrap();
    let token = format!("private-token-{}", tokens.len());
    tokens.insert(token.clone(), 0);
    reply(200, json!({"token": token}).to_string().as_bytes())
}

fn of_the_registry(state: &State, address: &str, auth: Option<&str>) -> Reply {
    let shelf = state.shelf.lock().unwrap();
    let mut tokens = state.tokens.lock().unwrap();
    let shown = auth.and_then(|auth| auth.strip_prefix("Bearer "));
    let uses = shown.and_then(|token| tokens.get_mut(token));
    let let_in = uses.is_some_and(|uses| {
        *uses += 1;
        shelf.uses.is_none_or(|most| *uses <= most)
    });
    if !let_in {
        let mut refused = reply(401, b"private-error");
        let challenge = format!(
            "Bearer realm=\"http://{}/token\",service=\"the registry, of tests\",scope=\"repository:org/sample:pull\"",
            state.host
        );
        refused.headers.push(("WWW-Authenticate", challenge));
        return refused;
    }
    let below = address.strip_prefix("/v2/org/sample/").unwrap_or_default();
    if let Some((kind, bytes)) = below
        .strip_prefix("manifests/")
        .and_then(|name| shelf.manifests.get(name))
    {
        let mut found = reply(200, bytes);
        found.headers.push(("Content-Type", kind.clone()));
        return found;
    }
    if let Some(digest) = below.strip_prefix("blobs/") {
        let mut sent_on = reply(307, b"");
        let to = format!("http://{}/{digest}?sig=private-link", state.elsewhere);
        sent_on.headers.push(("Location", to));
        return sent_on;
    }
    reply(404, b"")
}

fn a_blob(state: &State, address: &str, auth: Option<&str>, range: Option<&str>) -> Reply {
    let shelf = state.shelf.lock().unwrap();
    let digest = address
        .strip_prefix('/')
        .and_then(|address| address.strip_suffix("?sig=private-link"));
    let Some(bytes) = digest.and_then(|digest| shelf.blobs.get(digest)) else {
        return reply(404, b"");
    };
    if auth.is_some() {
        return reply(400, b"one way of proving who asks is enough");
    }
    let part = range.and_then(|range| http::parse_range(range, bytes.len()));
    match part.filter(|_| !shelf.whole_blobs) {
        Some(http::Asked::Part(first, last)) => {
            let mut found = reply(206, &bytes[first..=last]);
            let range = format!("bytes {first}-{last}/{}", bytes.len());
            found.headers.push(("Content-Range", range));
            found
        }
        _ => reply(200, bytes),
    }
}
