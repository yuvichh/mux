//! What a drive is shown with every request: a token that is good for an
//! hour, and what a new one is given for.

use crate::patient::seconds;
use model::place::{Arrived, Failure};
use model::retry::{self, Met, Trouble};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use web::{Sender, Unsent};

/// Which drive a token is for, and what to say when it is not taken.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Service {
    pub(crate) name: &'static str,
    /// What places in it are written with.
    pub(crate) scheme: &'static str,
    /// What its variables in the environment begin with.
    pub(crate) prefix: &'static str,
    pub(crate) token: &'static str,
    pub(crate) refused: &'static str,
    /// Told of a token that lasts that was given in the place of another:
    /// the scheme, the old one and the new.
    pub(crate) renewed: fn(&str, &str, &str),
}

pub(crate) struct Credentials {
    token: Token,
    /// Sends what carries a file.
    pub(crate) sender: Sender,
}

enum Token {
    /// A token that is good now.
    Access(String),
    Refresh(Box<Refresh>),
}

/// What a new token is given for, for as long as its owner lets it.
pub(crate) struct Refresh {
    service: Service,
    token: Mutex<String>,
    id: String,
    /// None for a client that has none, as a program on a desktop.
    secret: Option<String>,
    cached: Mutex<Option<(Instant, String)>>,
}

#[derive(Deserialize)]
struct Given {
    #[serde(rename = "access_token")]
    access: String,
    expires_in: u64,
    /// Some drives give another each time, and want that one next.
    #[serde(rename = "refresh_token")]
    lasting: Option<String>,
}

impl Credentials {
    /// What `said` has for `service`: a token that lasts with its client,
    /// or one that is good now.
    pub(crate) fn of(
        service: Service,
        said: &crate::reach::Said<'_>,
        needs_secret: bool,
    ) -> Result<Self, Failure> {
        let var = |what: &str| said(&format!("{}{what}", service.prefix));
        let secret = var("CLIENT_SECRET");
        let token = match (var("REFRESH_TOKEN"), var("CLIENT_ID")) {
            (Some(token), Some(id)) if secret.is_some() || !needs_secret => {
                Token::Refresh(Box::new(Refresh {
                    service,
                    token: Mutex::new(token),
                    id,
                    secret,
                    cached: Mutex::default(),
                }))
            }
            _ => var("ACCESS_TOKEN").map(Token::Access).ok_or_else(|| {
                Failure::Fatal(format!(
                    "{}:// needs to be let into the drive. {}",
                    service.scheme, service.refused
                ))
            })?,
        };
        let sender = Sender::new()?;
        Ok(Self { token, sender })
    }

    async fn token(&self, client: &Client) -> Result<String, Failure> {
        match &self.token {
            Token::Access(token) => Ok(token.clone()),
            Token::Refresh(refresh) => refresh.token(client).await,
        }
    }

    /// Sends `request`, showing the token. If it carries something, `sent`
    /// counts that as it leaves.
    pub(crate) async fn send(
        &self,
        client: &Client,
        request: RequestBuilder,
        sent: Option<&Arc<Arrived>>,
        name: &str,
    ) -> Result<Response, Failure> {
        let mut request = request.bearer_auth(self.token(client).await?);
        let mut tried = 0;
        loop {
            let again = request.try_clone();
            let answer = if sent.is_some() {
                self.sender.send(request, sent).await
            } else {
                let answer = request.send().await;
                answer.map_err(|e| Unsent::Failed(e.without_url()))
            };
            let answer = answer.map_err(|e| {
                Failure::Unreachable(format!(
                    "{name} request failed. Run the command again to resume. {e}"
                ))
            })?;
            let (Some(again), Some(wait)) = (again, asks_to_wait(&answer, tried)) else {
                return Ok(answer);
            };
            tokio::time::sleep(wait).await;
            (request, tried) = (again, tried + 1);
        }
    }
}

