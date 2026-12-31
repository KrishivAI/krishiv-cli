// SPDX-License-Identifier: Apache-2.0
//! `krishiv connection`: the workspace's connections to databases, testing them and rotating their passwords.

use std::io::{IsTerminal, Write};

use serde_json::{Map, Value, json};

use crate::api::{self, PlatformError};
use crate::compute::{Run, ended, why};
use crate::duration::seconds;
use crate::password::{Ask, Terminal};
use crate::routes::{Routes, table, text};
use crate::sql::segment;
use crate::token_store::StoreEnv;

/// `krishiv connection`.
#[derive(Debug, clap::Args)]
pub struct ConnectionArgs {
    #[command(subcommand)]
    pub(crate) command: ConnectionCommand,
    /// The workspace (default `KRISHIV_WORKSPACE`).
    #[arg(short = 'w', long, global = true)]
    pub(crate) workspace: Option<String>,
    /// The profile (default `KRISHIV_PROFILE`, else `default`).
    #[arg(short = 'p', long, global = true)]
    pub(crate) profile: Option<String>,
    /// Output format (default `table`).
    #[arg(short = 'o', long, value_enum, global = true)]
    pub(crate) format: Option<Format>,
    /// Print JSON, equal to `-o json`; errors as one JSON object on stderr.
    #[arg(long, conflicts_with = "format", global = true)]
    pub(crate) json: bool,
}

impl ConnectionArgs {
    fn as_json(&self) -> bool {
        self.json || self.format == Some(Format::Json)
    }
}

/// How the output is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Format {
    /// Lines to read.
    Table,
    /// One JSON document.
    Json,
}

/// What to do with connections.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum ConnectionCommand {
    /// List the connections you can see.
    List,
    /// Create a connection to a PostgreSQL database.
    Create(Box<Create>),
    /// Test a connection and wait for the result; exits 0 only when the test passed.
    Test {
        /// Its name or id (`con_...`).
        name: String,
        #[command(flatten)]
        wait: Wait,
    },
    /// Give a connection its user's new password. It is saved only when a test with it passed.
    ///
    /// Change the user's password in the database first. Exits 0 only when the new password was saved.
    Rotate {
        /// Its name or id (`con_...`).
        name: String,
        /// Read the new password from standard input in place of the terminal.
        #[arg(long)]
        password_stdin: bool,
        #[command(flatten)]
        wait: Wait,
    },
}

/// `krishiv connection create`.
#[derive(Debug, clap::Args)]
pub(crate) struct Create {
    /// Its name.
    name: String,
    /// The server's name or IP address.
    #[arg(long)]
    host: String,
    /// The port (default: the platform's, 5432).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// The database.
    #[arg(long)]
    database: String,
    /// The user to sign in as.
    #[arg(long)]
    user: String,
    /// How the server's certificate is checked: `verify-full` or `verify-ca` (default: the platform's, `verify-full`).
    #[arg(long, value_name = "MODE")]
    tls: Option<String>,
    /// Another option of the connection, such as `read.max_sessions=8`. Can be given more than once. Never a password.
    #[arg(long = "option", value_name = "NAME=VALUE", value_parser = option)]
    options: Vec<(String, Value)>,
    #[command(flatten)]
    password: PasswordFrom,
    /// Read the password of `--new-secret` from standard input in place of the terminal.
    #[arg(long, conflicts_with = "secret")]
    password_stdin: bool,
    /// The existing secret with the password for change data capture, when that is another user's.
    #[arg(long, value_name = "CATALOG.SCHEMA.NAME")]
    replication_secret: Option<String>,
}

/// The secret that holds the password.
#[derive(Debug, clap::Args)]
#[group(required = true, multiple = false)]
pub(crate) struct PasswordFrom {
    /// Ask for the password and store it as this new secret.
    #[arg(long, value_name = "CATALOG.SCHEMA.NAME", value_parser = full_name)]
    new_secret: Option<FullName>,
    /// Use the password in this secret, which exists.
    #[arg(long, value_name = "CATALOG.SCHEMA.NAME")]
    secret: Option<String>,
}

/// How long to wait.
#[derive(Debug, clap::Args)]
pub(crate) struct Wait {
    /// Give up waiting after this long and exit 1; the platform goes on.
    #[arg(long, value_parser = seconds, default_value = "2m", value_name = "DURATION")]
    timeout: u64,
}

/// The three parts of a secret's full name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FullName {
    catalog: String,
    schema: String,
    name: String,
}

