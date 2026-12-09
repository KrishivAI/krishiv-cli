// SPDX-License-Identifier: Apache-2.0
//! `krishiv sql --compute <name>`: a statement on a platform compute through the platform's statements routes
//! (`POST /api/v1/w/{ws}/statements`, the long poll of `GET .../statements/{id}`, then the pages of
//! `GET .../statements/{id}/result`). The rows come back as JSON pages and are printed as a table, CSV, JSON or
//! JSON lines. The engine's local `krishiv sql` is not here: this module only talks to a platform.

use std::io::{Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::api::{
    self, ApiError, PlatformError, StatementError, client_for, json_ok, missing, profile_name,
};
use crate::http::Client;
use crate::token_store::StoreEnv;

/// Seconds one request waits for the statement to end (the platform's limit is 30).
const WAIT_SECONDS: u32 = 30;
/// The longest a request may take: the wait plus time to answer.
const POLL_TIMEOUT: Duration = Duration::from_secs(WAIT_SECONDS as u64 + 15);
/// Pages read at most, so a server that keeps answering a next page cannot keep the command running.
const MAX_PAGES: usize = 100_000;

/// The output format of `krishiv sql --compute`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    /// A table with a header row.
    Table,
    /// Comma-separated values with a header row (RFC 4180 quoting).
    Csv,
    /// One JSON document: `{"columns": [...], "rows": [[...], ...]}`.
    Json,
    /// One JSON object per row, keyed by column name.
    Jsonl,
}

/// `krishiv sql --compute <name>`.
#[derive(Debug, clap::Args)]
pub struct SqlArgs {
    /// The statement to run.
    #[arg(
        short = 'e',
        long = "execute",
        value_name = "SQL",
        conflicts_with = "file"
    )]
    pub(crate) execute: Option<String>,
    /// Read the statement from a file (`-` is stdin).
    #[arg(short = 'f', long = "file", value_name = "PATH")]
    pub(crate) file: Option<std::path::PathBuf>,
    /// The compute the statement runs on (started when stopped). Default `KRISHIV_COMPUTE`.
    #[arg(short = 'c', long = "compute", value_name = "NAME")]
    pub(crate) compute: Option<String>,
    /// The workspace, by name or id. Default `KRISHIV_WORKSPACE`, else `default`.
    #[arg(short = 'w', long = "workspace", value_name = "NAME")]
    pub(crate) workspace: Option<String>,
    /// The profile (default `KRISHIV_PROFILE`, else `default`).
    #[arg(short = 'p', long)]
    pub(crate) profile: Option<String>,
    /// Output format.
    #[arg(short = 'o', long = "format", value_enum, default_value = "table")]
    pub(crate) format: Format,
    /// Errors as one JSON object on stderr.
    #[arg(long)]
    pub(crate) json: bool,
}

/// What `sql` reads from outside itself, passed in so tests control it.
pub(crate) struct SqlIo<'a> {
    /// The token store's environment.
    pub(crate) env: StoreEnv,
    /// `KRISHIV_COMPUTE`.
    pub(crate) compute: Option<String>,
    /// `KRISHIV_WORKSPACE`.
    pub(crate) workspace: Option<String>,
    /// Results.
    pub(crate) out: &'a mut dyn Write,
    /// Standard input (`-f -`).
    pub(crate) stdin: &'a mut dyn Read,
    /// Seconds to wait per request (tests make it 0).
    pub(crate) wait_seconds: u32,
}

impl std::fmt::Debug for SqlIo<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlIo")
            .field("env", &self.env)
            .field("compute", &self.compute)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

/// Runs `krishiv sql --compute`; the process exit code.
pub fn run_sql(args: &SqlArgs) -> i32 {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let mut stdin = std::io::stdin().lock();
    let mut io = SqlIo {
        env: StoreEnv::from_process(),
        compute: var("KRISHIV_COMPUTE"),
        workspace: var("KRISHIV_WORKSPACE"),
        out: &mut out,
        stdin: &mut stdin,
        wait_seconds: WAIT_SECONDS,
    };
    let result = sql(args, &mut io);
    api::finish(result, "sql", args.json, &mut err)
}

/// One page's columns and rows.
#[derive(Debug, Default)]
struct Rows {
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
}

