//! The whole of a sign-in, with a drive of the tests and a browser that is
//! a request to this machine.

use super::*;
use std::sync::{Arc, Mutex};

/// The requests that brought a form, each with what it asked for.
type Forms = Arc<Mutex<Vec<(String, String)>>>;

/// A drive that answers every request with `status` and `body`.
async fn drive(status: &'static str, body: &'static str) -> (Provider, Forms) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let forms = Forms::default();
    let kept = forms.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut text = Vec::new();
            loop {
                let mut piece = [0; 4096];
                let read = socket.read(&mut piece).await.unwrap();
                text.extend_from_slice(&piece[..read]);
                let all = String::from_utf8(text.clone()).unwrap();
                let Some((head, form)) = all.split_once("\r\n\r\n") else {
                    continue;
                };
                let lower = head.to_ascii_lowercase();
                let length = lower
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "));
                if form.len() == length.map_or(0, |length| length.parse().unwrap()) {
                    let asked = head.split(' ').nth(1).unwrap().to_owned();
                    kept.lock().unwrap().push((asked, form.to_owned()));
                    break;
                }
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let provider = Provider {
        token: format!("{host}/token"),
        revoke: Some(format!("{host}/revoke")),
        ..provider("gdrive").unwrap()
    };
    (provider, forms)
}

/// The drive written `scheme`, at the addresses of `other`, with whatever
/// port is free: another program of this machine may have the one it takes.
fn as_well(scheme: &str, other: &Provider) -> Provider {
    let provider = provider(scheme).unwrap();
    let (before, _, after) = provider.back;
    Provider {
        token: other.token.clone(),
        back: (before, 0, after),
        ..provider
    }
}

const GIVEN: &str =
    r#"{"access_token":"short","refresh_token":"lasting-secret","expires_in":3599}"#;

fn client(name: &str) -> Option<String> {
    match name {
        "MUX_GDRIVE_CLIENT_ID" => Some("a client".into()),
        "MUX_GDRIVE_CLIENT_SECRET" => Some("client-secret".into()),
        _ => None,
    }
}

fn book() -> (tempfile::TempDir, Book) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mux").join("logins.json");
    (tmp, Book(path))
}

fn of(page: &str, name: &str) -> String {
    let url = Url::parse(page).unwrap();
    let mut pairs = url.query_pairs();
    let found = pairs.find(|(key, _)| key == name);
    found
        .unwrap_or_else(|| panic!("no {name} in {page}"))
        .1
        .into_owned()
}

/// What a browser gets that is sent to `address`.
async fn browse(address: &str) -> String {
    let answer = web::client(&web::Options::default())
        .unwrap()
        .get(address)
        .send();
    answer.await.unwrap().text().await.unwrap()
}

#[tokio::test]
async fn a_sign_in_is_kept_for_this_user_alone_and_taken_back() {
    let (provider, forms) = drive("200 OK", GIVEN).await;
    let (_tmp, book) = book();
    let signing = SignIn::with(provider.clone(), &client, false)
        .await
        .unwrap();
    let page = signing.page().to_owned();
    assert_eq!(of(&page, "client_id"), "a client");
    assert_eq!(of(&page, "scope"), "https://www.googleapis.com/auth/drive");
    assert_eq!(of(&page, "access_type"), "offline");
    assert_eq!(of(&page, "code_challenge_method"), "S256");
    for secret in ["client-secret", signing.verifier.as_str()] {
        assert!(!page.contains(secret));
        assert!(!format!("{signing:?}").contains(secret));
    }
    let (back, state) = (of(&page, "redirect_uri"), of(&page, "state"));
    let browser = async {
        // What a browser asks for by itself, and what another page could
        // send, are not the answer.
        for other in ["/favicon.ico", "/?code=forged", "/?code=forged&state=guess"] {
            let said = browse(&format!("{back}{other}")).await;
            assert!(said.contains("not the page"), "{said}");
        }
        browse(&format!("{back}/?state={state}&code=a%2Fcode&scope=x")).await
    };
    let finishing = signing.finish_in(&book, std::future::pending(), PATIENCE);
    let (finished, said) = tokio::join!(finishing, browser);
    finished.unwrap();
    assert!(said.contains("You can close this"), "{said}");

    let asked = forms.lock().unwrap().remove(0);
    assert_eq!(asked.0, "/token");
    let form = format!("http://x/?{}", asked.1);
    assert_eq!(of(&form, "code"), "a/code");
    assert_eq!(of(&form, "client_secret"), "client-secret");
    assert_eq!(of(&form, "redirect_uri"), back);
    // The challenge on the page is the digest of what is shown only now.
    let shown = ring::digest::digest(&ring::digest::SHA256, of(&form, "code_verifier").as_bytes());
    assert_eq!(URL_SAFE_NO_PAD.encode(shown), of(&page, "code_challenge"));

    let kept = book.read().unwrap().remove("gdrive").unwrap();
    assert_eq!(kept.refresh_token, "lasting-secret");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&book.0).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(
        logout_of(&provider, &book).await.unwrap(),
        SignedOut::Everywhere
    );
    let asked = forms.lock().unwrap().remove(0);
    assert_eq!(asked, ("/revoke".into(), "token=lasting-secret".into()));
    assert!(book.read().unwrap().is_empty());
    assert_eq!(
        logout_of(&provider, &book).await.unwrap(),
        SignedOut::WasNot
    );
}