/// `catalog.schema.name`; a part with other characters than a name's stands in backticks, as in SQL.
fn full_name(text: &str) -> Result<FullName, String> {
    let wrong = || {
        "give the secret's full name, `catalog.schema.name`; a part with a dot in it stands in backticks"
            .to_owned()
    };
    let mut parts = Vec::new();
    let mut rest = text;
    loop {
        let (part, after) = if let Some(quoted) = rest.strip_prefix('`') {
            let mut part = String::new();
            let mut left = quoted;
            loop {
                let (head, tail) = left.split_once('`').ok_or_else(wrong)?;
                part.push_str(head);
                match tail.strip_prefix('`') {
                    Some(more) => {
                        part.push('`');
                        left = more;
                    }
                    None => break (part, tail),
                }
            }
        } else {
            let end = rest.find('.').unwrap_or(rest.len());
            let (part, after) = rest.split_at(end);
            if part.contains('`') {
                return Err(wrong());
            }
            (part.to_owned(), after)
        };
        if part.is_empty() {
            return Err(wrong());
        }
        parts.push(part);
        if after.is_empty() {
            break;
        }
        rest = after.strip_prefix('.').ok_or_else(wrong)?;
    }
    match <[String; 3]>::try_from(parts) {
        Ok([catalog, schema, name]) => Ok(FullName {
            catalog,
            schema,
            name,
        }),
        Err(_) => Err(wrong()),
    }
}

/// `NAME=VALUE`: a whole number, `true` and `false` as such, everything else as text.
fn option(text: &str) -> Result<(String, Value), String> {
    let (name, value) = text
        .split_once('=')
        .filter(|(name, _)| !name.is_empty())
        .ok_or("write it as NAME=VALUE")?;
    let value = match value {
        "true" => json!(true),
        "false" => json!(false),
        _ => value
            .parse::<i64>()
            .map_or_else(|_| json!(value), |n| json!(n)),
    };
    Ok((name.to_owned(), value))
}

impl Create {
    /// The request's `options`.
    fn options(&self) -> Result<Value, PlatformError> {
        let mut options = Map::new();
        options.insert("host".to_owned(), json!(self.host));
        options.insert("database".to_owned(), json!(self.database));
        options.insert("user".to_owned(), json!(self.user));
        if let Some(port) = self.port {
            options.insert("port".to_owned(), json!(port));
        }
        if let Some(tls) = &self.tls {
            options.insert("tls".to_owned(), json!(tls));
        }
        for (name, value) in &self.options {
            if options.insert(name.clone(), value.clone()).is_some() {
                return Err(PlatformError::Usage(format!(
                    "the option `{name}` is given twice"
                )));
            }
        }
        Ok(Value::Object(options))
    }
}

/// Runs `krishiv connection`; the process exit code.
pub fn run_connection(args: &ConnectionArgs) -> i32 {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr();
    let mut prompt = std::io::stderr();
    let mut stdin = std::io::stdin().lock();
    // The echo can be hidden on Unix only.
    let terminal = cfg!(unix) && stdin.is_terminal();
    let progress = stdin.is_terminal() && std::io::stdout().is_terminal();
    let workspace = std::env::var("KRISHIV_WORKSPACE")
        .ok()
        .filter(|v| !v.is_empty());
    let mut left = None;
    let result = connection(
        args,
        workspace.as_deref(),
        &StoreEnv::from_process(),
        &mut Io {
            ask: Ask {
                terminal,
                input: &mut stdin,
                prompt: &mut prompt,
                echo: &mut Terminal,
            },
            progress,
            left: &mut left,
            out: &mut out,
        },
    );
    finish(result, left.as_deref(), args.as_json(), &mut err)
}

/// [`api::finish`] that also names the secret `left` which `create` stored before it failed: as `secret` in the JSON
/// error, else on a line of its own.
fn finish(
    result: Result<(), PlatformError>,
    left: Option<&str>,
    json: bool,
    err: &mut dyn Write,
) -> i32 {
    let (Err(e), Some(secret)) = (&result, left) else {
        return api::finish(result, "connection", json, err);
    };
    let secret = api::clean(secret);
    if json {
        let mut doc = e.to_json();
        doc["error"]["secret"] = json!(secret);
        // A closed stderr leaves only the exit code to report the failure.
        let _ = writeln!(err, "{doc}");
        return e.exit_code();
    }
    let code = api::finish(result, "connection", json, err);
    let _ = writeln!(
        err,
        "the password is stored in the secret {secret}, which stays: use it with --secret in place of --new-secret, or \
         drop it"
    );
    code
}

/// What the command reads and writes.
pub(crate) struct Io<'a> {
    ask: Ask<'a>,
    /// Whether to say what is being waited for.
    progress: bool,
    /// The full name of the secret that was stored, once it is.
    left: &'a mut Option<String>,
    out: &'a mut dyn Write,
}

