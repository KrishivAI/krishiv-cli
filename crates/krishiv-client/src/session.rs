// SPDX-License-Identifier: Apache-2.0
//! A signed-in connection to one platform, for the commands other crates build on this one.

use serde_json::Value;

use crate::api::{ApiError, PlatformError, clean, client_for, json_ok};
use crate::http::{BaseUrl, Client, HttpError, Response};
use crate::token_store::{StoreEnv, StoredToken};

/// A failure to reach the platform, to sign in to it, or the error it answered with.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct Error(#[from] PlatformError);

impl Error {
    /// The process exit code, as the README lists them.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        self.0.exit_code()
    }

    /// The `--json` form: `{"error": {"code", "class", "sqlstate", "message", "hint", "request_id"}}`, and `details`
    /// when the platform sent some.
    #[must_use]
    pub fn to_json(&self) -> Value {
        self.0.to_json()
    }

    /// The platform's error class, e.g. `KRISHIV_AUTHORIZATION_PENDING`, when it answered with one.
    #[must_use]
    pub fn class(&self) -> Option<&str> {
        self.api()?.class.as_deref()
    }

    /// What the platform says beside the message, as it sent it: pass each text through [`printable`] before
    /// it goes to a terminal.
    #[must_use]
    pub fn details(&self) -> Option<&Value> {
        self.api()?.details.as_ref()
    }

    /// A connection to `host` that broke; what a test's platform gives. Not part of the crate's API.
    #[doc(hidden)]
    #[must_use]
    pub fn broken(host: &str, source: std::io::Error) -> Self {
        Self(HttpError::Io(host.to_owned(), source).into())
    }

    fn api(&self) -> Option<&ApiError> {
        match &self.0 {
            PlatformError::Api(e) => Some(e),
            _ => None,
        }
    }
}

/// What a request carries.
#[derive(Debug, Clone, Copy)]
pub enum Body<'a> {
    /// Nothing.
    Empty,
    /// A JSON document.
    Json(&'a Value),
    /// Bytes of this media type.
    Bytes(&'a str, &'a [u8]),
}

/// The platform's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer(Response);

impl Answer {
    /// An answer with this status and body; what a test's platform gives.
    #[must_use]
    pub fn new(status: u16, body: Vec<u8>) -> Self {
        Self(Response {
            status,
            headers: Vec::new(),
            body,
        })
    }

    /// The HTTP status.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.0.status
    }

    /// Nothing for a 2xx answer, whatever its body.
    ///
    /// # Errors
    ///
    /// The platform's own error for any other status.
    pub fn ok(&self) -> Result<(), Error> {
        if (200..300).contains(&self.0.status) {
            return Ok(());
        }
        Err(PlatformError::Api(Box::new(ApiError::from_response(&self.0))).into())
    }

    /// The JSON body of a 2xx answer.
    ///
    /// # Errors
    ///
    /// The platform's own error for any other status, or a body that is not JSON.
    pub fn json(&self) -> Result<Value, Error> {
        Ok(json_ok(&self.0)?)
    }
}

/// A platform and the token it issued. The token is only ever sent to that platform.
pub struct Session {
    client: Client,
    token: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("platform", &self.client.base().to_url())
            .finish_non_exhaustive()
    }
}

impl Session {
    /// The session of whoever is signed in to the platform at the address `platform`: `KRISHIV_TOKEN` when it
    /// is set, else the profile `KRISHIV_PROFILE` names, else the profile signed in there.
    ///
    /// # Errors
    ///
    /// Nobody is signed in there, or the environment names a token or a profile of another platform.
    pub fn open(platform: &str) -> Result<Self, Error> {
        let profile = std::env::var("KRISHIV_PROFILE")
            .ok()
            .filter(|p| !p.is_empty());
        Ok(open(
            platform,
            &StoreEnv::from_process(),
            profile.as_deref(),
        )?)
    }

