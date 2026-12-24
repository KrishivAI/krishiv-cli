// SPDX-License-Identifier: Apache-2.0
//! What the platform commands share: the failure type and its exit code, the platform's error body,
//! `GET /api/v1/me`, and the profile and time helpers.

use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::http::{BaseUrl, Client, HttpError, Response};
use crate::token_store::StoreError;

/// How long one request to the platform may take.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Exit code: the command failed.
pub(crate) const EXIT_FAILED: i32 = 1;
/// Exit code: the command line was wrong or an answer was needed that could not be asked for.
pub(crate) const EXIT_USAGE: i32 = 2;
/// Exit code: a guard stopped the command before it ran (a quota, or a rate limit after the retries).
pub(crate) const EXIT_NOT_RUN: i32 = 3;
/// Exit code: not signed in, the sign-in expired, or permission denied.
pub(crate) const EXIT_AUTH: i32 = 4;
/// Exit code: the named object does not exist.
pub(crate) const EXIT_NOT_FOUND: i32 = 5;
/// Exit code: a conflict: the object changed since it was read, or exists already.
pub(crate) const EXIT_CONFLICT: i32 = 6;

/// A platform command's failure.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PlatformError {
    /// Usage: a missing or contradictory argument.
    #[error("{0}")]
    Usage(String),
    /// Not signed in, or the sign-in was refused, denied or expired.
    #[error("{0}")]
    Auth(String),
    /// The token store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The platform could not be reached or answered something unreadable.
    #[error(transparent)]
    Http(#[from] HttpError),
    /// The platform answered with an error.
    #[error("{0}")]
    Api(Box<ApiError>),
    /// The named object (an installation, a compute) does not exist.
    #[error("{0}")]
    NotFound(String),
    /// A statement ran and failed (or was cancelled): the engine's or the platform's error.
    #[error("{0}")]
    Statement(Box<StatementError>),
    /// SIGINT or SIGTERM ended the command after it cancelled what it had started.
    #[error("interrupted")]
    Interrupted,
    /// Anything else (stdin unreadable, an answer missing a field).
    #[error("{0}")]
    Other(String),
}

/// A statement's failure as `GET /statements/{id}` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatementError {
    /// The statement's id (`stmt_...`).
    pub(crate) id: String,
    /// `error.class`, e.g. `TABLE_OR_VIEW_NOT_FOUND`; `CANCELLED` for a cancelled statement.
    pub(crate) class: String,
    /// `error.sqlstate`, when known.
    pub(crate) sqlstate: Option<String>,
    /// `error.message`.
    pub(crate) message: String,
}

impl std::fmt::Display for StatementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.class, self.message)?;
        if let Some(state) = &self.sqlstate {
            write!(f, " SQLSTATE: {state}")?;
        }
        write!(f, "\nstatement: {}", self.id)
    }
}

impl PlatformError {
    /// The process exit code.
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) | Self::Store(StoreError::Storage(_) | StoreError::HostMissing) => {
                EXIT_USAGE
            }
            Self::Auth(_) => EXIT_AUTH,
            Self::NotFound(_) => EXIT_NOT_FOUND,
            Self::Api(e) => match e.status {
                401 | 403 => EXIT_AUTH,
                404 => EXIT_NOT_FOUND,
                // A compute that did not start (`409 not_ready`) never ran the statement: §3.3's 3, not 6.
                _ if matches!(e.code.as_deref(), Some("quota_exceeded" | "not_ready")) => {
                    EXIT_NOT_RUN
                }
                409 | 412 => EXIT_CONFLICT,
                429 => EXIT_NOT_RUN,
                _ => EXIT_FAILED,
            },
            Self::Interrupted => crate::platform::EXIT_INTERRUPTED,
            Self::Store(_) | Self::Http(_) | Self::Statement(_) | Self::Other(_) => EXIT_FAILED,
        }
    }

    /// The `--json` form of the error (one object, for stderr):
    /// `{"error": {"code", "class", "sqlstate", "message", "hint", "request_id"}}`; a field nobody knows is null.
    /// `sql` adds `statement`, the statement's id, once the platform accepted it.
    pub(crate) fn to_json(&self) -> Value {
        let (code, class, sqlstate, message, hint, request_id) = match self {
            Self::Api(e) => (
                e.code.clone(),
                e.class.clone(),
                e.sqlstate.clone(),
                e.message.clone(),
                e.hint.clone(),
                e.request_id.clone(),
            ),
            Self::Statement(e) => (
                Some("statement_failed".to_owned()),
                Some(e.class.clone()),
                e.sqlstate.clone(),
                e.message.clone(),
                None,
                None,
            ),
            other => {
                let code = match other {
                    Self::Usage(_)
                    | Self::Store(StoreError::Storage(_) | StoreError::HostMissing) => "usage",
                    Self::Auth(_) => "unauthenticated",
                    Self::NotFound(_) => "not_found",
                    Self::Http(_) => "unreachable",
                    Self::Interrupted => "interrupted",
                    _ => "failed",
                };
                (
                    Some(code.to_owned()),
                    None,
                    None,
                    other.to_string(),
                    None,
                    None,
                )
            }
        };
        let mut doc = serde_json::json!({"error": {
            "code": code,
            "class": class,
            "sqlstate": sqlstate,
            "message": message,
            "hint": hint,
            "request_id": request_id,
        }});
        if let Self::Api(e) = self
            && let Some(details) = &e.details
        {
            doc["error"]["details"] = details.clone();
        }
        doc
    }
}