/// `sql` over `io`.
pub(crate) fn sql(args: &SqlArgs, io: &mut SqlIo<'_>) -> Result<(), PlatformError> {
    let text = statement_text(args, io.stdin)?;
    let compute = args
        .compute
        .clone()
        .or_else(|| io.compute.clone())
        .ok_or_else(|| {
            PlatformError::Usage("name the compute: --compute <name> or KRISHIV_COMPUTE".to_owned())
        })?;
    let workspace = args
        .workspace
        .clone()
        .or_else(|| io.workspace.clone())
        .unwrap_or_else(|| "default".to_owned());
    let profile = profile_name(args.profile.as_deref());
    let (stored, _) = io.env.load(&profile)?.ok_or_else(|| {
        PlatformError::Auth(format!(
            "not signed in (profile `{profile}`); run `krishiv login https://<host>`"
        ))
    })?;
    let client = client_for(&stored.host)?.with_timeout(POLL_TIMEOUT);
    let token = stored.token.as_str();
    let ws = segment(&workspace);
    let base = format!("/api/v1/w/{ws}/statements");

    let body = json!({"text": text, "compute": compute, "wait_timeout": io.wait_seconds});
    let resp = client.send_with(
        "POST",
        &base,
        Some(token),
        Some(body.to_string().as_bytes()),
        &[("Idempotency-Key", &idempotency_key())],
    )?;
    let mut statement = answer(&client, &resp)?;
    let id = statement
        .get("id")
        .and_then(Value::as_str)
        .map(api::clean)
        .ok_or_else(|| missing(&base, "id"))?;
    let path = format!("{base}/{}", segment(&id));
    loop {
        match statement.get("state").and_then(Value::as_str) {
            Some("succeeded") => break,
            Some("failed") => return Err(failure(&id, &statement)),
            Some("cancelled") => {
                return Err(PlatformError::Statement(Box::new(StatementError {
                    id,
                    class: "CANCELLED".to_owned(),
                    sqlstate: None,
                    message: "the statement was cancelled".to_owned(),
                })));
            }
            // `pending`, `running`, or a state this client does not know yet (the enum is open): wait.
            Some(_) => {}
            None => return Err(missing(&path, "state")),
        }
        let resp = client.send(
            "GET",
            &format!("{path}?wait_timeout={}", io.wait_seconds),
            Some(token),
            None,
        )?;
        statement = answer(&client, &resp)?;
    }

    let mut rows = Rows::default();
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let url = match &page_token {
            None => format!("{path}/result"),
            Some(t) => format!("{path}/result?page_token={}", segment(t)),
        };
        let resp = client.send("GET", &url, Some(token), None)?;
        let page = answer(&client, &resp)?;
        if rows.columns.is_empty() {
            rows.columns = page
                .get("columns")
                .and_then(Value::as_array)
                .ok_or_else(|| missing(&url, "columns"))?
                .iter()
                .map(|c| {
                    c.get("name")
                        .and_then(Value::as_str)
                        .map_or_else(String::new, api::clean)
                })
                .collect();
        }
        let page_rows = page
            .get("rows")
            .and_then(Value::as_array)
            .ok_or_else(|| missing(&url, "rows"))?;
        for row in page_rows {
            rows.rows.push(row.as_array().cloned().unwrap_or_default());
        }
        page_token = page
            .get("next_page_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        if page_token.is_none() {
            break;
        }
    }
    if page_token.is_some() {
        return Err(PlatformError::Other(format!(
            "the result has more than {MAX_PAGES} pages; stopped reading"
        )));
    }
    print_rows(&rows, args.format, io.out);
    Ok(())
}

/// The statement from `-e`, `-f PATH` or `-f -`.
fn statement_text(args: &SqlArgs, stdin: &mut dyn Read) -> Result<String, PlatformError> {
    let text = match (&args.execute, &args.file) {
        (Some(text), _) => text.clone(),
        (None, Some(path)) if path.as_os_str() == "-" => {
            let mut s = String::new();
            stdin
                .read_to_string(&mut s)
                .map_err(|e| PlatformError::Other(format!("cannot read stdin: {e}")))?;
            s
        }
        (None, Some(path)) => std::fs::read_to_string(path)
            .map_err(|e| PlatformError::Usage(format!("cannot read {}: {e}", path.display())))?,
        (None, None) => {
            return Err(PlatformError::Usage(
                "give the statement: -e '<sql>' or -f <file>".to_owned(),
            ));
        }
    };
    if text.trim().is_empty() {
        return Err(PlatformError::Usage("the statement is empty".to_owned()));
    }
    Ok(text)
}