/// `connection` over `env`.
pub(crate) fn connection(
    args: &ConnectionArgs,
    default_workspace: Option<&str>,
    env: &StoreEnv,
    io: &mut Io<'_>,
) -> Result<(), PlatformError> {
    // What is wrong with the command line itself is said before anything is asked of the platform.
    let mut options = Value::Null;
    match &args.command {
        ConnectionCommand::Create(new) => {
            options = new.options()?;
            if new.password.new_secret.is_some() {
                io.ask.ready(new.password_stdin)?;
            }
        }
        ConnectionCommand::Rotate { password_stdin, .. } => io.ask.ready(*password_stdin)?,
        ConnectionCommand::List | ConnectionCommand::Test { .. } => {}
    }
    let workspace = args
        .workspace
        .as_deref()
        .or(default_workspace)
        .ok_or_else(|| {
            PlatformError::Usage(
                "name a workspace with --workspace or KRISHIV_WORKSPACE".to_owned(),
            )
        })?;
    let s = Routes::open(args.profile.as_deref(), env)?;
    let place = Place {
        ws: format!("/api/v1/w/{}", segment(&s.workspace(workspace)?)),
        s,
        json: args.as_json(),
        named: args.workspace.clone(),
    };
    match &args.command {
        ConnectionCommand::List => {
            let all = place.s.list(&format!("{}/connections", place.ws))?;
            list(io.out, place.json, &all);
            Ok(())
        }
        ConnectionCommand::Create(new) => place.create(new, &options, io),
        ConnectionCommand::Test { name, wait } => place.test(name, wait, io),
        ConnectionCommand::Rotate {
            name,
            password_stdin,
            wait,
        } => place.rotate(name, *password_stdin, wait, io),
    }
}

fn list(out: &mut dyn Write, json_output: bool, all: &[Value]) {
    if json_output {
        let _ = writeln!(out, "{}", json!({"items": all}));
        return;
    }
    let rows: Vec<Vec<String>> = all
        .iter()
        .map(|c| {
            vec![
                text(c, "name"),
                text(c, "kind"),
                server(c),
                text(&c["options"], "database"),
                text(c, "id"),
            ]
        })
        .collect();
    table(out, &["NAME", "KIND", "SERVER", "DATABASE", "ID"], &rows);
}

/// The host and the port of the connection `c`.
fn server(c: &Value) -> String {
    let host = text(&c["options"], "host");
    match c["options"]["port"].as_u64() {
        Some(port) if host.contains(':') => format!("[{host}]:{port}"),
        Some(port) => format!("{host}:{port}"),
        None => host,
    }
}

/// The one of `all` with the name `name`: as written, else the only one that differs in case alone.
fn named<'a>(all: &'a [Value], name: &str, what: &str) -> Result<&'a Value, PlatformError> {
    let of = |v: &'a Value| v.get("name").and_then(Value::as_str);
    if let Some(exact) = all.iter().find(|v| of(v) == Some(name)) {
        return Ok(exact);
    }
    let lower = name.to_lowercase();
    let mut close = all
        .iter()
        .filter(|v| of(v).is_some_and(|n| n.to_lowercase() == lower));
    match (close.next(), close.next()) {
        (Some(only), None) => Ok(only),
        _ => Err(PlatformError::NotFound(format!(
            "no {what} named `{}` that you can see",
            api::clean(name)
        ))),
    }
}

fn id_of(value: &Value, what: &str) -> Result<String, PlatformError> {
    value
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| api::missing(what, "id"))
}

/// A workspace of a platform.
struct Place {
    s: Routes,
    /// The workspace's path.
    ws: String,
    json: bool,
    /// The workspace as `--workspace` names it.
    named: Option<String>,
}

impl Place {
    /// The connection `name`, by its id or its name, and its path.
    fn find(&self, name: &str) -> Result<(Value, String), PlatformError> {
        let base = format!("{}/connections", self.ws);
        if name.starts_with("con_") {
            // A connection may have such a name too, so an id that is none is looked up as a name.
            match self.s.get(&format!("{base}/{}", segment(name))) {
                Err(PlatformError::Api(e)) if matches!(e.status, 400 | 404) => {}
                found => return found.map(|c| (c, format!("{base}/{}", segment(name)))),
            }
        }
        let all = self.s.list(&base)?;
        let found = named(&all, name, "connection")?;
        let path = format!("{base}/{}", segment(&id_of(found, "connections")?));
        Ok((found.clone(), path))
    }

