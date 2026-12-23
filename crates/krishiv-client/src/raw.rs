// SPDX-License-Identifier: Apache-2.0
//! `krishiv api <METHOD> <PATH>`: one call to the platform's API with the signed-in token, for scripts and
//! support.
//!
//! The call goes only to the platform that issued the token: `PATH` starts at its API root and cannot name
//! another host. A 2xx answer's body goes to stdout (byte for byte when piped, indented and without control
//! characters on a terminal); any other answer is the platform's error, with the exit code of its status.
//! `--all` follows `next_page_token` and prints one list.

use std::collections::HashSet;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::api::{self, ApiError, PlatformError, client_for, json_ok, profile_name};
use crate::http::{Client, Response};
use crate::token_store::{StoreEnv, StoredToken};

/// The most pages `--all` follows.
const MAX_PAGES: usize = 10_000;

/// `krishiv api`.
#[derive(Debug, clap::Args)]
pub struct ApiArgs {
    /// GET, POST, PUT, PATCH or DELETE.
    #[arg(value_name = "METHOD", value_parser = parse_method, ignore_case = true)]
    pub(crate) method: Method,
    /// The path from the platform's address, e.g. `/api/v1/me`; a query may follow `?`.
    #[arg(value_name = "PATH")]
    pub(crate) path: String,
    /// `name=value` sends a string, `name:=json` a JSON value. In the query for GET and DELETE, else in the
    /// JSON body. May be repeated.
    #[arg(long = "field", value_name = "NAME=VALUE")]
    pub(crate) fields: Vec<String>,
    /// The JSON body of a POST, PUT or PATCH, from a file or from stdin (`-`).
    #[arg(long, value_name = "PATH", conflicts_with = "fields")]
    pub(crate) from_file: Option<PathBuf>,
    /// Follow every page of a list and print one `{"items": [...]}`, re-written as JSON. GET only.
    #[arg(long)]
    pub(crate) all: bool,
    /// Answer yes to the confirmation of a PUT or DELETE.
    #[arg(short = 'y', long)]
    pub(crate) yes: bool,
    /// Never prompt; a PUT or DELETE then needs `--yes`. So does `KRISHIV_NO_INPUT` or `CI`.
    #[arg(long)]
    pub(crate) no_input: bool,
    /// Print the request that would be sent, and send nothing.
    #[arg(short = 'n', long)]
    pub(crate) dry_run: bool,
    /// The profile (default `KRISHIV_PROFILE`, else `default`).
    #[arg(short = 'p', long)]
    pub(crate) profile: Option<String>,
    /// Print an error as one JSON object.
    #[arg(long)]
    pub(crate) json: bool,
}

/// A method `krishiv api` sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }

    fn has_body(self) -> bool {
        matches!(self, Self::Post | Self::Put | Self::Patch)
    }
}

fn parse_method(text: &str) -> Result<Method, String> {
    [
        Method::Get,
        Method::Post,
        Method::Put,
        Method::Patch,
        Method::Delete,
    ]
    .into_iter()
    .find(|m| m.name().eq_ignore_ascii_case(text))
    .ok_or_else(|| "expected GET, POST, PUT, PATCH or DELETE".to_owned())
}

/// Where the command reads and writes.
pub(crate) struct Io<'a> {
    pub(crate) input: &'a mut dyn BufRead,
    pub(crate) out: &'a mut dyn Write,
    pub(crate) err: &'a mut dyn Write,
    /// Whether stdout is a terminal.
    pub(crate) out_is_terminal: bool,
    /// Whether a question can be asked: stdin is a terminal and no `KRISHIV_NO_INPUT` or `CI` forbids it.
    pub(crate) can_ask: bool,
}