impl Refresh {
    async fn token(&self, client: &Client) -> Result<String, Failure> {
        let service = &self.service;
        let mut cached = self.cached.lock().await;
        if let Some((until, value)) = cached.as_ref()
            && Instant::now() < *until
        {
            return Ok(value.clone());
        }
        let mut lasting = self.token.lock().await;
        let mut form = vec![
            ("refresh_token", lasting.as_str()),
            ("client_id", &self.id),
            ("grant_type", "refresh_token"),
        ];
        let secret = self.secret.as_deref();
        form.extend(secret.map(|secret| ("client_secret", secret)));
        let response = client.post(service.token).form(&form).send().await;
        let response = response.map_err(|e| {
            Failure::Unreachable(format!(
                "Cannot reach {}: {}",
                service.name,
                e.without_url()
            ))
        })?;
        let status = response.status();
        if status.is_server_error() {
            return Err(Failure::Unreachable(format!(
                "{} answered {status} to a request for a new token.",
                service.name
            )));
        }
        let given: Option<Given> = if status.is_success() {
            response.json().await.ok()
        } else {
            None
        };
        let given = given.ok_or_else(|| {
            Failure::Fatal(format!(
                "{} token renewal failed. {}",
                service.name, service.refused
            ))
        })?;
        if let Some(newer) = given.lasting.filter(|newer| *newer != *lasting) {
            (service.renewed)(service.scheme, &lasting, &newer);
            *lasting = newer;
        }
        let ttl = Duration::from_secs(given.expires_in.clamp(60, 3600) - 60);
        *cached = Some((Instant::now() + ttl, given.access.clone()));
        Ok(given.access)
    }
}

/// How long to wait before a drive is asked again that is asked too much,
/// when it was asked again `tried` times already. A drive that only says
/// that it is not there now may have done what it was asked to, and not
/// everything that is asked of a drive can be done twice.
fn asks_to_wait(answer: &Response, tried: u32) -> Option<Duration> {
    let said = seconds(answer.headers());
    let is_busy = match answer.status() {
        StatusCode::TOO_MANY_REQUESTS => true,
        StatusCode::SERVICE_UNAVAILABLE => said.is_some(),
        _ => false,
    };
    let met = Met {
        trouble: Trouble::Busy,
        reads: false,
        reached: true,
        tried,
    };
    let wait = retry::again(met, said).filter(|_| is_busy);
    wait.map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::drives::{Reply, Request, World, serve};

    fn answer(world: &mut World, request: &Request, _host: &str) -> Reply {
        assert_eq!(request.path, "/token");
        let form = String::from_utf8(request.body.clone()).unwrap();
        assert!(form.contains("client_id=me&grant_type=refresh_token"));
        assert!(!form.contains("secret"), "{form}");
        // Each token is good once, and brings the next.
        let nth = world.asked.len();
        if !form.contains(&format!("refresh_token=lasting-{nth}&")) {
            return Reply::plain(400, "private");
        }
        let given = serde_json::json!({
            "access_token": format!("short-{nth}"), "expires_in": 0,
            "refresh_token": format!("lasting-{}", nth + 1),
        });
        Reply::json(200, &given)
    }

    /// A drive that gives another token that lasts each time is asked with
    /// the newest, and whoever keeps the first is told.
    #[tokio::test]
    async fn a_token_that_is_replaced_is_not_used_again() {
        static TOLD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let (host, world) = serve(answer).await;
        let service = Service {
            name: "Drive",
            scheme: "drive",
            prefix: "X_",
            token: Box::leak(format!("{host}/token").into_boxed_str()),
            refused: "Sign in.",
            renewed: |scheme, old, new| {
                let line = format!("{scheme} {old} {new}");
                TOLD.lock().unwrap().push(line);
            },
        };
        let said = |name: &str| match name {
            "X_REFRESH_TOKEN" => Some("lasting-1".to_owned()),
            "X_CLIENT_ID" => Some("me".to_owned()),
            _ => None,
        };
        // One that has to have a secret is not asked without it.
        assert!(Credentials::of(service, &said, true).is_err());
        let credentials = Credentials::of(service, &said, false).unwrap();
        let client = web::client(&web::Options::default()).unwrap();
        for nth in 1..=3 {
            let token = credentials.token(&client).await.unwrap();
            assert_eq!(token, format!("short-{nth}"));
        }
        let told = ["1 lasting-2", "2 lasting-3", "3 lasting-4"];
        let told = told.map(|line| format!("drive lasting-{line}"));
        assert_eq!(*TOLD.lock().unwrap(), told);

        world.lock().unwrap().asked.clear();
        let refused = credentials.token(&client).await.unwrap_err().to_string();
        assert!(refused.contains("Sign in."), "{refused}");
        assert!(!refused.contains("private") && !refused.contains("lasting"));
        assert_eq!(world.lock().unwrap().asked, ["POST /token"]);
    }
}