/// The JSON of a 2xx answer; a 401 or 403 is [`PlatformError::Auth`] with the way back in.
fn answer(client: &Client, resp: &crate::http::Response) -> Result<Value, PlatformError> {
    if matches!(resp.status, 401) {
        let e = ApiError::from_response(resp);
        return Err(PlatformError::Auth(format!(
            "{} refused the token ({}); run `krishiv login {}`",
            client.base().to_url(),
            e.message,
            client.base().to_url()
        )));
    }
    json_ok(resp)
}

/// A failed statement's error from its body.
fn failure(id: &str, statement: &Value) -> PlatformError {
    let err = statement.get("error");
    let field = |k: &str| {
        err.and_then(|e| e.get(k))
            .and_then(Value::as_str)
            .map(api::clean)
    };
    PlatformError::Statement(Box::new(StatementError {
        id: id.to_owned(),
        class: field("class").unwrap_or_else(|| "UNKNOWN".to_owned()),
        sqlstate: field("sqlstate"),
        message: field("message").unwrap_or_else(|| "the statement failed".to_owned()),
    }))
}

/// `text` percent-encoded as one path or query segment (RFC 3986 unreserved characters kept).
pub(crate) fn segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A key unique to this request, so a repeat after a lost answer does not run the statement twice.
fn idempotency_key() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("krishiv-cli-{:x}-{nanos:x}", std::process::id())
}

/// A value as a table or CSV cell: strings bare, null empty in CSV and `NULL` in a table, the rest as JSON.
fn cell(v: &Value, null: &str) -> String {
    match v {
        Value::Null => null.to_owned(),
        Value::String(s) => api::clean(s),
        other => other.to_string(),
    }
}

fn print_rows(rows: &Rows, format: Format, out: &mut dyn Write) {
    // A closed stdout (a pipe to `head`) ends the output; nothing else is to be done.
    let _ = match format {
        Format::Json => writeln!(
            out,
            "{}",
            json!({"columns": rows.columns, "rows": rows.rows})
        ),
        Format::Jsonl => rows.rows.iter().try_for_each(|row| {
            let obj: serde_json::Map<String, Value> = rows
                .columns
                .iter()
                .cloned()
                .zip(row.iter().cloned())
                .collect();
            writeln!(out, "{}", Value::Object(obj))
        }),
        Format::Csv => std::iter::once(rows.columns.iter().map(|c| csv(c)).collect::<Vec<_>>())
            .chain(
                rows.rows
                    .iter()
                    .map(|r| r.iter().map(|v| csv(&cell(v, ""))).collect()),
            )
            .try_for_each(|line| writeln!(out, "{}", line.join(","))),
        Format::Table => table(rows, out),
    };
}