/// Runs `krishiv api`; the process exit code.
pub fn run_api(args: &ApiArgs) -> i32 {
    let forbidden = ["KRISHIV_NO_INPUT", "CI"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "false"));
    let stdin = std::io::stdin();
    let can_ask = stdin.is_terminal() && !forbidden;
    let stdout = std::io::stdout();
    let out_is_terminal = stdout.is_terminal();
    let mut io = Io {
        input: &mut stdin.lock(),
        out: &mut stdout.lock(),
        err: &mut std::io::stderr().lock(),
        out_is_terminal,
        can_ask,
    };
    let result = call(args, &StoreEnv::from_process(), &mut io);
    api::finish(result, "api", args.json, io.err)
}

/// `api` over `env` and `io`.
pub(crate) fn call(args: &ApiArgs, env: &StoreEnv, io: &mut Io<'_>) -> Result<(), PlatformError> {
    let method = args.method;
    check_path(&args.path)?;
    if args.all && method != Method::Get {
        return Err(usage("--all is for GET"));
    }
    if args.from_file.is_some() && !method.has_body() {
        return Err(usage("--from-file is for POST, PUT and PATCH"));
    }
    // The body takes all of stdin, so no answer could be read from it afterwards.
    let asks = matches!(method, Method::Put | Method::Delete) && !args.yes && !args.dry_run;
    if asks && args.from_file.as_deref() == Some(Path::new("-")) {
        return Err(usage("--from-file - leaves no way to ask; add --yes"));
    }
    let fields = parse_fields(&args.fields)?;
    let mut path = args.path.clone();
    let mut body = None;
    if method.has_body() {
        if let Some(file) = &args.from_file {
            body = Some(read_body(file, io.input)?);
        } else if !fields.is_empty() {
            body = Some(Value::Object(fields).to_string().into_bytes());
        }
    } else {
        for (name, value) in &fields {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            add_query(&mut path, name, &text);
        }
    }

    let profile = profile_name(args.profile.as_deref());
    let (stored, _) = env.load(&profile)?.ok_or_else(|| {
        PlatformError::Auth(format!(
            "not signed in (profile `{profile}`); run `krishiv login https://<host>`"
        ))
    })?;
    let client = client_for(&stored.host)?;
    let url = format!("{}{path}", client.base().to_url());

    if args.dry_run {
        writeln!(io.out, "{} {url}", method.name())
            .and_then(|()| io.out.flush())
            .map_err(|e| write_failed(&e))?;
        if let Some(body) = &body {
            print_body(body, io)?;
        }
        return Ok(());
    }
    if matches!(method, Method::Put | Method::Delete) && !args.yes {
        confirm(method, &url, args.no_input, io)?;
    }
    if args.all {
        let doc = all_pages(&client, &stored, &path)?;
        return print_body(doc.to_string().as_bytes(), io);
    }
    let resp = send(&client, &stored, method, &path, body.as_deref())?;
    if !(200..300).contains(&resp.status) {
        return Err(PlatformError::Api(Box::new(ApiError::from_response(&resp))));
    }
    print_body(&resp.body, io)
}

fn usage(why: impl Into<String>) -> PlatformError {
    PlatformError::Usage(why.into())
}

/// The path goes into the request line as it is, so it may hold nothing that would end or split that line.
fn check_path(path: &str) -> Result<(), PlatformError> {
    if !path.starts_with('/') {
        return Err(usage("PATH starts with `/`, e.g. /api/v1/me"));
    }
    if !path.bytes().all(|b| b.is_ascii_graphic() && b != b'#') {
        return Err(usage(
            "PATH may not hold a space, a control character, `#` or a character outside ASCII; percent-encode it",
        ));
    }
    Ok(())
}

fn parse_fields(fields: &[String]) -> Result<Map<String, Value>, PlatformError> {
    let mut map = Map::new();
    for field in fields {
        let (name, value) = field
            .split_once('=')
            .ok_or_else(|| usage(format!("--field `{field}` is not name=value")))?;
        let (name, value) = match name.strip_suffix(':') {
            Some(name) => (
                name,
                serde_json::from_str(value)
                    .map_err(|e| usage(format!("--field `{name}` is not JSON: {e}")))?,
            ),
            None => (name, Value::String(value.to_owned())),
        };
        if name.is_empty() {
            return Err(usage(format!("--field `{field}` has no name")));
        }
        if map.insert(name.to_owned(), value).is_some() {
            return Err(usage(format!("--field `{name}` is given twice")));
        }
    }
    Ok(map)
}