/// An error answer: `{"error": {"code", "class", "message", ...}}` and the `X-Request-Id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApiError {
    /// The HTTP status.
    pub(crate) status: u16,
    /// `error.code`, e.g. `invalid_request`.
    pub(crate) code: Option<String>,
    /// `error.class`, e.g. `KRISHIV_AUTHORIZATION_PENDING`.
    pub(crate) class: Option<String>,
    /// `error.sqlstate`, when the platform names one.
    pub(crate) sqlstate: Option<String>,
    /// `error.message`, or a few words when the body is not the platform's error shape.
    pub(crate) message: String,
    /// `error.hint`.
    pub(crate) hint: Option<String>,
    /// The `X-Request-Id` header, the support id.
    pub(crate) request_id: Option<String>,
    /// `error.details` as the platform sent it, e.g. a list of problems. Not cleaned: printing it is up to who
    /// knows its shape.
    pub(crate) details: Option<Value>,
}

impl ApiError {
    /// Reads the error of a non-2xx answer.
    pub(crate) fn from_response(resp: &Response) -> Self {
        let doc: Option<Value> = serde_json::from_slice(&resp.body).ok();
        let err = doc.as_ref().and_then(|d| d.get("error"));
        let field = |k: &str| {
            err.and_then(|e| e.get(k))
                .and_then(Value::as_str)
                .map(clean)
        };
        let message = field("message").unwrap_or_else(|| format!("HTTP {}", resp.status));
        Self {
            status: resp.status,
            code: field("code"),
            class: field("class"),
            sqlstate: field("sqlstate"),
            message,
            hint: field("hint"),
            // The platform names the request in the body (`support_id`); a proxy may only set the header.
            request_id: field("support_id").or_else(|| resp.header("x-request-id").map(clean)),
            details: err
                .and_then(|e| e.get("details"))
                .filter(|d| !d.is_null())
                .cloned(),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the platform answered {}: {}", self.status, self.message)?;
        if let Some(class) = &self.class {
            write!(f, " [{class}]")?;
        }
        if let Some(hint) = &self.hint {
            write!(f, "\nhint: {hint}")?;
        }
        if let Some(id) = &self.request_id {
            write!(f, "\nsupport id: {id}")?;
        }
        Ok(())
    }
}

/// Text from the server without control characters or the bidirectional formatting characters (U+061C,
/// U+200E-U+200F, U+202A-U+202E, U+2066-U+2069) or the line and paragraph separators (U+2028-U+2029), so it
/// cannot drive the terminal or reorder a printed link.
pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

/// The signed-in principal, from `GET /api/v1/me`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Me {
    /// `usr_...` or `sp_...`.
    pub(crate) id: String,
    /// The display name.
    pub(crate) name: String,
    /// The e-mail address, for a person.
    pub(crate) email: Option<String>,
    /// Whether the principal administers the organization.
    pub(crate) organization_admin: bool,
}

