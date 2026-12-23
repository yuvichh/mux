//! Signing in to a drive, and what is kept of it.
//!
//! A drive lets in a program that its owner has allowed. Asking them is
//! done in their browser, as RFC 8252 has it for a program with no server
//! of its own: the browser is sent to the drive's page, and from there
//! back to this machine with a code, which is good once and only together
//! with a secret that never left here (RFC 7636). What the drive then gives
//! lets mux in until its owner takes it back.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use model::place::Failure;
use reqwest::{Client, StatusCode, Url};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// How long the browser is waited for.
const PATIENCE: Duration = Duration::from_mins(10);

/// The longest request a browser sends that is read.
const LONGEST: usize = 16 * 1024;

/// A drive that can be signed in to.
#[derive(Debug, Clone)]
struct Provider {
    /// How a place in it begins: `gdrive`.
    scheme: &'static str,
    /// What it is called.
    name: &'static str,
    /// What its variables in the environment begin with.
    prefix: &'static str,
    /// The page that asks the owner.
    authorize: String,
    /// Where a code is given for a token.
    token: String,
    /// Where a permission is taken back.
    revoke: Option<String>,
    /// What is asked for, to read and write and only to read.
    scopes: [&'static str; 2],
    /// What else the page is told.
    more: &'static [(&'static str, &'static str)],
    /// Whether a client of it has to have a secret.
    has_secret: bool,
    /// Where the browser is sent back to, before and after the port. One
    /// drive takes any port, and another only an address it was told of.
    back: (&'static str, u16, &'static str),
}

/// The drives that can be signed in to, by the scheme of places in them.
pub const DRIVES: [&str; 3] = ["gdrive", "dropbox", "onedrive"];

fn provider(scheme: &str) -> Option<Provider> {
    match scheme {
        "gdrive" => Some(Provider {
            scheme: "gdrive",
            name: "Google Drive",
            prefix: "MUX_GDRIVE_",
            authorize: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            revoke: Some("https://oauth2.googleapis.com/revoke".into()),
            scopes: [
                "https://www.googleapis.com/auth/drive",
                "https://www.googleapis.com/auth/drive.readonly",
            ],
            // Without the second a drive that was allowed before gives no
            // token that lasts.
            more: &[("access_type", "offline"), ("prompt", "consent")],
            has_secret: true,
            back: ("http://127.0.0.1:", 0, ""),
        }),
        "dropbox" => Some(Provider {
            scheme: "dropbox",
            name: "Dropbox",
            prefix: "MUX_DROPBOX_",
            authorize: "https://www.dropbox.com/oauth2/authorize".into(),
            token: "https://api.dropboxapi.com/oauth2/token".into(),
            revoke: None,
            scopes: [
                "account_info.read files.metadata.read files.metadata.write files.content.read \
                 files.content.write sharing.read sharing.write",
                "account_info.read files.metadata.read files.content.read",
            ],
            more: &[("token_access_type", "offline")],
            has_secret: false,
            // Dropbox knows an address letter by letter. This is the one an
            // app that was made for rclone has too.
            back: ("http://localhost:", 53682, "/"),
        }),
        "onedrive" => Some(Provider {
            scheme: "onedrive",
            name: "OneDrive",
            prefix: "MUX_ONEDRIVE_",
            authorize: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
            token: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
            revoke: None,
            scopes: [
                "Files.ReadWrite offline_access",
                "Files.Read offline_access",
            ],
            more: &[],
            has_secret: false,
            back: ("http://localhost:", 0, ""),
        }),
        _ => None,
    }
}

fn named(scheme: &str) -> Result<Provider, Failure> {
    let bare = scheme.split(':').next().unwrap_or(scheme);
    provider(bare).ok_or_else(|| {
        Failure::Fatal(format!(
            "There is no signing in to {bare:?}. The drives are {}.",
            DRIVES.join(", ")
        ))
    })
}

/// What lets mux into one drive.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    refresh_token: String,
}

/// The file sign-ins are kept in, by the scheme of each drive.
struct Book(PathBuf);

impl Book {
    /// The one of this user, beside the key of this machine, or the one
    /// `MUX_LOGINS` names.
    fn usual() -> Option<Self> {
        let named = std::env::var_os("MUX_LOGINS").filter(|path| !path.is_empty());
        if let Some(path) = named {
            return Some(Self(path.into()));
        }
        Some(Self(dirs::config_dir()?.join("mux").join("logins.json")))
    }

    fn cannot(&self, what: &str, why: &dyn std::fmt::Display) -> Failure {
        Failure::Fatal(format!("{} cannot be {what}: {why}", self.0.display()))
    }

