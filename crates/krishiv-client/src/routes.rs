// SPDX-License-Identifier: Apache-2.0
//! A signed-in connection to the platform, for the commands that read and change objects by their routes.

use std::io::Write;
use std::time::Duration;

use serde_json::Value;

use crate::api::{self, PlatformError, client_for, profile_name};
use crate::http::Client;
use crate::sql::{answer, idempotency_key, read, segment, workspace_id};
use crate::token_store::StoreEnv;

/// The most pages of one list the client reads.
pub(crate) const MAX_PAGES: usize = 100;

/// A platform and the token to use on it.
pub(crate) struct Routes {
    client: Client,
    token: String,
}

impl Routes {
    /// The stored sign-in of `profile`.
    pub(crate) fn open(profile: Option<&str>, env: &StoreEnv) -> Result<Self, PlatformError> {
        let profile = profile_name(profile);
        let (stored, _) = env.load(&profile)?.ok_or_else(|| {
            PlatformError::Auth(format!(
                "not signed in (profile `{profile}`); run `krishiv login https://<host>`"
            ))
        })?;
        Ok(Self {
            client: client_for(&stored.host)?,
            token: stored.token,
        })
    }

    /// The signed-in person's id.
    pub(crate) fn me(&self) -> Result<String, PlatformError> {
        Ok(api::get_me(&self.client, &self.token)?.id)
    }

    /// The id of the workspace `name` (an id is returned as it is).
    pub(crate) fn workspace(&self, name: &str) -> Result<String, PlatformError> {
        workspace_id(&self.client, &self.token, name, &mut pause)
    }

    /// `GET path`, retried while the platform is busy.
    pub(crate) fn get(&self, path: &str) -> Result<Value, PlatformError> {
        read(&self.client, path, &self.token, &mut pause)
    }

    /// Every item of the list at `path`.
    pub(crate) fn list(&self, path: &str) -> Result<Vec<Value>, PlatformError> {
        let mut all = Vec::new();
        let mut next: Option<String> = None;
        let join = if path.contains('?') { '&' } else { '?' };
        for _ in 0..MAX_PAGES {
            let url = match &next {
                None => format!("{path}{join}page_size=1000"),
                Some(t) => format!("{path}{join}page_size=1000&page_token={}", segment(t)),
            };
            let mut page = self.get(&url)?;
            next = page
                .get("next_page_token")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
            match page.get_mut("items").map(Value::take) {
                Some(Value::Array(items)) => all.extend(items),
                _ => return Err(api::missing(&url, "items")),
            }
            if next.is_none() {
                return Ok(all);
            }
        }
        Err(PlatformError::Other(format!(
            "`{path}` has more than {MAX_PAGES} pages"
        )))
    }

    /// `POST path` with `body`, once per call of this method (`Idempotency-Key`).
    pub(crate) fn post(&self, path: &str, body: Option<&Value>) -> Result<Value, PlatformError> {
        self.post_with(path, body, &[])
    }

    /// `POST path` with `body`, refused when the object is no longer at `version` (`If-Match`).
    pub(crate) fn post_if(
        &self,
        path: &str,
        body: &Value,
        version: u64,
    ) -> Result<Value, PlatformError> {
        self.post_with(path, Some(body), &[("If-Match", &format!("\"{version}\""))])
    }

    fn post_with(
        &self,
        path: &str,
        body: Option<&Value>,
        headers: &[(&str, &str)],
    ) -> Result<Value, PlatformError> {
        let bytes = body.map(|b| b.to_string().into_bytes());
        let key = idempotency_key();
        let mut all = vec![("Idempotency-Key", key.as_str())];
        all.extend_from_slice(headers);
        let resp =
            self.client
                .send_with("POST", path, Some(&self.token), bytes.as_deref(), &all)?;
        answer(&self.client, &resp)
    }

    /// `PATCH path` with `body`.
    pub(crate) fn patch(&self, path: &str, body: &Value) -> Result<Value, PlatformError> {
        let bytes = body.to_string().into_bytes();
        let resp = self
            .client
            .send("PATCH", path, Some(&self.token), Some(&bytes))?;
        answer(&self.client, &resp)
    }

    /// `DELETE path`.
    pub(crate) fn delete(&self, path: &str) -> Result<(), PlatformError> {
        let resp = self.client.send("DELETE", path, Some(&self.token), None)?;
        if (200..300).contains(&resp.status) {
            return Ok(());
        }
        answer(&self.client, &resp).map(drop)
    }
}

fn pause(d: Duration) {
    std::thread::sleep(d);
}

/// The text of `value[key]`, safe to print; `-` when it is absent.
pub(crate) fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .map_or_else(|| "-".to_owned(), api::clean)
}

/// `PrincipalRef` as one word: its name, else its id.
pub(crate) fn principal(value: &Value, key: &str) -> String {
    let Some(p) = value.get(key) else {
        return "-".to_owned();
    };
    let name = text(p, "name");
    if name == "-" { text(p, "id") } else { name }
}

/// `rows` under `header`, each column as wide as its widest cell.
pub(crate) fn table(out: &mut dyn Write, header: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let head: Vec<String> = header.iter().map(|h| (*h).to_owned()).collect();
    for row in std::iter::once(&head).chain(rows) {
        let line: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(cell, w)| format!("{cell:<w$}"))
            .collect();
        let _ = writeln!(out, "{}", line.join("  ").trim_end());
    }
}