/// `GET /api/v1/me` with `token`; 401 and 403 are [`PlatformError::Auth`].
pub(crate) fn get_me(client: &Client, token: &str) -> Result<Me, PlatformError> {
    let resp = client.send("GET", "/api/v1/me", Some(token), None)?;
    if matches!(resp.status, 401 | 403) {
        let e = ApiError::from_response(&resp);
        return Err(PlatformError::Auth(format!(
            "{} refused the token ({}); run `krishiv login {}`",
            client.base().to_url(),
            e.message,
            client.base().to_url()
        )));
    }
    let doc = json_ok(&resp)?;
    let text = |k: &str| doc.get(k).and_then(Value::as_str).map(clean);
    let id = text("id").ok_or_else(|| missing("/api/v1/me", "id"))?;
    Ok(Me {
        name: text("name").unwrap_or_else(|| id.clone()),
        id,
        email: text("email"),
        organization_admin: doc
            .get("organization_admin")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// The JSON body of a 2xx answer, else the answer's [`ApiError`].
pub(crate) fn json_ok(resp: &Response) -> Result<Value, PlatformError> {
    if !(200..300).contains(&resp.status) {
        return Err(PlatformError::Api(Box::new(ApiError::from_response(resp))));
    }
    serde_json::from_slice(&resp.body)
        .map_err(|e| PlatformError::Other(format!("the platform's answer is not JSON: {e}")))
}

/// An answer that lacks a field this CLI needs.
pub(crate) fn missing(route: &str, field: &str) -> PlatformError {
    PlatformError::Other(format!("the platform's answer to {route} has no `{field}`"))
}

/// A client for `host` (`https://...`, a bare host, or `http://` to a loopback host).
pub(crate) fn client_for(host: &str) -> Result<Client, PlatformError> {
    let base = BaseUrl::parse(host).map_err(|e| match e {
        HttpError::BadUrl(..) | HttpError::PlainHttp(_) => PlatformError::Usage(e.to_string()),
        other => PlatformError::Http(other),
    })?;
    Ok(Client::new(base, REQUEST_TIMEOUT)?)
}

/// The profile: `--profile`, else `KRISHIV_PROFILE`, else `default`.
pub(crate) fn profile_name(flag: Option<&str>) -> String {
    flag.map(str::to_owned)
        .or_else(|| std::env::var("KRISHIV_PROFILE").ok())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "default".to_owned())
}

/// Prints `result`'s error (if any) on `err`, as one JSON object when `json`, and returns the exit code.
pub(crate) fn finish(
    result: Result<(), PlatformError>,
    command: &str,
    json: bool,
    err: &mut dyn Write,
) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            // A closed stderr leaves only the exit code to report the failure.
            let _ = if json {
                writeln!(err, "{}", e.to_json())
            } else {
                writeln!(err, "krishiv {command}: {e}")
            };
            e.exit_code()
        }
    }
}

/// `now + seconds` as RFC 3339 UTC, e.g. `2027-03-09T12:00:00Z`.
pub(crate) fn rfc3339_after(now: SystemTime, seconds: u64) -> String {
    let base = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    rfc3339(base.saturating_add(seconds))
}

/// Seconds since the Unix epoch as RFC 3339 UTC (the proleptic Gregorian calendar).
pub(crate) fn rfc3339(epoch_seconds: u64) -> String {
    let days = epoch_seconds / 86_400;
    let rem = epoch_seconds % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The instant an RFC 3339 time names, as seconds since the Unix epoch and nanoseconds; `None` when it is not one.
pub(crate) fn epoch_of(time: &str) -> Option<(i64, u32)> {
    let number = |from: usize, len: usize| -> Option<i64> {
        let digits = time.get(from..from + len)?;
        digits.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
        digits.parse().ok()
    };
    let is = |at: usize, any: &str| {
        time.as_bytes()
            .get(at)
            .is_some_and(|b| any.as_bytes().contains(b))
    };
    if !(is(4, "-") && is(7, "-") && is(10, "Tt ") && is(13, ":") && is(16, ":")) {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 2)?, number(8, 2)?);
    let (hour, minute, second) = (number(11, 2)?, number(14, 2)?, number(17, 2)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + i64::from(leap),
        _ => return None,
    };
    if !(1..=days).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let clock = hour * 3600 + minute * 60 + second;
    let mut rest = time.get(19..)?;
    let mut nanos = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        rest = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
        let digits = &fraction[..fraction.len() - rest.len()];
        if digits.is_empty() {
            return None;
        }
        // Digits past the ninth are below a nanosecond.
        nanos = format!("{digits:0<9}").get(..9)?.parse().ok()?;
    }
    let offset = if rest.eq_ignore_ascii_case("z") {
        0
    } else {
        let at = time.len().checked_sub(rest.len())?;
        if !(rest.len() == 6 && is(at, "+-") && is(at + 3, ":")) {
            return None;
        }
        let (hours, minutes) = (number(at + 1, 2)?, number(at + 4, 2)?);
        if hours > 23 || minutes > 59 {
            return None;
        }
        let seconds = hours * 3600 + minutes * 60;
        if rest.starts_with('-') {
            -seconds
        } else {
            seconds
        }
    };
    // Howard Hinnant's `days_from_civil`, years counted from March.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let seconds = (era * 146_097 + doe - 719_468) * 86_400 + clock - offset;
    Some((seconds, nanos))
}