fn csv(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

fn table(rows: &Rows, out: &mut dyn Write) -> std::io::Result<()> {
    let cells: Vec<Vec<String>> = rows
        .rows
        .iter()
        .map(|r| r.iter().map(|v| cell(v, "NULL")).collect())
        .collect();
    let mut widths: Vec<usize> = rows.columns.iter().map(|c| c.chars().count()).collect();
    for row in &cells {
        for (i, c) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(c.chars().count());
            }
        }
    }
    let line = |values: &[String]| {
        let mut s = String::from("|");
        for (i, w) in widths.iter().enumerate() {
            let v = values.get(i).map_or("", String::as_str);
            s.push_str(&format!(" {v:<w$} |"));
        }
        s
    };
    let rule = {
        let mut s = String::from("+");
        for w in &widths {
            s.push_str(&"-".repeat(w + 2));
            s.push('+');
        }
        s
    };
    writeln!(out, "{rule}")?;
    writeln!(out, "{}", line(&rows.columns))?;
    writeln!(out, "{rule}")?;
    for row in &cells {
        writeln!(out, "{}", line(row))?;
    }
    writeln!(out, "{rule}")?;
    let n = cells.len();
    writeln!(out, "{n} row{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{EXIT_AUTH, EXIT_FAILED, EXIT_NOT_FOUND, EXIT_USAGE};
    use crate::fake::{Fake, Reply};
    use crate::token_store::StoredToken;

    fn signed_in(dir: &std::path::Path, host: &str) -> StoreEnv {
        let env = StoreEnv {
            credentials: Some(dir.join("credentials.json")),
            ..StoreEnv::default()
        };
        env.save(
            "default",
            StoredToken {
                host: host.to_owned(),
                token: "kcli_t".to_owned(),
                expires_at: None,
            },
        )
        .unwrap();
        env
    }

    fn args(sql: &str) -> SqlArgs {
        SqlArgs {
            execute: Some(sql.to_owned()),
            file: None,
            compute: Some("main".to_owned()),
            workspace: None,
            profile: None,
            format: Format::Table,
            json: false,
        }
    }

    fn run_with(args: &SqlArgs, env: StoreEnv) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut stdin: &[u8] = b"";
        let mut io = SqlIo {
            env,
            compute: None,
            workspace: None,
            out: &mut out,
            stdin: &mut stdin,
            wait_seconds: 0,
        };
        let result = sql(args, &mut io);
        let code = api::finish(result, "sql", args.json, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn statement(state: &str) -> Reply {
        Reply::json(
            200,
            &json!({"id": "stmt_1", "state": state, "compute": "main",
                    "submitted_at": "2026-12-09T00:00:00Z"}),
        )
    }

    fn page(rows: &Value, next: Option<&str>) -> Reply {
        let mut body = json!({
            "columns": [{"name": "id", "type": "bigint", "nullable": false},
                        {"name": "name", "type": "string", "nullable": true}],
            "rows": rows,
            "limits": {"rows": 1000, "bytes": 1_048_576},
        });
        if let Some(t) = next {
            body["next_page_token"] = json!(t);
        }
        Reply::json(200, &body)
    }

    #[test]
    fn runs_polls_and_reads_every_page() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![
            statement("pending"),
            statement("running"),
            statement("succeeded"),
            page(&json!([[1, "a"]]), Some("c/2")),
            page(&json!([[2, null]]), None),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let (code, out, err) = run_with(&args("select 1"), env);
        assert_eq!(code, 0, "{err}");
        assert_eq!(
            out,
            "+----+------+\n| id | name |\n+----+------+\n| 1  | a    |\n| 2  | NULL |\n+----+------+\n2 rows\n"
        );
        let reqs = fake.requests();
        let lines: Vec<String> = reqs.iter().map(crate::fake::Request::line).collect();
        assert_eq!(
            lines,
            [
                "POST /api/v1/w/default/statements",
                "GET /api/v1/w/default/statements/stmt_1?wait_timeout=0",
                "GET /api/v1/w/default/statements/stmt_1?wait_timeout=0",
                "GET /api/v1/w/default/statements/stmt_1/result",
                "GET /api/v1/w/default/statements/stmt_1/result?page_token=c%2F2",
            ]
        );
        let body: Value = serde_json::from_str(&reqs[0].body).unwrap();
        assert_eq!(
            body,
            json!({"text": "select 1", "compute": "main", "wait_timeout": 0})
        );
        assert!(reqs.iter().all(|r| r.bearer.as_deref() == Some("kcli_t")));
    }

    #[test]
    fn formats_csv_json_and_jsonl() {
        for (format, want) in [
            (Format::Csv, "id,name\n1,\"a,b\"\n2,\n"),
            (
                Format::Json,
                "{\"columns\":[\"id\",\"name\"],\"rows\":[[1,\"a,b\"],[2,null]]}\n",
            ),
            (
                Format::Jsonl,
                "{\"id\":1,\"name\":\"a,b\"}\n{\"id\":2,\"name\":null}\n",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let fake = Fake::start(vec![
                statement("succeeded"),
                page(&json!([[1, "a,b"], [2, null]]), None),
            ]);
            let env = signed_in(dir.path(), &fake.url());
            let mut a = args("select 1");
            a.format = format;
            a.workspace = Some("sales team".to_owned());
            let (code, out, err) = run_with(&a, env);
            assert_eq!(code, 0, "{err}");
            assert_eq!(out, want, "{format:?}");
            assert_eq!(
                fake.requests()[0].line(),
                "POST /api/v1/w/sales%20team/statements"
            );
        }
    }

    #[test]
    fn a_failed_statement_exits_1_with_its_class() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![Reply::json(
            200,
            &json!({"id": "stmt_9", "state": "failed", "compute": "main",
                    "submitted_at": "2026-12-09T00:00:00Z",
                    "error": {"class": "TABLE_OR_VIEW_NOT_FOUND", "sqlstate": "42P01",
                              "message": "The table or view `t` cannot be found."}}),
        )]);
        let env = signed_in(dir.path(), &fake.url());
        let (code, out, err) = run_with(&args("select * from t"), env.clone());
        assert_eq!(code, EXIT_FAILED);
        assert_eq!(out, "");
        assert_eq!(
            err,
            "krishiv sql: [TABLE_OR_VIEW_NOT_FOUND] The table or view `t` cannot be found. \
             SQLSTATE: 42P01\nstatement: stmt_9\n"
        );

        let fake = Fake::start(vec![Reply::json(
            200,
            &json!({"id": "stmt_9", "state": "failed", "compute": "main",
                    "submitted_at": "2026-12-09T00:00:00Z",
                    "error": {"class": "TABLE_OR_VIEW_NOT_FOUND", "sqlstate": "42P01",
                              "message": "gone"}}),
        )]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select * from t");
        a.json = true;
        let (code, _, err) = run_with(&a, env);
        assert_eq!(code, EXIT_FAILED);
        let doc: Value = serde_json::from_str(err.trim()).unwrap();
        assert_eq!(
            doc,
            json!({"error": {"code": "statement_failed", "class": "TABLE_OR_VIEW_NOT_FOUND",
                             "sqlstate": "42P01", "message": "gone", "hint": null,
                             "request_id": null}})
        );
    }

    #[test]
    fn platform_errors_map_to_exit_codes() {
        for (status, code_want) in [(404, EXIT_NOT_FOUND), (409, 6), (429, 3), (403, EXIT_AUTH)] {
            let dir = tempfile::tempdir().unwrap();
            let fake = Fake::start(vec![
                Reply::json(
                    status,
                    &json!({"error": {"code": "x", "class": "KRISHIV_X", "message": "no",
                                      "support_id": "0123"}}),
                )
                .with_header("X-Request-Id", "0123"),
            ]);
            let env = signed_in(dir.path(), &fake.url());
            let mut a = args("select 1");
            a.json = true;
            let (code, _, err) = run_with(&a, env);
            assert_eq!(code, code_want, "{status}: {err}");
            let doc: Value = serde_json::from_str(err.trim()).unwrap();
            assert_eq!(doc["error"]["class"], "KRISHIV_X", "{status}");
            assert_eq!(doc["error"]["request_id"], "0123", "{status}");
        }
    }

    #[test]
    fn usage_and_sign_in_errors() {
        let dir = tempfile::tempdir().unwrap();
        let env = StoreEnv {
            credentials: Some(dir.path().join("none.json")),
            ..StoreEnv::default()
        };
        let mut a = args("select 1");
        a.compute = None;
        let (code, _, err) = run_with(&a, env.clone());
        assert_eq!(code, EXIT_USAGE, "{err}");
        assert!(err.contains("--compute"), "{err}");

        let mut a = args("  ");
        a.json = true;
        let (code, _, err) = run_with(&a, env.clone());
        assert_eq!(code, EXIT_USAGE);
        let doc: Value = serde_json::from_str(err.trim()).unwrap();
        assert_eq!(doc["error"]["code"], "usage");

        let (code, _, err) = run_with(&args("select 1"), env);
        assert_eq!(code, EXIT_AUTH, "{err}");
        assert!(err.contains("krishiv login"), "{err}");
    }

    #[test]
    fn segment_encodes_reserved_characters() {
        assert_eq!(segment("ws_1-a.b~"), "ws_1-a.b~");
        assert_eq!(segment("a b/c:d%"), "a%20b%2Fc%3Ad%25");
        assert_eq!(segment("é"), "%C3%A9");
    }
}