    fn read(&self) -> Result<BTreeMap<String, Kept>, Failure> {
        match std::fs::read(&self.0) {
            // What is wrong in it is not said, since that is a secret.
            Ok(text) => serde_json::from_slice(&text)
                .map_err(|_| self.cannot("read", &"it is not what mux wrote. Remove it")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(self.cannot("read", &e)),
        }
    }

    /// Changes what is kept, in one step: a file that is read meanwhile is
    /// the old one or the new one. Only this user can read it.
    fn change(&self, change: impl FnOnce(&mut BTreeMap<String, Kept>)) -> Result<(), Failure> {
        let mut kept = self.read()?;
        change(&mut kept);
        let folder = self.0.parent().unwrap_or_else(|| Path::new("."));
        let written = || -> std::io::Result<()> {
            std::fs::create_dir_all(folder)?;
            // Made with no permissions for anyone else.
            let mut file = tempfile::NamedTempFile::new_in(folder)?;
            file.write_all(&serde_json::to_vec_pretty(&kept)?)?;
            file.as_file().sync_all()?;
            file.persist(&self.0).map_err(|e| e.error)?;
            Ok(())
        };
        written().map_err(|e| self.cannot("written", &e))
    }

    fn renew(&self, scheme: &str, old: &str, new: &str) {
        let is_old = |kept: &Kept| kept.refresh_token == old;
        let all = self.read().unwrap_or_default();
        if all.get(scheme).is_some_and(is_old) {
            let _ = self.change(|all| {
                if let Some(kept) = all.get_mut(scheme).filter(|kept| is_old(kept)) {
                    new.clone_into(&mut kept.refresh_token);
                }
            });
        }
    }
}

/// What an earlier sign-in says under the name of a variable, for a drive
/// that the environment itself gives no token for.
pub(crate) fn kept(name: &str, said: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut all = DRIVES.into_iter().filter_map(provider);
    let provider = all.find(|p| name.starts_with(p.prefix))?;
    let given = |what: &str| said(&format!("{}{what}", provider.prefix)).is_some();
    if given("ACCESS_TOKEN") || given("REFRESH_TOKEN") {
        return None;
    }
    let mut kept = Book::usual()?.read().ok()?;
    let kept = kept.remove(provider.scheme)?;
    match name.strip_prefix(provider.prefix)? {
        "REFRESH_TOKEN" => Some(kept.refresh_token),
        "CLIENT_ID" => Some(kept.client_id),
        "CLIENT_SECRET" => kept.client_secret,
        _ => None,
    }
}

/// Keeps the newer token of a drive that gives another each time, if the
/// `old` one is what is kept. The old one is good for a while yet, so if
/// this cannot be written nothing is lost now.
pub(crate) fn renewed(scheme: &str, old: &str, new: &str) {
    if let Some(book) = Book::usual() {
        book.renew(scheme, old, new);
    }
}

fn random() -> Result<String, Failure> {
    let mut bytes = [0; 32];
    let made = SystemRandom::new().fill(&mut bytes);
    made.map_err(|_| Failure::Fatal("This system gives no random numbers.".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// A sign-in that waits for the owner of the drive to allow it.
pub struct SignIn {
    provider: Provider,
    client: Client,
    id: String,
    secret: Option<String>,
    listener: TcpListener,
    /// The address the browser is sent back to.
    back: String,
    /// The page to open.
    page: Url,
    /// Known to this sign-in alone: an answer without it is not the answer.
    state: String,
    verifier: String,
}

// None of what makes it work is shown.
impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SignIn({})", self.provider.scheme)
    }
}

#[derive(Deserialize)]
struct Given {
    refresh_token: Option<String>,
}

/// What the browser came back with.
enum Answer {
    Code(String),
    /// The owner said no, or the drive did, in the word it used.
    No(String),
}

impl SignIn {
    /// Makes ready to sign in to the drive that places written `scheme`
    /// are in.
    ///
    /// # Errors
    ///
    /// Returns a failure if there is no such drive, or if the environment
    /// does not name the client to ask as.
    pub async fn begin(scheme: &str, read_only: bool) -> Result<Self, Failure> {
        let said = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Self::with(named(scheme)?, &said, read_only).await
    }

    async fn with(
        provider: Provider,
        said: &(dyn Fn(&str) -> Option<String> + Sync),
        read_only: bool,
    ) -> Result<Self, Failure> {
        let var = |what: &str| format!("{}{what}", provider.prefix);
        let id = said(&var("CLIENT_ID"));
        let secret = said(&var("CLIENT_SECRET"));
        let (Some(id), true) = (id, secret.is_some() || !provider.has_secret) else {
            let and = if provider.has_secret {
                format!(" and {}", var("CLIENT_SECRET"))
            } else {
                String::new()
            };
            return Err(Failure::Fatal(format!(
                "Set {}{and} to an OAuth client of yours for {}. How to make one, which is free \
                 and done once: https://mux.yuvich.com/docs/commands.html#mux-login-and-mux-logout",
                var("CLIENT_ID"),
                provider.name
            )));
        };
        let cannot = |e: std::io::Error| {
            Failure::Fatal(format!("Cannot wait for the browser on this machine: {e}"))
        };
        let (before, port, after) = provider.back;
        let listener = TcpListener::bind(("127.0.0.1", port)).await;
        let listener = listener.map_err(cannot)?;
        let port = listener.local_addr().map_err(cannot)?.port();
        let back = format!("{before}{port}{after}");
        let (state, verifier) = (random()?, random()?);
        let challenge = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
        let mut page = Url::parse(&provider.authorize)
            .map_err(|_| Failure::Fatal("The sign-in page has no address.".into()))?;
        page.query_pairs_mut()
            .append_pair("client_id", &id)
            .append_pair("redirect_uri", &back)
            .append_pair("response_type", "code")
            .append_pair("scope", provider.scopes[usize::from(read_only)])
            .append_pair("state", &state)
            .append_pair("code_challenge", &URL_SAFE_NO_PAD.encode(challenge))
            .append_pair("code_challenge_method", "S256")
            .extend_pairs(provider.more);
        Ok(Self {
            client: web::client_with_redirects(
                &web::Options::default(),
                reqwest::redirect::Policy::none(),
            )?,
            provider,
            id,
            secret: secret.filter(|secret| !secret.is_empty()),
            listener,
            back,
            page,
            state,
            verifier,
        })
    }

    /// The page the owner of the drive has to open.
    pub fn page(&self) -> &str {
        self.page.as_str()
    }

    /// What the drive is called.
    pub fn name(&self) -> &'static str {
        self.provider.name
    }

    /// Waits for the owner to answer, and keeps what lets mux in. `pasted`
    /// gives the address the browser ended at, if someone types it: the
    /// way back for a browser on another machine.
    ///
    /// # Errors
    ///
    /// Returns a failure if the owner said no or did not answer, or if the
    /// drive gives nothing that lasts.
    pub async fn finish(self, pasted: impl Future<Output = Option<String>>) -> Result<(), Failure> {
        let book = Book::usual();
        let book = book.ok_or_else(|| Failure::Fatal("This user has no home folder.".into()))?;
        self.finish_in(&book, pasted, PATIENCE).await
    }

    async fn finish_in(
        self,
        book: &Book,
        pasted: impl Future<Output = Option<String>>,
        patience: Duration,
    ) -> Result<(), Failure> {
        // Found out before anyone is asked anything.
        book.read()?;
        let asking = async {
            tokio::select! {
                answer = self.browser_answers() => answer,
                Some(text) = pasted => self.read(&text).ok_or_else(|| Failure::Fatal(
                    "That is not the address the browser ended at. Run the command again, and \
                     copy all of it."
                        .into(),
                )),
            }
        };
        let answer = tokio::time::timeout(patience, asking).await;
        let answer = answer.map_err(|_| {
            Failure::Unreachable("Nobody answered in the browser. Run the command again.".into())
        })??;
        let code = match answer {
            Answer::Code(code) => code,
            Answer::No(why) => {
                return Err(Failure::Fatal(format!(
                    "{} did not let mux in: {why}.",
                    self.provider.name
                )));
            }
        };
        let refresh_token = self.give(&code).await?;
        let kept = Kept {
            client_id: self.id,
            client_secret: self.secret,
            refresh_token,
        };
        let scheme = self.provider.scheme.to_owned();
        book.change(|all| {
            all.insert(scheme, kept);
        })
    }

    /// Reads an address the browser was sent back to. `None` if it is not
    /// the answer to this sign-in.
    fn read(&self, address: &str) -> Option<Answer> {
        let url = Url::parse(address.trim()).ok()?;
        let said = |name: &str| {
            let mut pairs = url.query_pairs();
            pairs.find_map(|(key, value)| (key == name).then(|| value.into_owned()))
        };
        if said("state")? != self.state {
            return None;
        }
        if let Some(code) = said("code") {
            return Some(Answer::Code(code));
        }
        // A word of the drive's, kept short and to plain letters.
        let why = said("error")?;
        let plain = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
        Some(Answer::No(why.chars().filter(plain).take(60).collect()))
    }

    async fn browser_answers(&self) -> Result<Answer, Failure> {
        loop {
            let accepted = self.listener.accept().await;
            let (mut socket, _) = accepted.map_err(|e| {
                Failure::Fatal(format!("Cannot wait for the browser on this machine: {e}"))
            })?;
            // One that says nothing does not keep the others waiting long.
            let asked = tokio::time::timeout(Duration::from_secs(5), target(&mut socket)).await;
            let Ok(Some(target)) = asked else { continue };
            let answer = self.read(&format!("http://localhost{target}"));
            let (status, says) = match &answer {
                Some(Answer::Code(_)) => ("200 OK", "mux has what it needs. You can close this."),
                Some(Answer::No(_)) => ("200 OK", "mux was not let in. You can close this."),
                None => ("404 Not Found", "This is not the page mux waits for."),
            };
            let page = format!(
                "<!doctype html><meta charset=utf-8><title>mux</title>\
                 <p style=\"font:1rem system-ui;margin:4rem\">{says}</p>"
            );
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
                 Content-Length: {}\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}",
                page.len()
            );
            // The answer counts whether or not the browser shows this.
            let _ = socket.write_all(reply.as_bytes()).await;
            let _ = socket.shutdown().await;
            if let Some(answer) = answer {
                return Ok(answer);
            }
        }
    }

    /// Gives the code to the drive for a token that lasts.
    async fn give(&self, code: &str) -> Result<String, Failure> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", self.back.as_str()),
            ("client_id", self.id.as_str()),
            ("code_verifier", self.verifier.as_str()),
        ];
        form.extend(
            self.secret
                .as_deref()
                .map(|secret| ("client_secret", secret)),
        );
        let name = self.provider.name;
        let asked = self.client.post(&self.provider.token).form(&form).send();
        let answer = asked.await.map_err(|e| {
            Failure::Unreachable(format!("Cannot reach {name}: {}", e.without_url()))
        })?;
        let status = answer.status();
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            return Err(Failure::Unreachable(format!(
                "{name} answered {status}. Try again later."
            )));
        }
        if !status.is_success() {
            return Err(Failure::Fatal(format!(
                "{name} answered {status} to the sign-in. Check that {0}CLIENT_ID{1} are those of \
                 one client, and that it is one for a desktop program.",
                self.provider.prefix,
                if self.provider.has_secret {
                    " and its secret"
                } else {
                    ""
                }
            )));
        }
        let given: Option<Given> = answer.json().await.ok();
        let token = given.and_then(|given| given.refresh_token);
        token.filter(|token| !token.is_empty()).ok_or_else(|| {
            Failure::Fatal(format!(
                "{name} gave nothing that lasts. Run `mux logout {}` and sign in again.",
                self.provider.scheme
            ))
        })
    }
}