/// `now` as RFC 3339 UTC with its fraction, to compare with a time the platform sent.
pub(crate) fn rfc3339_precise(now: SystemTime) -> String {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let whole = rfc3339(since.as_secs());
    let whole = whole.trim_end_matches('Z');
    format!("{whole}.{:09}Z", since.subsec_nanos())
}

/// Days since 1970-01-01 to (year, month, day); Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_of_reads_offsets_and_fractions() {
        for seconds in [0, 951_782_400, 1_796_822_399] {
            let want = i64::try_from(seconds).ok().map(|s| (s, 0));
            assert_eq!(epoch_of(&rfc3339(seconds)), want);
        }
        let noon = epoch_of("2027-01-01T12:00:00Z");
        assert_eq!(epoch_of("2027-01-01T11:00:00-01:00"), noon);
        let later = noon.map(|(s, _)| (s, 250_000_000));
        assert_eq!(epoch_of("2027-01-01T13:30:00.25+01:30"), later);
        let fine = noon.map(|(s, _)| (s, 999_999_999));
        assert_eq!(epoch_of("2027-01-01t12:00:00.9999999999z"), fine);
        // `SystemTime` counts in 100 ns steps on Windows.
        let now = UNIX_EPOCH + Duration::new(86_399, 500);
        assert_eq!(rfc3339_precise(now), "1970-01-01T23:59:59.000000500Z");
        for not in [
            "",
            "tomorrow",
            "2027-01-01T12:00:00",
            "2027-01-01T12:00:00+0100",
            "2027-01-01T12:00:00.Z",
            "2027-13-01T12:00:00Z",
            "2027-00-01T12:00:00Z",
            "2027-04-31T12:00:00Z",
            "2027-02-29T12:00:00Z",
            "2100-02-29T12:00:00Z",
            "2027-01-00T12:00:00Z",
            "2027-01-01T24:00:00Z",
            "2027-01-01T12:60:00Z",
            "2027-01-01T12:00:60Z",
            "2027-01-01T12:00:00+24:00",
            "2027-01-01T12:00:00+01:60",
        ] {
            assert_eq!(epoch_of(not), None, "{not}");
        }
    }

    #[test]
    fn rfc3339_formats_utc() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_796_822_399), "2026-12-09T13:19:59Z");
        assert_eq!(
            rfc3339_after(UNIX_EPOCH + Duration::from_secs(86_399), 1),
            "1970-01-02T00:00:00Z"
        );
    }

    #[test]
    fn error_bodies_are_read_and_cleaned() {
        let resp = Response {
            status: 400,
            headers: vec![("x-request-id".into(), "req_1".into())],
            body: br#"{"error":{"code":"invalid_request","class":"KRISHIV_SLOW_DOWN","message":"Wait\u001b[31m longer","hint":"h"}}"#.to_vec(),
        };
        let e = ApiError::from_response(&resp);
        assert_eq!(e.class.as_deref(), Some("KRISHIV_SLOW_DOWN"));
        assert_eq!(e.code.as_deref(), Some("invalid_request"));
        assert_eq!(e.message, "Wait[31m longer");
        assert_eq!(
            e.to_string(),
            "the platform answered 400: Wait[31m longer [KRISHIV_SLOW_DOWN]\nhint: h\nsupport id: req_1"
        );
        let plain = ApiError::from_response(&Response {
            status: 502,
            headers: vec![],
            body: b"<html>".to_vec(),
        });
        assert_eq!(
            (plain.message.as_str(), plain.class.as_deref()),
            ("HTTP 502", None)
        );
        assert_eq!(PlatformError::Api(Box::new(plain)).exit_code(), EXIT_FAILED);
        let denied = ApiError { status: 403, ..e };
        assert_eq!(PlatformError::Api(Box::new(denied)).exit_code(), EXIT_AUTH);
        assert_eq!(PlatformError::Usage(String::new()).exit_code(), EXIT_USAGE);
    }

    #[test]
    fn each_answer_has_its_exit_code() {
        let api = |status: u16, code: Option<&str>| {
            PlatformError::Api(Box::new(ApiError {
                status,
                code: code.map(str::to_owned),
                class: None,
                sqlstate: None,
                message: "m".to_owned(),
                hint: None,
                request_id: None,
                details: None,
            }))
        };
        for (e, want) in [
            (api(401, None), EXIT_AUTH),
            (api(403, None), EXIT_AUTH),
            (api(404, None), EXIT_NOT_FOUND),
            (api(409, Some("conflict")), EXIT_CONFLICT),
            (api(409, Some("not_ready")), EXIT_NOT_RUN),
            (api(412, None), EXIT_CONFLICT),
            (api(429, None), EXIT_NOT_RUN),
            (api(400, Some("quota_exceeded")), EXIT_NOT_RUN),
            (api(500, None), EXIT_FAILED),
            (PlatformError::Auth("x".to_owned()), EXIT_AUTH),
            (PlatformError::Other("x".to_owned()), EXIT_FAILED),
        ] {
            assert_eq!(e.exit_code(), want, "{e:?}");
        }
    }

    #[test]
    fn json_errors_carry_every_field() {
        let mut api = ApiError {
            status: 404,
            code: Some("not_found".to_owned()),
            class: Some("KRISHIV_NO_SUCH_COMPUTE".to_owned()),
            sqlstate: Some("42000".to_owned()),
            message: "no compute `x`".to_owned(),
            hint: Some("list them".to_owned()),
            request_id: Some("0123".to_owned()),
            details: None,
        };
        let e = PlatformError::Api(Box::new(api.clone()));
        assert_eq!(
            e.to_json(),
            serde_json::json!({"error": {"code": "not_found", "class": "KRISHIV_NO_SUCH_COMPUTE",
                "sqlstate": "42000", "message": "no compute `x`", "hint": "list them", "request_id": "0123"}})
        );
        api.details = Some(serde_json::json!({"problems": []}));
        let doc = PlatformError::Api(Box::new(api)).to_json();
        assert_eq!(doc["error"]["details"], serde_json::json!({"problems": []}));
        let mut err = Vec::new();
        assert_eq!(
            finish(
                Err(PlatformError::Usage("bad".to_owned())),
                "whoami",
                true,
                &mut err
            ),
            EXIT_USAGE
        );
        let doc: Value = serde_json::from_slice(&err).unwrap();
        assert_eq!(doc["error"]["code"], "usage");
        assert_eq!(doc["error"]["message"], "bad");
        assert!(doc["error"]["class"].is_null());
        let mut err = Vec::new();
        finish(
            Err(PlatformError::Usage("bad".to_owned())),
            "whoami",
            false,
            &mut err,
        );
        assert_eq!(String::from_utf8(err).unwrap(), "krishiv whoami: bad\n");
    }

    #[test]
    fn clean_removes_bidirectional_overrides() {
        assert_eq!(clean("ab\u{202E}cd\u{2066}e\u{200F}f"), "abcdef");
        assert_eq!(clean("a\u{2028}b\u{2029}c"), "abc");
        assert_eq!(clean("héllo 世界"), "héllo 世界");
    }

    #[test]
    fn plain_http_to_a_remote_host_is_usage() {
        let e = client_for("http://p.example.com").err().unwrap();
        assert_eq!(e.exit_code(), EXIT_USAGE);
    }
}