    fn create(&self, new: &Create, options: &Value, io: &mut Io<'_>) -> Result<(), PlatformError> {
        let secret = match (&new.password.new_secret, &new.password.secret) {
            (Some(full), _) => {
                let schema = self.schema(full)?;
                let question = format!(
                    "Password of {} at {}",
                    api::clean(&new.user),
                    api::clean(&new.host)
                );
                let value = io.ask.password(&question, new.password_stdin)?;
                let stored = self.s.post(
                    &format!("{}/secrets", self.ws),
                    Some(&json!({"schema_id": schema, "name": full.name, "value": value})),
                )?;
                let name = stored
                    .get("full_name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| api::missing("secrets", "full_name"))?;
                *io.left = Some(name.to_owned());
                name.to_owned()
            }
            (None, Some(name)) => name.clone(),
            (None, None) => {
                return Err(PlatformError::Usage(
                    "add --new-secret or --secret".to_owned(),
                ));
            }
        };
        let mut secrets = json!({"password": secret});
        if let Some(name) = &new.replication_secret {
            secrets["replication_password"] = json!(name);
        }
        let c = self.s.post(
            &format!("{}/connections", self.ws),
            Some(&json!({
                "name": new.name,
                "kind": "postgres",
                "options": options,
                "secret_refs": secrets,
            })),
        )?;
        if self.json {
            let _ = writeln!(io.out, "{c}");
        } else {
            let name = text(&c, "name");
            let _ = writeln!(io.out, "created {name} ({})", server(&c));
            let mut next = format!(
                "krishiv connection test {}",
                crate::platform::shell_word(&name)
            );
            if let Some(workspace) = &self.named {
                next.push_str(" -w ");
                next.push_str(&crate::platform::shell_word(&api::clean(workspace)));
            }
            let _ = writeln!(io.out, "test it with: {next}");
        }
        Ok(())
    }

    /// The id of the schema `full` is in.
    fn schema(&self, full: &FullName) -> Result<String, PlatformError> {
        let base = format!("{}/catalogs", self.ws);
        let catalogs = self.s.list(&base)?;
        let catalog = id_of(named(&catalogs, &full.catalog, "catalog")?, "catalogs")?;
        let schemas = self
            .s
            .list(&format!("{base}/{}/schemas", segment(&catalog)))?;
        id_of(named(&schemas, &full.schema, "schema")?, "schemas")
    }

    fn test(&self, name: &str, wait: &Wait, io: &mut Io<'_>) -> Result<(), PlatformError> {
        let (c, path) = self.find(name)?;
        let run = self.run(format!("test of {}", text(&c, "name")), io);
        let op = self.s.post(&format!("{path}:test"), Some(&json!({})))?;
        let op = run.wait(op, wait.timeout, io.out)?;
        self.report(&run.what, &op, io.out)
    }

    fn rotate(
        &self,
        name: &str,
        from_stdin: bool,
        wait: &Wait,
        io: &mut Io<'_>,
    ) -> Result<(), PlatformError> {
        let (c, path) = self.find(name)?;
        let version = c
            .get("version")
            .and_then(Value::as_u64)
            .ok_or_else(|| api::missing("connections", "version"))?;
        // The test sends the password to the server that is read here and shown, and to no other: `version` is of this
        // reading. Once it is saved, reads send it to the replica too.
        let mut at = server(&c);
        if c["options"]["read.replica_host"].is_string() {
            at.push_str(" and its replica ");
            at.push_str(&text(&c["options"], "read.replica_host"));
        }
        let question = format!(
            "New password of {} at {at} (connection {})",
            text(&c["options"], "user"),
            text(&c, "name")
        );
        let value = io.ask.password(&question, from_stdin)?;
        let run = self.run(format!("rotation of {}", text(&c, "name")), io);
        let begun = self
            .s
            .post_if(&format!("{path}:rotate"), &json!({"value": value}), version)?;
        let shared: Vec<Value> = begun["shared_with"].as_array().cloned().unwrap_or_default();
        let others = begun["shared_with_others"].as_u64().unwrap_or(0);
        // Ctrl-C ends the command at once and not the rotation, so its operation is named before the wait. A script that
        // asked for JSON finds nothing but the error on standard error.
        if !ended(&begun) && (!self.json || io.ask.terminal) {
            let _ = writeln!(
                io.ask.prompt,
                "{} goes on as operation {} if this command is stopped",
                run.what,
                text(&begun, "id")
            );
        }
        let mut op = match run.wait(begun.clone(), wait.timeout, io.out) {
            Ok(op) => op,
            Err(e) => {
                // The rotation goes on, so its operation is named whatever ended the wait.
                if self.json {
                    let _ = writeln!(io.out, "{begun}");
                } else {
                    let _ = writeln!(
                        io.out,
                        "the rotation may still save the new password: see operation {}",
                        text(&begun, "id")
                    );
                }
                return Err(e);
            }
        };
        if let Some(op) = op.as_object_mut() {
            // Only the first answer has them.
            op.insert("shared_with".to_owned(), json!(shared));
            op.insert("shared_with_others".to_owned(), json!(others));
        }
        let result = self.report(&run.what, &op, io.out);
        if self.json {
            return result;
        }
        if let Err(PlatformError::Other(why)) = result {
            return Err(PlatformError::Other(format!(
                "{why}\nthe new password was not saved"
            )));
        }
        result?;
        let mut also: Vec<String> = shared
            .iter()
            .filter_map(Value::as_str)
            .map(api::clean)
            .collect();
        if others > 0 {
            also.push(format!(
                "{others} that you cannot see or that are not named"
            ));
        }
        if !also.is_empty() {
            let _ = writeln!(
                io.out,
                "other connections with the same secret have the new password too, untested: {}",
                also.join(", ")
            );
        }
        Ok(())
    }

    fn run(&self, what: String, io: &Io<'_>) -> Run<'_> {
        Run {
            s: &self.s,
            ws: &self.ws,
            what,
            progress: io.progress && !self.json,
            json: self.json,
        }
    }

    /// Writes how `op` ended; an error unless it succeeded. With JSON the operation is written in both cases, because
    /// it says which check failed.
    fn report(&self, what: &str, op: &Value, out: &mut dyn Write) -> Result<(), PlatformError> {
        let state = text(op, "state");
        if self.json {
            let _ = writeln!(out, "{op}");
        } else {
            for check in op["progress"]["checks"].as_array().into_iter().flatten() {
                show(check, state == "succeeded", out);
            }
        }
        if state != "succeeded" {
            let mut line = why(what, &state, &text(op, "id"), op);
            if op["error"]["hint"].is_string() {
                line.push_str("\nhint: ");
                line.push_str(&text(&op["error"], "hint"));
            }
            return Err(PlatformError::Other(line));
        }
        if !self.json {
            let _ = writeln!(out, "{what}: passed ({})", text(op, "id"));
        }
        Ok(())
    }
}

/// One check of a test: its result and its name, and for one that failed the reason and what to do. One that failed
/// in a test that `passed` only informs.
fn show(check: &Value, passed: bool, out: &mut dyn Write) {
    let result = text(check, "result").replace('_', " ");
    let _ = write!(out, "{result:<8} {}", text(check, "name"));
    if passed && result == "failed" {
        let _ = write!(out, " (not needed to pass)");
    }
    if check["message"].is_string() {
        let _ = write!(out, ": {}", text(check, "message"));
    }
    if check["sqlstate"].is_string() {
        let _ = write!(out, " SQLSTATE: {}", text(check, "sqlstate"));
    }
    let _ = writeln!(out);
    if check["fix"].is_string() {
        let _ = writeln!(out, "         fix: {}", text(check, "fix"));
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::fake::{Fake, Reply, Request};
    use crate::password::Echo;
    use crate::testing::{list, ok, signed_in};

    const WS: &str = "ws_01jde6x3rgf8xsrbaebxn7q34x";
    const CON: &str = "con_01jde6x3rgf8xsrbaebxn7q34x";
    const NEW: &str = "create shop --host db.example.com --database shop --user app";

    #[derive(Debug, clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: ConnectionArgs,
    }

    struct NoEcho;

    impl Echo for NoEcho {
        fn off(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn on(&mut self) {}
    }

    /// What one command did.
    struct Did {
        out: String,
        err: String,
        prompt: String,
        code: i32,
        requests: Vec<Request>,
    }

    impl Did {
        fn lines(&self) -> Vec<String> {
            let prefix = format!("/api/v1/w/{WS}/");
            self.requests
                .iter()
                .map(|r| r.line().replace(&prefix, "").replace(CON, "CON"))
                .collect()
        }

        fn body(&self, at: usize) -> Value {
            serde_json::from_str(&self.requests[at].body).unwrap()
        }
    }

    fn typed(words: &str, terminal: bool, input: &str, replies: Vec<Reply>) -> Did {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(replies);
        let env = signed_in(dir.path(), &fake.url());
        let args = Cli::parse_from(std::iter::once("connection").chain(words.split(' '))).args;
        let (mut input, mut out, mut err) = (input.as_bytes(), Vec::new(), Vec::new());
        let (mut prompt, mut left) = (Vec::new(), None);
        let result = connection(
            &args,
            Some(WS),
            &env,
            &mut Io {
                ask: Ask {
                    terminal,
                    input: &mut input,
                    prompt: &mut prompt,
                    echo: &mut NoEcho,
                },
                progress: false,
                left: &mut left,
                out: &mut out,
            },
        );
        let code = finish(result, left.as_deref(), args.as_json(), &mut err);
        Did {
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            prompt: String::from_utf8(prompt).unwrap(),
            code,
            requests: fake.requests(),
        }
    }

    fn run(words: &str, replies: Vec<Reply>) -> Did {
        typed(words, false, "", replies)
    }

    fn shop() -> Value {
        json!({
            "id": CON, "name": "shop", "kind": "postgres", "version": 3, "owner": "usr_1",
            "created_at": "2027-01-01T00:00:00Z", "secret_refs": {"password": "main.ops.shop_pw"},
            "options": {"host": "db.example.com", "port": 5432, "database": "shop", "user": "app"},
        })
    }

    fn op(state: &str, more: Value) -> Reply {
        let mut op = json!({"id": "op_1", "kind": "connection.test", "state": state,
            "target": {"type": "connection", "id": CON}, "created_at": "2027-01-01T00:00:00Z"});
        for (key, value) in more.as_object().into_iter().flatten() {
            op[key] = value.clone();
        }
        ok(&op)
    }

    fn refused(status: u16, class: &str) -> Reply {
        Reply::json(
            status,
            &json!({"error": {"code": "conflict", "class": class, "message": "no"}}),
        )
    }

    fn places() -> Vec<Reply> {
        vec![
            list(&[json!({"id": "cat_1", "name": "main"})]),
            list(&[
                json!({"id": "sch_0", "name": "other"}),
                json!({"id": "sch_1", "name": "Ops"}),
            ]),
        ]
    }

    fn stored() -> Reply {
        Reply::json(
            201,
            &json!({"id": "sec_1", "full_name": "main.Ops.shop_pw"}),
        )
    }

    #[test]
    fn a_new_secret_is_stored_first_and_the_connection_names_it() {
        let mut replies = places();
        replies.extend([stored(), Reply::json(201, &shop())]);
        let words = format!(
            "{NEW} --port 6432 --tls verify-ca --option read.max_sessions=8 --option read.parallel_on_primary=true \
             --option read.replica_host=10.0.0.7 --new-secret main.ops.shop_pw"
        );
        let did = typed(&words, true, "hunter2\n", replies);
        assert_eq!((did.code, did.err.as_str()), (0, ""));
        assert_eq!(
            did.lines(),
            [
                "GET catalogs?page_size=1000",
                "GET catalogs/cat_1/schemas?page_size=1000",
                "POST secrets",
                "POST connections",
            ]
        );
        assert_eq!(
            did.body(2),
            json!({"schema_id": "sch_1", "name": "shop_pw", "value": "hunter2"})
        );
        assert_eq!(
            did.body(3),
            json!({
                "name": "shop", "kind": "postgres", "secret_refs": {"password": "main.Ops.shop_pw"},
                "options": {"host": "db.example.com", "database": "shop", "user": "app", "port": 6432,
                    "tls": "verify-ca", "read.max_sessions": 8, "read.parallel_on_primary": true,
                    "read.replica_host": "10.0.0.7"},
            })
        );
        assert_eq!(did.prompt, "Password of app at db.example.com: \n");
        assert_eq!(
            did.out,
            "created shop (db.example.com:5432)\ntest it with: krishiv connection test shop\n"
        );

        let mut named = shop();
        named["name"] = json!("the shop's");
        let did = run(
            &format!("{NEW} --secret a.b.c -w {WS}"),
            vec![Reply::json(201, &named)],
        );
        assert!(
            did.out
                .ends_with(&format!(" test 'the shop'\\''s' -w {WS}\n")),
            "{}",
            did.out
        );
    }

    #[test]
    fn a_refused_connection_says_which_secret_stays() {
        let run = |json: &str| {
            let mut replies = places();
            replies.extend([stored(), refused(409, "KRISHIV_CONNECTION_EXISTS")]);
            let words = format!("{NEW} --new-secret main.ops.shop_pw --password-stdin{json}");
            typed(&words, false, "hunter2", replies)
        };
        let did = run("");
        assert_eq!(did.code, 6);
        assert!(did.err.contains("KRISHIV_CONNECTION_EXISTS"), "{}", did.err);
        assert!(
            did.err.contains("stored in the secret main.Ops.shop_pw"),
            "{}",
            did.err
        );
        let did = run(" -o json");
        assert_eq!((did.code, did.out.as_str()), (6, ""));
        let doc: Value = serde_json::from_str(&did.err).unwrap();
        assert_eq!(doc["error"]["secret"], "main.Ops.shop_pw");
        assert!(!did.err.contains("hunter2"));
    }

    #[test]
    fn a_refused_secret_ends_the_command_and_none_is_left() {
        let mut replies = places();
        replies.push(refused(409, "KRISHIV_SECRET_EXISTS"));
        let words = format!("{NEW} --new-secret main.ops.shop_pw --password-stdin");
        let did = typed(&words, false, "hunter2\n", replies);
        assert_eq!((did.code, did.requests.len()), (6, 3));
        assert!(!did.err.contains("stays"), "{}", did.err);
    }

    #[test]
    fn an_existing_secret_needs_no_password() {
        let did = run(
            &format!("{NEW} --secret main.ops.shop_pw --replication-secret main.ops.cdc"),
            vec![Reply::json(201, &shop())],
        );
        assert_eq!(
            (did.code, did.lines()),
            (0, vec!["POST connections".to_owned()])
        );
        assert_eq!(
            did.body(0)["secret_refs"],
            json!({"password": "main.ops.shop_pw", "replication_password": "main.ops.cdc"})
        );
    }

    #[test]
    fn what_is_wrong_on_the_command_line_sends_nothing() {
        for words in [
            format!("{NEW} --new-secret main.ops.shop_pw"),
            format!("{NEW} --secret a.b.c --option host=evil.example.com"),
            "rotate shop".to_owned(),
        ] {
            let did = run(&words, vec![]);
            assert_eq!((did.code, did.requests.len()), (2, 0), "{words}");
        }
        for words in [
            NEW.to_owned(),
            format!("{NEW} --secret a.b.c --new-secret a.b.d"),
            format!("{NEW} --secret a.b.c --password-stdin"),
            format!("{NEW} --new-secret a.b"),
            format!("{NEW} --secret a.b.c --port 0"),
            format!("{NEW} --secret a.b.c --option x"),
            format!("{NEW} --secret a.b.c --password hunter2"),
            "list --json -o table".to_owned(),
        ] {
            let words = std::iter::once("connection").chain(words.split(' '));
            assert!(Cli::try_parse_from(words.clone()).is_err(), "{words:?}");
        }
    }

    #[test]
    fn full_names_are_read_as_in_sql() {
        let parts = |text| full_name(text).map(|f| [f.catalog, f.schema, f.name]);
        assert_eq!(parts("a.b.c").unwrap(), ["a", "b", "c"]);
        assert_eq!(parts("`a.x`.b.`c``d`").unwrap(), ["a.x", "b", "c`d"]);
        for wrong in [
            "", "a", "a.b", "a.b.c.d", "a..c", "a.b.", ".b.c", "`a.b.c", "`a`x.b.c", "a`.b.c",
            "``.b.c",
        ] {
            assert!(parts(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_test_passes_only_when_the_operation_succeeded() {
        let checks = |login: Value| json!({"progress": {"checks": [{"name": "reach", "result": "passed"}, login]}});
        let did = run(
            "test SHOP",
            vec![
                list(&[shop()]),
                op("pending", json!({})),
                op(
                    "succeeded",
                    checks(json!({"name": "login", "result": "passed"})),
                ),
            ],
        );
        assert_eq!(did.code, 0, "{}", did.err);
        assert_eq!(
            did.lines()[..2],
            [
                "GET connections?page_size=1000",
                "POST connections/CON:test"
            ]
        );
        assert!(did.lines()[2].starts_with("GET operations/op_1?wait_seconds="));
        assert_eq!(
            did.out,
            "passed   reach\npassed   login\ntest of shop: passed (op_1)\n"
        );

        let mut failed = checks(
            json!({"name": "login", "result": "failed", "sqlstate": "28P01",
            "message": "The password is wrong.", "fix": "Rotate it."}),
        );
        failed["error"] = json!({"class": "KRISHIV_CONNECTION_TEST_FAILED", "message": "The password is wrong.",
            "hint": "Rotate it."});
        for (state, flag) in [("failed", ""), ("failed", " --json"), ("cancelled", "")] {
            let did = run(
                &format!("test shop{flag}"),
                vec![list(&[shop()]), op(state, failed.clone())],
            );
            assert_eq!(did.code, 1);
            assert!(
                did.err.contains("KRISHIV_CONNECTION_TEST_FAILED"),
                "{}",
                did.err
            );
            if flag.is_empty() {
                assert_eq!(
                    did.out,
                    "passed   reach\nfailed   login: The password is wrong. SQLSTATE: 28P01\n         fix: Rotate it.\n"
                );
                assert!(did.err.contains("\nhint: Rotate it."), "{}", did.err);
            } else {
                let doc: Value = serde_json::from_str(&did.out).unwrap();
                assert_eq!(doc["progress"]["checks"][1]["result"], "failed");
            }
        }
    }

    #[test]
    fn a_test_that_does_not_end_in_time_fails() {
        let did = run(
            "test shop --timeout 0s",
            vec![list(&[shop()]), op("running", json!({}))],
        );
        assert_eq!(did.code, 1);
        assert!(did.err.contains("goes on as operation op_1"), "{}", did.err);
    }

    #[test]
    fn a_rotation_names_the_version_it_read_and_the_other_connections() {
        let begun = json!({"shared_with": ["shop_copy"], "shared_with_others": 2});
        let did = typed(
            "rotate shop",
            true,
            "n3w\n",
            vec![
                list(&[shop()]),
                op("pending", begun.clone()),
                op("succeeded", json!({})),
            ],
        );
        assert_eq!(did.code, 0, "{}", did.err);
        assert_eq!(did.lines()[1], "POST connections/CON:rotate");
        assert_eq!(did.requests[1].if_match.as_deref(), Some("\"3\""));
        assert_eq!(did.body(1), json!({"value": "n3w"}));
        assert_eq!(
            did.prompt,
            "New password of app at db.example.com:5432 (connection shop): \n\
             rotation of shop goes on as operation op_1 if this command is stopped\n"
        );
        assert!(
            did.out.contains("untested: shop_copy, 2 that"),
            "{}",
            did.out
        );

        let did = typed(
            &format!("rotate {CON} --password-stdin -o json"),
            false,
            "n3w\n",
            vec![
                ok(&shop()),
                op("pending", begun),
                op("succeeded", json!({})),
            ],
        );
        assert_eq!(did.lines()[0], "GET connections/CON");
        let doc: Value = serde_json::from_str(&did.out).unwrap();
        assert_eq!(doc["shared_with"], json!(["shop_copy"]));
        assert_eq!(doc["shared_with_others"], 2);
    }

    #[test]
    fn a_rotation_names_the_replica_that_gets_the_password_too() {
        let mut shop = shop();
        shop["options"]["read.replica_host"] = json!("10.0.0.7");
        let did = typed(
            "rotate shop",
            true,
            "n3w\n",
            vec![list(&[shop]), op("succeeded", json!({}))],
        );
        assert_eq!(did.code, 0, "{}", did.err);
        assert_eq!(
            did.prompt,
            "New password of app at db.example.com:5432 and its replica 10.0.0.7 (connection shop): \n"
        );
    }

    #[test]
    fn a_rotation_that_is_not_waited_for_names_its_operation() {
        let begun = || op("pending", json!({"shared_with": ["shop_copy"]}));
        for (more, polled) in [(" --timeout 0s", false), ("", true)] {
            for flag in ["", " --json"] {
                let mut replies = vec![list(&[shop()]), begun()];
                if polled {
                    replies.push(refused(404, "KRISHIV_NO_SUCH_OPERATION"));
                }
                let did = typed(
                    &format!("rotate shop --password-stdin{more}{flag}"),
                    false,
                    "n3w",
                    replies,
                );
                assert_ne!(did.code, 0);
                // Named before the wait, for one who stops the command.
                assert_eq!(
                    did.prompt.contains("goes on as operation op_1"),
                    flag.is_empty(),
                    "{}",
                    did.prompt
                );
                if flag.is_empty() {
                    assert!(
                        did.out
                            .contains("may still save the new password: see operation op_1"),
                        "{}",
                        did.out
                    );
                } else {
                    let doc: Value = serde_json::from_str(&did.out).unwrap();
                    assert_eq!(
                        (&doc["id"], &doc["shared_with"]),
                        (&json!("op_1"), &json!(["shop_copy"]))
                    );
                }
                assert!(!did.err.contains("was not saved"), "{}", did.err);
            }
        }
    }

    #[test]
    fn a_check_that_only_informs_says_so() {
        let did = run(
            "test shop",
            vec![
                list(&[shop()]),
                op(
                    "succeeded",
                    json!({"progress": {"checks": [{"name": "cdc_setup", "result": "failed", "message": "Off."}]}}),
                ),
            ],
        );
        assert_eq!(did.code, 0);
        assert!(
            did.out
                .starts_with("failed   cdc_setup (not needed to pass): Off.\n"),
            "{}",
            did.out
        );
    }

    #[test]
    fn a_rotation_that_fails_says_that_nothing_was_saved() {
        let error = json!({"error": {"class": "KRISHIV_CONNECTION_NO_WORKER", "message": "No one ran it."}});
        let did = typed(
            "rotate shop --password-stdin",
            false,
            "n3w",
            vec![list(&[shop()]), op("failed", error)],
        );
        assert_eq!(did.code, 1);
        assert!(
            did.err.contains("the new password was not saved"),
            "{}",
            did.err
        );
        let did = typed(
            "rotate shop --password-stdin",
            false,
            "n3w",
            vec![list(&[shop()]), refused(412, "KRISHIV_VERSION")],
        );
        assert_eq!(did.code, 6);
        assert!(!format!("{}{}", did.out, did.err).contains("n3w"));
    }

    #[test]
    fn connections_are_listed_and_found_by_name() {
        let mut other = shop();
        other["options"] = json!({"host": "2001:db8::1", "port": 5432, "database": "d\u{202e}b"});
        other["name"] = json!("Shop");
        let did = run("list", vec![list(&[shop(), other.clone()])]);
        assert_eq!(
            did.out,
            format!(
                "NAME  KIND      SERVER               DATABASE  ID\n\
                 shop  postgres  db.example.com:5432  shop      {CON}\n\
                 Shop  postgres  [2001:db8::1]:5432   db        {CON}\n"
            )
        );
        let did = run("list -o json", vec![list(&[shop()])]);
        let doc: Value = serde_json::from_str(&did.out).unwrap();
        assert_eq!(doc["items"][0]["name"], "shop");
        // Two names that differ in case only: neither is guessed.
        for name in ["SHOP", "other"] {
            let did = run(
                &format!("test {name}"),
                vec![list(&[shop(), other.clone()])],
            );
            assert_eq!((did.code, did.requests.len()), (5, 1));
        }
        // An id that is none is looked up as a name.
        let did = run(
            "test con_x",
            vec![refused(404, "KRISHIV_NO_SUCH_CONNECTION"), list(&[shop()])],
        );
        assert_eq!((did.code, did.requests.len()), (5, 2));
    }
}
