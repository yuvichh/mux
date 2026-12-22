//! Who this machine is to a registry, as `docker login` left it.
//!
//! Docker, Podman and their kin keep logins in one form of file: a name and
//! a password for each registry, or the name of a program that keeps them.
//! A machine where one of those can pull needs nothing more.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// What a registry can be shown.
#[derive(PartialEq, Eq)]
pub(super) enum Login {
    /// A name and a password, as a request carries them.
    Basic(String),
    /// A token that other tokens are given for.
    Identity(String),
}

/// How Docker's own registry is named in a file of logins.
const DOCKER_KEY: &str = "https://index.docker.io/v1/";

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct File {
    auths: HashMap<String, Auth>,
    creds_store: Option<String>,
    cred_helpers: HashMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Auth {
    auth: Option<String>,
    identitytoken: Option<String>,
}

/// What a program that keeps logins answers.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Kept {
    username: String,
    secret: String,
}

/// The host a file of logins names, which may be written as an address.
fn host(key: &str) -> &str {
    let bare = key.split_once("://").map_or(key, |(_, rest)| rest);
    match bare.split('/').next().unwrap_or(bare) {
        "index.docker.io" | "registry-1.docker.io" => "docker.io",
        host => host,
    }
}

impl File {
    /// The program that keeps the login for `registry`, if one does.
    fn helper(&self, registry: &str) -> Option<&str> {
        let own = self.cred_helpers.iter();
        let own = own.filter(|(key, _)| host(key) == registry);
        own.map(|(_, helper)| helper)
            .next()
            .or(self.creds_store.as_ref())
            .map(String::as_str)
            // It is a part of the name of a program to run.
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
    }

    fn login(&self, registry: &str) -> Option<Login> {
        let kept = self
            .helper(registry)
            .and_then(|helper| ask_helper(helper, registry));
        kept.or_else(|| {
            let named = self.auths.iter().filter(|(key, _)| host(key) == registry);
            named.map(|(_, auth)| auth).find_map(Auth::login)
        })
    }
}

impl Auth {
    fn login(&self) -> Option<Login> {
        let given = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
        if let Some(token) = given(&self.identitytoken) {
            return Some(Login::Identity(token));
        }
        // Read only to see that it is what it should be.
        let auth = given(&self.auth)?;
        let read = STANDARD.decode(auth.trim()).ok()?;
        read.contains(&b':').then_some(Login::Basic(auth))
    }
}

/// Asks the program that keeps logins for the one for `registry`. `None`
/// if it has none or is not there: the registry may need none either.
fn ask_helper(helper: &str, registry: &str) -> Option<Login> {
    let key = if registry == "docker.io" {
        DOCKER_KEY
    } else {
        registry
    };
    let mut asked = Command::new(format!("docker-credential-{helper}"))
        .arg("get")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Taken, so that it is closed once it is written.
    let written = asked.stdin.take()?.write_all(key.as_bytes());
    let answer = asked.wait_with_output().ok()?;
    if written.is_err() || !answer.status.success() {
        return None;
    }
    let kept: Kept = serde_json::from_slice(&answer.stdout).ok()?;
    if kept.secret.is_empty() {
        return None;
    }
    Some(if kept.username == "<token>" {
        Login::Identity(kept.secret)
    } else {
        Login::Basic(STANDARD.encode(format!("{}:{}", kept.username, kept.secret)))
    })
}

/// The files logins may be in, those that are named before the usual ones.
fn files() -> Vec<PathBuf> {
    let named = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let docker = named("DOCKER_CONFIG").or_else(|| Some(std::env::home_dir()?.join(".docker")));
    [
        named("REGISTRY_AUTH_FILE"),
        docker.map(|folder| folder.join("config.json")),
        named("XDG_RUNTIME_DIR").map(|folder| folder.join("containers").join("auth.json")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The login this machine has for `registry`, if it has one. It may ask a
/// program, and so is called where a thread may wait.
pub(super) fn find(registry: &str) -> Option<Login> {
    files().into_iter().find_map(|path| {
        let text = std::fs::read(path).ok()?;
        serde_json::from_slice::<File>(&text).ok()?.login(registry)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(file: &str, registry: &str) -> Option<Login> {
        serde_json::from_str::<File>(file).unwrap().login(registry)
    }

    #[test]
    fn a_registry_is_found_however_its_login_is_written() {
        let basic = STANDARD.encode("me:secret");
        let file = format!(
            r#"{{"auths":{{"https://index.docker.io/v1/":{{"auth":"{basic}"}},
                "ghcr.io":{{"auth":"{basic}"}},"https://quay.io":{{"auth":"{basic}"}},
                "az.io":{{"auth":"{basic}","identitytoken":"refresh"}},
                "empty.io":{{}},"odd.io":{{"auth":"%%"}}}}}}"#
        );
        for registry in ["docker.io", "ghcr.io", "quay.io"] {
            assert!(
                login(&file, registry) == Some(Login::Basic(basic.clone())),
                "{registry}"
            );
        }
        assert!(login(&file, "az.io") == Some(Login::Identity("refresh".into())));
        for registry in ["empty.io", "odd.io", "io", "hcr.io", "ghcr.io.example"] {
            assert!(login(&file, registry).is_none(), "{registry}");
        }
        assert!(login("{}", "ghcr.io").is_none());
    }

    #[test]
    fn a_helper_is_for_one_registry_or_for_all_and_never_a_path() {
        let read = |text: &str| serde_json::from_str::<File>(text).unwrap();
        let both = read(r#"{"credsStore":"desktop","credHelpers":{"ghcr.io":"gh"}}"#);
        assert_eq!(both.helper("ghcr.io"), Some("gh"));
        assert_eq!(both.helper("quay.io"), Some("desktop"));
        for odd in ["../../bin/sh", "a b", ""] {
            let file = File {
                creds_store: Some(odd.into()),
                ..File::default()
            };
            assert_eq!(file.helper("ghcr.io"), None, "{odd}");
        }
    }
}