    /// Sends `method path` (from the API root, e.g. `/api/v1/me`).
    ///
    /// # Errors
    ///
    /// The platform could not be reached, or refused the token. Every other answer is returned.
    pub fn send(&self, method: &str, path: &str, body: Body<'_>) -> Result<Answer, Error> {
        let json;
        let body = match body {
            Body::Empty => None,
            Body::Json(doc) => {
                json = doc.to_string();
                Some(("application/json", json.as_bytes()))
            }
            Body::Bytes(media_type, bytes) => Some((media_type, bytes)),
        };
        let resp = self
            .client
            .send_body(method, path, Some(&self.token), body)
            .map_err(PlatformError::from)?;
        if resp.status == 401 {
            let url = self.client.base().to_url();
            let why = ApiError::from_response(&resp).message;
            return Err(PlatformError::Auth(format!(
                "{url} refused the token ({why}); run `krishiv login {url}`"
            ))
            .into());
        }
        Ok(Answer(resp))
    }
}

/// `text` from the platform without the characters that could drive a terminal or reorder a line.
#[must_use]
pub fn printable(text: &str) -> String {
    clean(text)
}

fn open(platform: &str, env: &StoreEnv, profile: Option<&str>) -> Result<Session, PlatformError> {
    let client = client_for(platform)?;
    let url = client.base().to_url();
    // A project file names the platform, and a project may come from anywhere: a token goes only to the
    // platform that issued it.
    let issued_here = |stored: &StoredToken| {
        BaseUrl::parse(&stored.host).is_ok_and(|host| host.is_same(client.base()))
    };
    if env.token.is_some() || profile.is_some() {
        let name = profile.unwrap_or("default");
        let stored = env.load(name)?.map(|(stored, _)| stored);
        let what = if env.token.is_some() {
            "KRISHIV_TOKEN".to_owned()
        } else {
            format!("profile `{name}` (KRISHIV_PROFILE)")
        };
        return match stored {
            None => Err(PlatformError::Auth(format!(
                "not signed in (profile `{name}`); run `krishiv login {url} --profile {name}`"
            ))),
            Some(stored) if issued_here(&stored) => Ok(Session {
                client,
                token: stored.token,
            }),
            Some(stored) => Err(PlatformError::Usage(format!(
                "{what} is for {}, not for {url}",
                stored.host
            ))),
        };
    }
    let mut here = env.profiles()?;
    here.retain(|_, stored| issued_here(stored));
    let only = if here.len() == 1 {
        here.pop_first().map(|(_, stored)| stored)
    } else {
        here.remove("default")
    };
    match only {
        Some(stored) => Ok(Session {
            client,
            token: stored.token,
        }),
        None if here.is_empty() => Err(PlatformError::Auth(format!(
            "not signed in to {url}; run `krishiv login {url}`"
        ))),
        None => Err(PlatformError::Usage(format!(
            "several profiles are signed in to {url} ({}); set KRISHIV_PROFILE to one of them",
            here.into_keys().collect::<Vec<_>>().join(", ")
        ))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Answer, Body, open};
    use crate::api::PlatformError;
    use crate::fake::{Fake, Reply};
    use crate::token_store::{StoreEnv, StoredToken};

    fn env(dir: &std::path::Path, profiles: &[(&str, &str)]) -> StoreEnv {
        let env = StoreEnv {
            credentials: Some(dir.join("credentials.json")),
            ..StoreEnv::default()
        };
        for (name, host) in profiles {
            let token = StoredToken {
                host: (*host).to_owned(),
                token: format!("kcli_{name}"),
                expires_at: None,
            };
            env.save(name, token).unwrap();
        }
        env
    }

    /// The token `open` picks for `platform`, or its exit code and message.
    fn pick(
        platform: &str,
        env: &StoreEnv,
        profile: Option<&str>,
    ) -> Result<String, (i32, String)> {
        open(platform, env, profile)
            .map(|s| s.token)
            .map_err(|e: PlatformError| (e.exit_code(), e.to_string()))
    }

    #[test]
    fn the_profile_signed_in_to_the_platform_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(
            dir.path(),
            &[
                ("default", "https://a.example.com"),
                ("b", "https://B.example.com:443/"),
                ("c1", "https://c.example.com"),
                ("c2", "https://c.example.com"),
            ],
        );
        let pick = |platform, profile| pick(platform, &env, profile);
        assert_eq!(
            pick("https://a.example.com/", None).unwrap(),
            "kcli_default"
        );
        assert_eq!(pick("https://b.example.com", None).unwrap(), "kcli_b");
        assert_eq!(
            pick("https://c.example.com", None).unwrap_err(),
            (
                2,
                "several profiles are signed in to https://c.example.com (c1, c2); \
                 set KRISHIV_PROFILE to one of them"
                    .to_owned()
            )
        );
        assert_eq!(
            pick("https://c.example.com", Some("c2")).unwrap(),
            "kcli_c2"
        );
    }

    #[test]
    fn a_token_never_goes_to_another_platform() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = env(dir.path(), &[("default", "https://a.example.com")]);
        for other in [
            "https://evil.example.com",
            "https://a.example.com:8443",
            "https://a.example.com/other",
            "https://a.example.com.evil.example",
        ] {
            assert_eq!(pick(other, &env, None).unwrap_err().0, 4, "{other}");
            assert_eq!(pick(other, &env, Some("default")).unwrap_err().0, 2);
        }
        assert_eq!(
            pick("https://a.example.com", &env, Some("no"))
                .unwrap_err()
                .0,
            4
        );

        env.token = Some("kcli_env".to_owned());
        env.host = Some("https://ci.example.com".to_owned());
        assert_eq!(
            pick("https://ci.example.com", &env, None).unwrap(),
            "kcli_env"
        );
        let (code, message) = pick("https://a.example.com", &env, None).unwrap_err();
        assert_eq!(code, 2);
        assert_eq!(
            message,
            "KRISHIV_TOKEN is for https://ci.example.com, not for https://a.example.com"
        );
    }

    #[test]
    fn requests_carry_the_token_and_the_body() {
        let error = json!({"error": {"code": "conflict", "message": "moved"}});
        let fake = Fake::start(vec![
            Reply::empty(201),
            Reply::json(200, &json!({"id": "x"})),
            Reply::json(409, &error),
            Reply::json(401, &json!({"error": {"message": "expired"}})),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path(), &[("default", &fake.url())]);
        let session = open(&fake.url(), &env, None).unwrap();
        assert!(!format!("{session:?}").contains("kcli_"));

        let put = session.send("PUT", "/b", Body::Bytes("application/x-tar", b"tar"));
        put.unwrap().ok().unwrap();
        let post = session.send("POST", "/p", Body::Json(&json!({"a": 1})));
        assert_eq!(post.unwrap().json().unwrap()["id"], "x");
        let conflict = session.send("GET", "/c", Body::Empty).unwrap();
        assert_eq!(conflict.ok().unwrap_err().exit_code(), 6);
        assert_eq!(
            conflict.json().unwrap_err().to_json()["error"]["message"],
            "moved"
        );
        let refused = session.send("GET", "/d", Body::Empty).unwrap_err();
        assert_eq!(refused.exit_code(), 4);
        assert!(refused.to_string().contains("run `krishiv login http://"));

        let seen = fake.requests();
        assert!(
            seen.iter()
                .all(|r| r.bearer.as_deref() == Some("kcli_default"))
        );
        let sent: Vec<_> = seen.iter().map(|r| (r.line(), r.body.as_str())).collect();
        assert_eq!(sent[0], ("PUT /b".to_owned(), "tar"));
        assert_eq!(sent[1], ("POST /p".to_owned(), "{\"a\":1}"));
    }

    #[test]
    fn an_answer_that_is_not_json_is_an_error() {
        let answer = Answer::new(200, b"<html>".to_vec());
        assert!(answer.ok().is_ok());
        assert_eq!(answer.json().unwrap_err().exit_code(), 1);
    }
}