/// The body in `file` (`-` is `input`); it must be JSON.
fn read_body(file: &Path, input: &mut dyn BufRead) -> Result<Vec<u8>, PlatformError> {
    let bytes = if file.as_os_str() == "-" {
        let mut bytes = Vec::new();
        input
            .read_to_end(&mut bytes)
            .map_err(|e| PlatformError::Other(format!("reading stdin: {e}")))?;
        bytes
    } else {
        std::fs::read(file).map_err(|e| usage(format!("reading {}: {e}", file.display())))?
    };
    serde_json::from_slice::<Value>(&bytes)
        .map_err(|e| usage(format!("the body is not JSON: {e}")))?;
    Ok(bytes)
}

/// Appends `name=value` to the query of `path`.
fn add_query(path: &mut String, name: &str, value: &str) {
    path.push(if path.contains('?') { '&' } else { '?' });
    encode(path, name);
    path.push('=');
    encode(path, value);
}

/// Appends `text` percent-encoded: all but RFC 3986's unreserved characters.
fn encode(to: &mut String, text: &str) {
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            to.push(char::from(b));
        } else {
            to.push_str(&format!("%{b:02X}"));
        }
    }
}

fn confirm(
    method: Method,
    url: &str,
    no_input: bool,
    io: &mut Io<'_>,
) -> Result<(), PlatformError> {
    if no_input || !io.can_ask {
        return Err(usage(format!(
            "{} needs --yes when no question can be asked",
            method.name()
        )));
    }
    let _ = write!(io.err, "{} {url}? [y/N] ", method.name());
    let _ = io.err.flush();
    let mut answer = String::new();
    io.input
        .read_line(&mut answer)
        .map_err(|e| PlatformError::Other(format!("reading the answer: {e}")))?;
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Ok(());
    }
    Err(usage("not confirmed; nothing was sent"))
}

fn send(
    client: &Client,
    stored: &StoredToken,
    method: Method,
    path: &str,
    body: Option<&[u8]>,
) -> Result<Response, PlatformError> {
    let resp = client.send_body(
        method.name(),
        path,
        Some(&stored.token),
        body.map(|b| ("application/json", b)),
    )?;
    if resp.status == 401 {
        let url = client.base().to_url();
        let why = ApiError::from_response(&resp).message;
        return Err(PlatformError::Auth(format!(
            "{url} refused the token ({why}); run `krishiv login {url}`"
        )));
    }
    Ok(resp)
}