/// The address a browser asks for, from the first line of its request.
async fn target(socket: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut piece = [0; 1024];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = socket
            .read(&mut piece)
            .await
            .ok()
            .filter(|&read| read > 0)?;
        head.extend_from_slice(&piece[..read]);
        if head.len() > LONGEST {
            return None;
        }
    }
    let line = head.split(|&byte| byte == b'\r').next()?;
    let mut words = std::str::from_utf8(line).ok()?.split(' ');
    (words.next() == Some("GET")).then(|| words.next().map(str::to_owned))?
}

/// Signs out of the drive that places written `scheme` are in: takes the
/// permission back there, and forgets it here. Says whether there was one.
///
/// # Errors
///
/// Returns a failure if there is no such drive, or if what is kept here
/// cannot be changed. A drive that cannot be told is no failure if it is
/// forgotten here, and is said in what is returned.
pub async fn logout(scheme: &str) -> Result<SignedOut, Failure> {
    let book = Book::usual();
    let book = book.ok_or_else(|| Failure::Fatal("This user has no home folder.".into()))?;
    logout_of(&named(scheme)?, &book).await
}

/// What signing out did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedOut {
    /// Nobody was signed in.
    WasNot,
    /// Forgotten here, and taken back at the drive.
    Everywhere,
    /// Forgotten here. The drive was not told, or did not take it back.
    OnlyHere,
}

async fn logout_of(provider: &Provider, book: &Book) -> Result<SignedOut, Failure> {
    let Some(kept) = book.read()?.remove(provider.scheme) else {
        return Ok(SignedOut::WasNot);
    };
    let mut told = false;
    if let Some(revoke) = &provider.revoke {
        let client = web::client(&web::Options::default())?;
        let form = [("token", kept.refresh_token.as_str())];
        let asked = client.post(revoke).form(&form).send().await;
        told = asked.is_ok_and(|answer| answer.status().is_success());
    }
    book.change(|all| {
        all.remove(provider.scheme);
    })?;
    Ok(if told {
        SignedOut::Everywhere
    } else {
        SignedOut::OnlyHere
    })
}

#[cfg(test)]
mod tests;