#[tokio::test]
async fn a_browser_elsewhere_is_answered_by_pasting_where_it_ended() {
    let (provider, _) = drive("200 OK", GIVEN).await;
    let (_tmp, book) = book();
    let signing = SignIn::with(provider.clone(), &client, true).await.unwrap();
    let scope = of(signing.page(), "scope");
    assert_eq!(scope, "https://www.googleapis.com/auth/drive.readonly");
    let (back, state) = (of(signing.page(), "redirect_uri"), signing.state.clone());
    let pasted = format!(" {back}/?state={state}&code=x\n");
    let done = signing.finish_in(&book, std::future::ready(Some(pasted)), PATIENCE);
    done.await.unwrap();
    assert!(book.read().unwrap().contains_key("gdrive"));

    let signing = SignIn::with(provider, &client, false).await.unwrap();
    let wrong = std::future::ready(Some(format!("{back}/?state={state}&code=x")));
    let refused = signing.finish_in(&book, wrong, PATIENCE).await.unwrap_err();
    assert!(refused.to_string().contains("not the address"), "{refused}");
}

#[tokio::test]
async fn a_no_and_an_answer_that_does_not_last_keep_nothing() {
    let failing = async |status, body, back: &str| {
        let (provider, _) = drive(status, body).await;
        let (_tmp, book) = book();
        let signing = SignIn::with(provider, &client, false).await.unwrap();
        let pasted = format!("http://127.0.0.1:1/?state={}&{back}", signing.state);
        let done = signing.finish_in(&book, std::future::ready(Some(pasted)), PATIENCE);
        let why = done.await.unwrap_err();
        assert!(!book.0.exists());
        for secret in ["client-secret", "private"] {
            assert!(!why.to_string().contains(secret), "{why}");
        }
        why
    };
    let no = failing("200 OK", GIVEN, "error=access_denied%3Cb%3E").await;
    assert_eq!(
        no.to_string(),
        "Google Drive did not let mux in: access_deniedb."
    );
    let short = failing("200 OK", r#"{"access_token":"private"}"#, "code=x").await;
    assert!(short.to_string().contains("nothing that lasts"), "{short}");
    let odd = failing("200 OK", "private", "code=x").await;
    assert!(matches!(odd, Failure::Fatal(_)), "{odd}");
    let wrong = failing("401 Unauthorized", "private", "code=x").await;
    assert!(
        wrong.to_string().contains("MUX_GDRIVE_CLIENT_ID"),
        "{wrong}"
    );
    let later = failing("503 Service Unavailable", "private", "code=x").await;
    assert!(matches!(later, Failure::Unreachable(_)), "{later}");
}

#[tokio::test]
async fn nobody_is_waited_for_for_ever_and_a_client_has_to_be_named() {
    let (provider, _) = drive("200 OK", GIVEN).await;
    let (_tmp, book) = book();
    let signing = SignIn::with(provider.clone(), &client, false)
        .await
        .unwrap();
    let soon = Duration::from_millis(50);
    let late = signing.finish_in(&book, std::future::pending(), soon).await;
    assert!(matches!(late, Err(Failure::Unreachable(_))), "{late:?}");
    let half = |name: &str| client(name).filter(|_| name.ends_with("ID"));
    let refused = SignIn::with(provider, &half, false).await.unwrap_err();
    assert!(
        refused.to_string().contains("MUX_GDRIVE_CLIENT_SECRET"),
        "{refused}"
    );
    assert!(named("s3").is_err());
    assert_eq!(named("gdrive://").unwrap().scheme, "gdrive");
}

/// Dropbox and OneDrive let in a program that has no secret, and each has
/// its own idea of the address the browser comes back to.
#[tokio::test]
async fn a_drive_that_wants_no_secret_is_not_sent_one() {
    let (other, forms) = drive("200 OK", GIVEN).await;
    let (_tmp, book) = book();
    for (scheme, end, extra) in [
        ("dropbox", "/", Some("token_access_type")),
        ("onedrive", "", None),
    ] {
        let id = |name: &str| name.ends_with("_CLIENT_ID").then(|| "an app".to_owned());
        let signing = SignIn::with(as_well(scheme, &other), &id, false).await;
        let signing = signing.unwrap();
        let page = signing.page().to_owned();
        let (back, state) = (of(&page, "redirect_uri"), of(&page, "state"));
        let port = back.strip_prefix("http://localhost:").unwrap();
        let port = port.strip_suffix(end).unwrap();
        assert!(port.parse::<u16>().is_ok(), "{back}");
        if let Some(extra) = extra {
            assert_eq!(of(&page, extra), "offline");
        } else {
            assert!(of(&page, "scope").contains("offline_access"));
        }
        let finishing = signing.finish_in(&book, std::future::pending(), PATIENCE);
        let address = format!("http://127.0.0.1:{port}/?code=x&state={state}");
        let (finished, said) = tokio::join!(finishing, browse(&address));
        finished.unwrap();
        assert!(said.contains("You can close this"), "{said}");
        let form = forms.lock().unwrap().remove(0).1;
        assert!(!form.contains("client_secret"), "{form}");
        assert_eq!(of(&format!("http://x/?{form}"), "redirect_uri"), back);
    }
    // Dropbox knows only the address it was told of.
    let fixed = ("http://localhost:", 53682, "/");
    assert_eq!(provider("dropbox").unwrap().back, fixed);
    // Each is kept beside the other, and neither can be told to forget.
    assert_eq!(book.read().unwrap().len(), 2);
    let out = logout_of(&provider("dropbox").unwrap(), &book).await;
    assert_eq!(out.unwrap(), SignedOut::OnlyHere);
    assert!(book.read().unwrap().contains_key("onedrive"));

    // A token that was given in the place of the one that is kept.
    book.renew("onedrive", "another", "wrong");
    book.renew("dropbox", "lasting-secret", "wrong");
    let kept = || book.read().unwrap().remove("onedrive").unwrap();
    assert_eq!(kept().refresh_token, "lasting-secret");
    book.renew("onedrive", "lasting-secret", "newer");
    assert_eq!(kept().refresh_token, "newer");
    assert_eq!(book.read().unwrap().len(), 1);
}

#[test]
fn every_drive_that_can_be_signed_in_to_is_a_place() {
    for scheme in DRIVES {
        assert_eq!(provider(scheme).unwrap().scheme, scheme);
        assert!(crate::PROTOCOLS.iter().any(|place| place.scheme == scheme));
    }
}

#[test]
fn a_file_that_is_not_one_of_sign_ins_is_left_as_it_is() {
    let (_tmp, book) = book();
    std::fs::create_dir_all(book.0.parent().unwrap()).unwrap();
    std::fs::write(&book.0, "secret nonsense").unwrap();
    let refused = book.change(BTreeMap::clear).unwrap_err().to_string();
    assert!(
        refused.contains("logins.json") && !refused.contains("nonsense"),
        "{refused}"
    );
    assert_eq!(std::fs::read(&book.0).unwrap(), b"secret nonsense");
}