/// Every page of the list at `path`: the first answer, with the items of all pages and no `next_page_token`.
fn all_pages(client: &Client, stored: &StoredToken, path: &str) -> Result<Value, PlatformError> {
    let not_a_list =
        || PlatformError::Other("--all needs a list: an answer with an `items` array".to_owned());
    let mut first: Option<Value> = None;
    let mut items = Vec::new();
    let mut token: Option<String> = None;
    let mut seen = HashSet::new();
    for _ in 0..MAX_PAGES {
        let mut page_path = path.to_owned();
        if let Some(token) = &token {
            drop_query(&mut page_path, "page_token");
            add_query(&mut page_path, "page_token", token);
        }
        let mut page = json_ok(&send(client, stored, Method::Get, &page_path, None)?)?;
        let Some(Value::Array(more)) = page.get_mut("items").map(Value::take) else {
            return Err(not_a_list());
        };
        items.extend(more);
        let next = page
            .get("next_page_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let first = first.get_or_insert(page);
        let Some(next) = next else {
            let mut doc = first.take();
            if let Some(map) = doc.as_object_mut() {
                map.remove("next_page_token");
                map.insert("items".to_owned(), Value::Array(items));
            }
            return Ok(doc);
        };
        if !seen.insert(next.clone()) {
            return Err(PlatformError::Other(
                "the platform gave the same next_page_token twice".to_owned(),
            ));
        }
        token = Some(next);
    }
    Err(PlatformError::Other(format!(
        "the list has more than {MAX_PAGES} pages; narrow it or follow next_page_token yourself"
    )))
}

/// Removes every `name=...` from the query of `path`.
fn drop_query(path: &mut String, name: &str) {
    let Some((base, query)) = path.split_once('?') else {
        return;
    };
    let kept: Vec<_> = query
        .split('&')
        .filter(|pair| pair.split('=').next() != Some(name))
        .collect();
    *path = if kept.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
}

/// A body on stdout: as it is into a pipe; on a terminal indented JSON, or the text without the characters
/// that could drive the terminal.
fn print_body(body: &[u8], io: &mut Io<'_>) -> Result<(), PlatformError> {
    if body.is_empty() {
        return Ok(());
    }
    let written = if io.out_is_terminal {
        let text = match serde_json::from_slice::<Value>(body) {
            Ok(doc) => format!("{doc:#}"),
            Err(_) => String::from_utf8_lossy(body).into_owned(),
        };
        // `clean` removes line ends too, so each line is cleaned by itself.
        text.lines()
            .try_for_each(|line| writeln!(io.out, "{}", api::clean(line)))
    } else {
        io.out.write_all(body)
    };
    written
        .and_then(|()| io.out.flush())
        .map_err(|e| write_failed(&e))
}

fn write_failed(error: &std::io::Error) -> PlatformError {
    PlatformError::Other(format!("writing the answer: {error}"))
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use serde_json::json;

    use super::{ApiArgs, Io, call};
    use crate::fake::{Fake, Reply, Request};
    use crate::token_store::{StoreEnv, StoredToken};

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        api: ApiArgs,
    }

    struct Ran {
        code: i32,
        out: String,
        err: String,
        message: String,
        requests: Vec<Request>,
    }

    struct Setup {
        terminal: bool,
        can_ask: bool,
        input: &'static str,
        /// Stdout takes nothing.
        closed: bool,
    }

    const PIPED: Setup = Setup {
        terminal: false,
        can_ask: false,
        input: "",
        closed: false,
    };

    fn run_with(setup: &Setup, args: &[&str], replies: Vec<Reply>) -> Ran {
        let fake = Fake::start(replies);
        let dir = tempfile::tempdir().unwrap();
        let env = StoreEnv {
            credentials: Some(dir.path().join("credentials.json")),
            ..StoreEnv::default()
        };
        let token = StoredToken {
            host: fake.url(),
            token: "kcli_t".to_owned(),
            expires_at: None,
        };
        env.save("default", token).unwrap();
        let cli = Cli::try_parse_from(["api"].iter().chain(args).chain(&["--profile", "default"]))
            .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut input = setup.input.as_bytes();
        let mut nowhere: &mut [u8] = &mut [];
        let mut io = Io {
            input: &mut input,
            out: if setup.closed { &mut nowhere } else { &mut out },
            err: &mut err,
            out_is_terminal: setup.terminal,
            can_ask: setup.can_ask,
        };
        let result = call(&cli.api, &env, &mut io);
        let (code, message) =
            result.map_or_else(|e| (e.exit_code(), e.to_string()), |()| (0, String::new()));
        Ran {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            message: message.replace(&fake.url(), "URL"),
            requests: fake.requests(),
        }
    }

    fn run(args: &[&str], replies: Vec<Reply>) -> Ran {
        run_with(&PIPED, args, replies)
    }

    fn lines(ran: &Ran) -> Vec<String> {
        ran.requests.iter().map(Request::line).collect()
    }

    #[test]
    fn a_get_sends_the_token_and_prints_the_body_as_it_came() {
        let ran = run(
            &[
                "get",
                "/api/v1/things?a=1",
                "--field",
                "q=a b&c",
                "--field",
                "n:=2",
            ],
            vec![Reply::json(200, &json!({"id": "x"}))],
        );
        assert_eq!((ran.code, ran.out.as_str()), (0, r#"{"id":"x"}"#));
        assert_eq!(lines(&ran), ["GET /api/v1/things?a=1&n=2&q=a%20b%26c"]);
        assert_eq!(ran.requests[0].bearer.as_deref(), Some("kcli_t"));
        assert_eq!(ran.requests[0].body, "");
    }

    #[test]
    fn a_terminal_gets_indented_json_and_no_control_characters() {
        let setup = Setup {
            terminal: true,
            ..PIPED
        };
        let ran = run_with(
            &setup,
            &["GET", "/a"],
            vec![Reply::json(200, &json!({"a": "\u{202e}b"}))],
        );
        assert_eq!(ran.out, "{\n  \"a\": \"b\"\n}\n");
    }

    #[test]
    fn fields_and_files_make_the_body() {
        let ran = run(
            &["POST", "/p", "--field", "name=1", "--field", "on:=true"],
            vec![Reply::empty(204)],
        );
        assert_eq!((ran.code, ran.out.as_str()), (0, ""));
        assert_eq!(ran.requests[0].body, r#"{"name":"1","on":true}"#);

        let setup = Setup {
            input: "[1, 2]",
            ..PIPED
        };
        let ran = run_with(
            &setup,
            &["PUT", "/p", "--from-file", "-", "--yes"],
            vec![Reply::empty(200)],
        );
        assert_eq!(ran.requests[0].body, "[1, 2]");

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("body.json");
        std::fs::write(&file, r#"{"a":1}"#).unwrap();
        let file = file.to_str().unwrap();
        let ran = run(
            &["PATCH", "/p", "--from-file", file],
            vec![Reply::empty(200)],
        );
        assert_eq!(ran.requests[0].body, r#"{"a":1}"#);
    }

    #[test]
    fn a_wrong_command_line_sends_nothing() {
        for (args, why) in [
            (&["GET", "api/v1/me"][..], "PATH starts with `/`"),
            (&["GET", "/a b"], "PATH may not hold"),
            (&["GET", "/a\r\nX: y"], "PATH may not hold"),
            (&["GET", "/a#b"], "PATH may not hold"),
            (&["POST", "/a", "--all"], "--all is for GET"),
            (&["GET", "/a", "--from-file", "-"], "--from-file is for"),
            (&["GET", "/a", "--field", "x"], "is not name=value"),
            (&["GET", "/a", "--field", "=x"], "has no name"),
            (&["GET", "/a", "--field", "x:={"], "is not JSON"),
            (&["GET", "/a", "--field", "x=1", "--field", "x=2"], "twice"),
            (&["POST", "/a", "--from-file", "-"], "the body is not JSON"),
            (&["POST", "/a", "--from-file", "/nonexistent/x"], "reading"),
            (&["PUT", "/a", "--from-file", "-"], "add --yes"),
        ] {
            let ran = run(args, vec![]);
            assert_eq!(ran.code, 2, "{args:?}: {}", ran.message);
            assert!(ran.message.contains(why), "{args:?}: {}", ran.message);
            assert!(ran.requests.is_empty());
        }
        assert!(Cli::try_parse_from(["api", "HEAD", "/a"]).is_err());
    }

    #[test]
    fn a_put_or_delete_is_confirmed() {
        let ran = run(&["PUT", "/a", "--field", "f=1"], vec![]);
        assert_eq!(ran.code, 2);
        assert!(ran.message.contains("PUT needs --yes"));

        let ran = run(&["DELETE", "/a"], vec![]);
        assert_eq!(ran.code, 2);
        assert!(ran.message.contains("--yes"));

        let ran = run(&["DELETE", "/a", "--yes"], vec![Reply::empty(204)]);
        assert_eq!(lines(&ran), ["DELETE /a"]);

        let asked = |input| Setup {
            terminal: false,
            can_ask: true,
            input,
            closed: false,
        };
        let ran = run_with(&asked("y\n"), &["DELETE", "/a"], vec![Reply::empty(204)]);
        assert_eq!(ran.code, 0);
        assert!(ran.err.contains("DELETE http://"));
        for (input, extra) in [("\n", None), ("y\n", Some("--no-input"))] {
            let mut args = vec!["DELETE", "/a"];
            args.extend(extra);
            let ran = run_with(&asked(input), &args, vec![]);
            assert_eq!(ran.code, 2);
            assert!(ran.requests.is_empty());
        }
    }

    #[test]
    fn a_dry_run_sends_nothing() {
        let ran = run(&["DELETE", "/a", "--dry-run", "--field", "f=1"], vec![]);
        assert_eq!(ran.code, 0);
        assert!(ran.out.starts_with("DELETE http://127.0.0.1:"));
        assert!(ran.out.ends_with("/a?f=1\n"));
        let ran = run(&["POST", "/a", "-n", "--field", "f=1"], vec![]);
        assert!(ran.out.ends_with("/a\n{\"f\":\"1\"}"), "{}", ran.out);
        assert!(ran.requests.is_empty());
    }

    #[test]
    fn a_dry_run_that_cannot_be_written_fails() {
        let setup = Setup {
            closed: true,
            ..PIPED
        };
        let ran = run_with(&setup, &["GET", "/a", "--dry-run"], vec![]);
        assert_ne!(ran.code, 0);
        assert!(
            ran.message.contains("writing the answer"),
            "{}",
            ran.message
        );
    }

    #[test]
    fn an_error_answer_has_the_exit_code_of_its_status() {
        let error = json!({"error": {"code": "not_found", "message": "no such thing"}});
        let ran = run(&["GET", "/a"], vec![Reply::json(404, &error)]);
        assert_eq!((ran.code, ran.out.as_str()), (5, ""));
        assert!(ran.message.contains("no such thing"));
        let ran = run(&["GET", "/a"], vec![Reply::json(401, &error)]);
        assert_eq!(ran.code, 4);
        assert!(ran.message.contains("run `krishiv login URL`"));
    }

    #[test]
    fn all_follows_the_pages() {
        let ran = run(
            &["GET", "/l?page_size=1", "--all"],
            vec![
                Reply::json(200, &json!({"items": [1], "next_page_token": "a=", "n": 9})),
                Reply::json(200, &json!({"items": [2], "next_page_token": "b"})),
                Reply::json(200, &json!({"items": [3]})),
            ],
        );
        assert_eq!(ran.out, r#"{"items":[1,2,3],"n":9}"#);
        assert_eq!(
            lines(&ran),
            [
                "GET /l?page_size=1",
                "GET /l?page_size=1&page_token=a%3D",
                "GET /l?page_size=1&page_token=b",
            ]
        );

        let again = json!({"items": [], "next_page_token": "a"});
        let ran = run(
            &["GET", "/l?page_token=z", "--all"],
            vec![Reply::json(200, &again), Reply::json(200, &again)],
        );
        assert_eq!(ran.code, 1);
        assert!(ran.message.contains("twice"));

        let page = |next| Reply::json(200, &json!({"items": [], "next_page_token": next}));
        let ran = run(
            &["GET", "/l", "--all"],
            vec![page("a"), page("b"), page("a")],
        );
        assert!(ran.message.contains("twice"));
        assert_eq!(lines(&ran)[1], "GET /l?page_token=a");

        let ran = run(&["GET", "/l", "--all"], vec![Reply::json(200, &json!({}))]);
        assert!(ran.message.contains("needs a list"));
    }

    #[test]
    fn signed_out_exits_4() {
        let dir = tempfile::tempdir().unwrap();
        let env = StoreEnv {
            credentials: Some(dir.path().join("credentials.json")),
            ..StoreEnv::default()
        };
        let cli = Cli::try_parse_from(["api", "GET", "/a", "-p", "none"]).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut io = Io {
            input: &mut std::io::empty(),
            out: &mut out,
            err: &mut err,
            out_is_terminal: false,
            can_ask: false,
        };
        let error = call(&cli.api, &env, &mut io).unwrap_err();
        assert_eq!(error.exit_code(), 4);
    }
}
