// SPDX-License-Identifier: Apache-2.0
//! `krishiv compute`: the computes of a workspace, and starting, stopping, resizing and deleting them.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::api::{self, PlatformError};
use crate::approvals::Confirm;
use crate::duration::{seconds, short};
use crate::routes::{Routes, principal, table, text};
use crate::sql::segment;
use crate::token_store::StoreEnv;

/// The longest one poll of an operation is held open by the platform, in seconds; under the request timeout.
const POLL_SECONDS: u64 = 20;
/// The shortest time between two polls that were answered at once.
const POLL_GAP: Duration = Duration::from_millis(500);

/// `krishiv compute`.
#[derive(Debug, clap::Args)]
pub struct ComputeArgs {
    #[command(subcommand)]
    pub(crate) command: ComputeCommand,
    /// The workspace (default `KRISHIV_WORKSPACE`).
    #[arg(short = 'w', long, global = true)]
    pub(crate) workspace: Option<String>,
    /// The profile (default `KRISHIV_PROFILE`, else `default`).
    #[arg(short = 'p', long, global = true)]
    pub(crate) profile: Option<String>,
    /// Print JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,
}

/// What to do with computes.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum ComputeCommand {
    /// List the workspace's computes.
    List,
    /// Show one compute.
    Show {
        /// Its name.
        name: String,
    },
    /// List the sizes a compute can have.
    Sizes,
    /// Create a compute; it is stopped until `compute start`.
    Create {
        /// Its name.
        name: String,
        /// Its size, one of `compute sizes`.
        #[arg(long)]
        size: String,
        /// Whether people share it or a job owns it (default: the platform's).
        #[arg(long, value_enum)]
        kind: Option<Kind>,
        #[command(flatten)]
        settings: Settings,
    },
    /// Change a compute's settings; the size changes with `compute resize`.
    Edit {
        /// Its name.
        name: String,
        #[command(flatten)]
        settings: Settings,
    },
    /// Start a compute and wait until it runs.
    Start {
        /// Its name.
        name: String,
        #[command(flatten)]
        wait: Wait,
    },
    /// Stop a compute and wait until it has stopped.
    Stop {
        /// Its name.
        name: String,
        #[command(flatten)]
        wait: Wait,
    },
    /// Restart a compute and wait until it runs again.
    Restart {
        /// Its name.
        name: String,
        #[command(flatten)]
        wait: Wait,
    },
    /// Change a compute's size and wait until it is done.
    Resize {
        /// Its name.
        name: String,
        /// The new size, one of `compute sizes`.
        #[arg(long)]
        size: String,
        #[command(flatten)]
        wait: Wait,
    },
    /// Delete a compute.
    Delete {
        /// Its name.
        name: String,
        /// Do not ask first.
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

/// Who a compute is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Kind {
    /// People share it.
    Shared,
    /// A job owns it.
    Job,
}

/// The work a compute is set up for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Work {
    /// SQL queries.
    Sql,
    /// Notebooks.
    Notebook,
    /// Batch jobs.
    Batch,
    /// Agents.
    Agent,
}

/// The idle time after which a compute stops, in seconds; `None` for never.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Idle(Option<u64>);

fn idle(text: &str) -> Result<Idle, String> {
    if text == "never" {
        return Ok(Idle(None));
    }
    seconds(text).map(|s| Idle(Some(s)))
}

/// The settings `create` and `edit` share.
#[derive(Debug, Default, clap::Args)]
pub(crate) struct Settings {
    /// The work it is set up for.
    #[arg(long = "for", value_enum, value_name = "WORK")]
    work: Option<Work>,
    /// Stop it after this long without work, such as `15m`; `never` keeps it running.
    #[arg(long, value_parser = idle, value_name = "DURATION")]
    idle_timeout: Option<Idle>,
    /// The engine version it runs.
    #[arg(long, value_name = "VERSION")]
    engine_version: Option<String>,
}

impl Settings {
    /// The request fields of the settings that were given.
    fn fields(&self) -> Map<String, Value> {
        let mut fields = Map::new();
        if let Some(work) = self.work {
            let word = match work {
                Work::Sql => "sql",
                Work::Notebook => "notebook",
                Work::Batch => "batch",
                Work::Agent => "agent",
            };
            fields.insert("profile".to_owned(), json!(word));
        }
        if let Some(Idle(after)) = self.idle_timeout {
            fields.insert("idle_timeout".to_owned(), json!(after));
        }
        if let Some(version) = &self.engine_version {
            fields.insert("engine_setting".to_owned(), json!(version));
        }
        fields
    }
}

/// How long to wait for what the platform does in the background.
#[derive(Debug, clap::Args)]
pub(crate) struct Wait {
    /// Return at once with the operation's id.
    #[arg(long, conflicts_with = "timeout")]
    no_wait: bool,
    /// Give up waiting after this long and exit 1; the operation goes on.
    #[arg(long, value_parser = seconds, default_value = "10m", value_name = "DURATION")]
    timeout: u64,
}

/// Runs `krishiv compute`; the process exit code.
pub fn run_compute(args: &ComputeArgs) -> i32 {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let mut stdin = std::io::stdin().lock();
    let terminal = stdin.is_terminal() && std::io::stdout().is_terminal();
    let workspace = std::env::var("KRISHIV_WORKSPACE")
        .ok()
        .filter(|v| !v.is_empty());
    let result = compute(
        args,
        workspace.as_deref(),
        &StoreEnv::from_process(),
        &mut Confirm {
            terminal,
            input: &mut stdin,
        },
        &mut out,
    );
    api::finish(result, "compute", args.json, &mut err)
}

/// `compute` over `env`.
pub(crate) fn compute(
    args: &ComputeArgs,
    default_workspace: Option<&str>,
    env: &StoreEnv,
    confirm: &mut Confirm<'_>,
    out: &mut dyn Write,
) -> Result<(), PlatformError> {
    // What is wrong with the command line itself is said before anything is asked of the platform.
    match &args.command {
        ComputeCommand::Edit { settings, .. } if settings.fields().is_empty() => {
            return Err(PlatformError::Usage(
                "nothing to change: add --for, --idle-timeout or --engine-version".to_owned(),
            ));
        }
        ComputeCommand::Delete { yes: false, .. } if args.json || !confirm.terminal => {
            return Err(PlatformError::Usage(
                "nobody to ask: add --yes to delete the compute".to_owned(),
            ));
        }
        _ => {}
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
    let ws = format!("/api/v1/w/{}", segment(&s.workspace(workspace)?));
    let base = format!("{ws}/computes");
    let one = |name: &str| format!("{base}/{}", segment(name));
    let mut act = |name: &str, verb: &str, body: Option<&Value>, wait: &Wait| {
        let op = s.post(&format!("{}:{verb}", one(name)), body)?;
        let run = Run {
            s: &s,
            ws: &ws,
            what: format!("{verb} {}", api::clean(name)),
            progress: confirm.terminal && !args.json,
            json: args.json,
        };
        run.finish(op, wait, out)
    };
    match &args.command {
        ComputeCommand::Start { name, wait } => return act(name, "start", None, wait),
        ComputeCommand::Stop { name, wait } => return act(name, "stop", None, wait),
        ComputeCommand::Restart { name, wait } => return act(name, "restart", None, wait),
        ComputeCommand::Resize { name, size, wait } => {
            return act(name, "resize", Some(&json!({"size": size})), wait);
        }
        ComputeCommand::List => list(out, args.json, s.list(&base)?),
        ComputeCommand::Sizes => sizes(out, args.json, &s.get(&format!("{ws}/compute-sizes"))?),
        ComputeCommand::Show { name } => {
            let c = s.get(&one(name))?;
            if args.json {
                let _ = writeln!(out, "{c}");
            } else {
                show(out, &c);
            }
        }
        ComputeCommand::Create {
            name,
            size,
            kind,
            settings,
        } => {
            let mut body = settings.fields();
            body.insert("name".to_owned(), json!(name));
            body.insert("size".to_owned(), json!(size));
            if let Some(kind) = kind {
                let word = match kind {
                    Kind::Shared => "shared",
                    Kind::Job => "job",
                };
                body.insert("kind".to_owned(), json!(word));
            }
            let c = s.post(&base, Some(&Value::Object(body)))?;
            if args.json {
                let _ = writeln!(out, "{c}");
            } else {
                let _ = writeln!(
                    out,
                    "created {} ({}, {})",
                    text(&c, "name"),
                    text(&c, "size"),
                    text(&c, "state")
                );
                let _ = writeln!(
                    out,
                    "start it with: krishiv compute start {}",
                    text(&c, "name")
                );
            }
        }
        ComputeCommand::Edit { name, settings } => {
            let c = s.patch(&one(name), &Value::Object(settings.fields()))?;
            if args.json {
                let _ = writeln!(out, "{c}");
            } else {
                show(out, &c);
            }
        }
        ComputeCommand::Delete { name, yes } => {
            if !*yes {
                let c = s.get(&one(name))?;
                let _ = write!(
                    out,
                    "Delete the compute {} ({})? [y/N] ",
                    text(&c, "name"),
                    text(&c, "state")
                );
                let _ = out.flush();
                let mut reply = String::new();
                confirm
                    .input
                    .read_line(&mut reply)
                    .map_err(|e| PlatformError::Other(format!("could not read the answer: {e}")))?;
                if !matches!(reply.trim(), "y" | "Y" | "yes") {
                    return Err(PlatformError::Other("not deleted".to_owned()));
                }
            }
            s.delete(&one(name))?;
            if args.json {
                let _ = writeln!(out, "{}", json!({"deleted": name}));
            } else {
                let _ = writeln!(out, "deleted {}", api::clean(name));
            }
        }
    }
    Ok(())
}

/// One action the platform carries out in the background.
pub(crate) struct Run<'a> {
    pub(crate) s: &'a Routes,
    /// The workspace's path.
    pub(crate) ws: &'a str,
    /// The action, such as `start etl`.
    pub(crate) what: String,
    /// Whether to say what is being waited for.
    pub(crate) progress: bool,
    pub(crate) json: bool,
}

impl Run<'_> {
    /// Waits for `op` as `wait` asks and reports how it ended.
    fn finish(&self, mut op: Value, wait: &Wait, out: &mut dyn Write) -> Result<(), PlatformError> {
        if !wait.no_wait {
            op = self.wait(op, wait.timeout, out)?;
        }
        if op["id"].as_str().is_none() {
            return Err(api::missing(&self.what, "id"));
        }
        let shown = text(&op, "id");
        let what = &self.what;
        let state = text(&op, "state");
        if matches!(state.as_str(), "failed" | "cancelled") {
            return Err(PlatformError::Other(why(what, &state, &shown, &op)));
        }
        if self.json {
            let _ = writeln!(out, "{op}");
        } else {
            let _ = writeln!(out, "{what}: {state} ({shown})");
        }
        Ok(())
    }

    /// `op` once it has ended, for at most `timeout` seconds.
    pub(crate) fn wait(
        &self,
        mut op: Value,
        timeout: u64,
        out: &mut dyn Write,
    ) -> Result<Value, PlatformError> {
        let id = op
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| api::missing(&self.what, "id"))?
            .to_owned();
        let shown = api::clean(&id);
        let what = &self.what;
        let began = Instant::now();
        let limit = Duration::from_secs(timeout);
        let mut said = false;
        while !ended(&op) {
            let left = limit.saturating_sub(began.elapsed());
            if left.is_zero() {
                return Err(PlatformError::Other(format!(
                    "{what} has not ended after {}; it goes on as operation {shown}",
                    short(timeout)
                )));
            }
            if self.progress && !said {
                let _ = writeln!(out, "waiting for {what} ({shown})");
                let _ = out.flush();
                said = true;
            }
            let asked = Instant::now();
            op = self.s.get(&format!(
                "{}/operations/{}?wait_seconds={}",
                self.ws,
                segment(&id),
                left.as_secs().clamp(1, POLL_SECONDS)
            ))?;
            if !ended(&op) && asked.elapsed() < POLL_GAP {
                std::thread::sleep(POLL_GAP.min(left));
            }
        }
        Ok(op)
    }
}

/// Whether nothing more happens to `op`. A state this version does not know counts as going on.
pub(crate) fn ended(op: &Value) -> bool {
    matches!(
        op.get("state").and_then(Value::as_str),
        Some("succeeded" | "failed" | "cancelled")
    )
}

/// Why `what` did not succeed.
pub(crate) fn why(what: &str, state: &str, id: &str, op: &Value) -> String {
    let how = if state == "cancelled" {
        "was cancelled"
    } else {
        state
    };
    let mut line = format!("{what} {how} (operation {id})");
    if let Some(e) = op.get("error").filter(|e| e.is_object()) {
        for key in ["class", "message"] {
            if e.get(key).is_some_and(Value::is_string) {
                line.push_str(": ");
                line.push_str(&text(e, key));
            }
        }
    }
    line
}

fn list(out: &mut dyn Write, json_output: bool, all: Vec<Value>) {
    if json_output {
        let _ = writeln!(out, "{}", json!({"items": all}));
        return;
    }
    let rows: Vec<Vec<String>> = all
        .iter()
        .map(|c| {
            vec![
                text(c, "name"),
                text(c, "state"),
                text(c, "size"),
                text(c, "kind"),
                text(c, "profile"),
                idle_text(c),
                principal(c, "owner_principal"),
            ]
        })
        .collect();
    let header = ["NAME", "STATE", "SIZE", "KIND", "FOR", "IDLE STOP", "OWNER"];
    table(out, &header, &rows);
}

fn sizes(out: &mut dyn Write, json_output: bool, answer: &Value) {
    if json_output {
        let _ = writeln!(out, "{answer}");
        return;
    }
    let count = |s: &Value, key: &str| {
        s.get(key)
            .and_then(Value::as_u64)
            .map_or_else(|| "-".to_owned(), |n| n.to_string())
    };
    let rows: Vec<Vec<String>> = answer
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|s| {
            let available = s.get("available").and_then(Value::as_bool) == Some(true);
            vec![
                text(s, "name"),
                count(s, "cpu"),
                s.get("memory_bytes")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "-".to_owned(), gib),
                count(s, "machines"),
                if available { "yes" } else { "no" }.to_owned(),
            ]
        })
        .collect();
    table(
        out,
        &["SIZE", "CPU", "MEMORY", "MACHINES", "AVAILABLE"],
        &rows,
    );
}

/// `bytes` in GiB, with a tenth when it is not a whole number.
fn gib(bytes: u64) -> String {
    const GIB: u64 = 1 << 30;
    let tenths = (bytes % GIB) * 10 / GIB;
    if tenths == 0 {
        format!("{} GiB", bytes / GIB)
    } else {
        format!("{}.{tenths} GiB", bytes / GIB)
    }
}

/// When `c` stops for lack of work. A batch compute has no such time: it stops after its run.
fn idle_text(c: &Value) -> String {
    if c.get("idle_timeout").is_none_or(Value::is_null) && text(c, "profile") == "batch" {
        return "after its run".to_owned();
    }
    c.get("idle_timeout")
        .and_then(Value::as_u64)
        .map_or_else(|| "never".to_owned(), short)
}

fn show(out: &mut dyn Write, c: &Value) {
    let _ = writeln!(out, "{} ({})", text(c, "name"), text(c, "id"));
    let engine = if c.get("engine_version").is_some_and(Value::is_string) {
        text(c, "engine_version")
    } else {
        text(c, "engine_setting")
    };
    for (label, value) in [
        ("state", text(c, "state")),
        ("size", text(c, "size")),
        ("kind", text(c, "kind")),
        ("for", text(c, "profile")),
        ("engine", engine),
        ("spark", text(c, "spark_version")),
        ("idle stop", idle_text(c)),
        ("owner", principal(c, "owner_principal")),
        ("created", text(c, "created_at")),
    ] {
        let _ = writeln!(out, "{label}: {value}");
    }
    for (label, key) in [
        ("cannot start", "start_refusal"),
        ("health", "health_reason"),
    ] {
        if c.get(key).is_some_and(Value::is_string) {
            let _ = writeln!(out, "{label}: {}", text(c, key));
        }
    }
    if let Some(f) = c.get("last_failure").filter(|f| f.is_object()) {
        let _ = write!(out, "last failure: {}", text(f, "reason"));
        if f.get("message").is_some_and(Value::is_string) {
            let _ = write!(out, ": {}", text(f, "message"));
        }
        let _ = writeln!(out);
    }
    if let Some(e) = c.get("endpoints").and_then(Value::as_object) {
        for (name, url) in e {
            if let Some(url) = url.as_str() {
                let _ = writeln!(out, "{}: {}", api::clean(name), api::clean(url));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{Fake, Reply};
    use crate::testing::{ok, signed_in};
    use clap::Parser;

    const WS: &str = "ws_01jde6x3rgf8xsrbaebxn7q34x";

    #[derive(Debug, clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: ComputeArgs,
    }

    /// What one command did: its output, the requests with their bodies, and how it ended.
    struct Did {
        out: String,
        requests: Vec<(String, Option<Value>)>,
        result: Result<(), (i32, String)>,
    }

    fn typed(words: &str, terminal: bool, answer: &str, replies: Vec<Reply>) -> Did {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(replies);
        let env = signed_in(dir.path(), &fake.url());
        let args = Cli::parse_from(std::iter::once("compute").chain(words.split(' '))).args;
        let mut input = answer.as_bytes();
        let mut out = Vec::new();
        let mut confirm = Confirm {
            terminal,
            input: &mut input,
        };
        let result = compute(&args, Some(WS), &env, &mut confirm, &mut out)
            .map_err(|e| (e.exit_code(), e.to_string()));
        let prefix = format!("/api/v1/w/{WS}/");
        let requests = fake
            .requests()
            .iter()
            .map(|r| {
                (
                    r.line().replace(&prefix, ""),
                    serde_json::from_str(&r.body).ok(),
                )
            })
            .collect();
        Did {
            out: String::from_utf8(out).unwrap(),
            requests,
            result,
        }
    }

    fn run(words: &str, replies: Vec<Reply>) -> Did {
        typed(words, false, "", replies)
    }

    fn lines(did: &Did) -> Vec<&str> {
        did.requests.iter().map(|(line, _)| line.as_str()).collect()
    }

    fn etl(state: &str) -> Value {
        json!({"id": "cmp_1", "name": "etl", "kind": "shared", "size": "M", "profile": "batch",
               "state": state, "engine_setting": "current", "engine_version": "0.4.1",
               "spark_version": "4.2", "idle_timeout": 900, "created_at": "2026-12-24T10:00:00Z",
               "owner_principal": {"kind": "user", "id": "usr_1", "name": "Asha"},
               "endpoints": {"spark_connect": "sc://etl.example.com:443"},
               "last_failure": {"reason": "oom", "message": "out of memory"},
               "start_refusal": null, "health_reason": null})
    }

    fn op(state: &str) -> Value {
        json!({"id": "op_1", "kind": "compute.start", "state": state})
    }

    fn accepted(state: &str) -> Reply {
        Reply::json(202, &op(state))
    }

    #[test]
    fn list_and_show() {
        let mut always_on = etl("stopped");
        always_on["idle_timeout"] = Value::Null;
        always_on["profile"] = json!("sql");
        let mut batch = etl("stopped");
        batch["idle_timeout"] = Value::Null;
        let did = run(
            "list",
            vec![ok(&json!({"items": [etl("running"), always_on, batch]}))],
        );
        assert_eq!(did.result, Ok(()));
        assert_eq!(lines(&did), ["GET computes?page_size=1000"]);
        assert!(
            ["15m", "never", "after its run"]
                .iter()
                .all(|idle| did.out.contains(idle)),
            "{}",
            did.out
        );
        assert!(did.out.contains("Asha"), "{}", did.out);

        let did = run("show etl", vec![ok(&etl("failed"))]);
        assert_eq!(lines(&did), ["GET computes/etl"]);
        for part in [
            "state: failed",
            "engine: 0.4.1",
            "last failure: oom: out of memory",
            "spark_connect: sc://etl.example.com:443",
        ] {
            assert!(did.out.contains(part), "{part}: {}", did.out);
        }
        assert!(!did.out.contains("cannot start"), "{}", did.out);

        let did = run("show etl --json", vec![ok(&etl("failed"))]);
        assert_eq!(
            serde_json::from_str::<Value>(&did.out).unwrap(),
            etl("failed")
        );
    }

    #[test]
    fn sizes_are_shown_in_gib() {
        let answer = json!({"items": [
            {"name": "S", "cpu": 2, "memory_bytes": 8_589_934_592_u64, "machines": 1, "available": true},
            {"name": "XS", "cpu": 1, "memory_bytes": 1_610_612_736_u64, "machines": 1, "available": false}]});
        let did = run("sizes", vec![ok(&answer)]);
        assert_eq!(lines(&did), ["GET compute-sizes"]);
        assert!(
            did.out.contains("8 GiB") && did.out.contains("1.5 GiB"),
            "{}",
            did.out
        );
        assert!(
            did.out.contains("yes") && did.out.contains("no"),
            "{}",
            did.out
        );
    }

    #[test]
    fn create_sends_only_what_was_given() {
        let did = run(
            "create etl --size M",
            vec![Reply::json(201, &etl("stopped"))],
        );
        assert_eq!(did.result, Ok(()));
        assert_eq!(
            did.requests,
            [(
                "POST computes".to_owned(),
                Some(json!({"name": "etl", "size": "M"}))
            )]
        );
        assert_eq!(
            did.out,
            "created etl (M, stopped)\nstart it with: krishiv compute start etl\n"
        );

        let did = run(
            "create etl --size M --kind job --for batch --idle-timeout never --engine-version 0.4",
            vec![Reply::json(201, &etl("stopped"))],
        );
        assert_eq!(
            did.requests[0].1,
            Some(
                json!({"name": "etl", "size": "M", "kind": "job", "profile": "batch",
                        "idle_timeout": null, "engine_setting": "0.4"})
            )
        );
    }

    #[test]
    fn edit_patches_and_needs_a_setting() {
        let did = run("edit etl --idle-timeout 30m", vec![ok(&etl("running"))]);
        assert_eq!(
            did.requests,
            [(
                "PATCH computes/etl".to_owned(),
                Some(json!({"idle_timeout": 1800}))
            )]
        );
        let did = run("edit etl", Vec::new());
        assert_eq!(did.result.unwrap_err().0, api::EXIT_USAGE);
        assert!(did.requests.is_empty());
    }

    #[test]
    fn an_action_waits_for_its_end() {
        let did = typed(
            "start etl",
            true,
            "",
            vec![
                accepted("pending"),
                ok(&op("a state of a later version")),
                ok(&op("succeeded")),
            ],
        );
        assert_eq!(did.result, Ok(()));
        assert_eq!(
            lines(&did),
            [
                "POST computes/etl:start",
                "GET operations/op_1?wait_seconds=20",
                "GET operations/op_1?wait_seconds=20"
            ]
        );
        assert_eq!(
            did.out,
            "waiting for start etl (op_1)\nstart etl: succeeded (op_1)\n"
        );

        let did = run("resize etl --size L --json", vec![accepted("succeeded")]);
        assert_eq!(
            did.requests,
            [(
                "POST computes/etl:resize".to_owned(),
                Some(json!({"size": "L"}))
            )]
        );
        assert_eq!(
            serde_json::from_str::<Value>(&did.out).unwrap(),
            op("succeeded")
        );
    }

    #[test]
    fn no_wait_returns_the_operation() {
        for verb in ["start", "stop", "restart"] {
            let did = run(&format!("{verb} etl --no-wait"), vec![accepted("pending")]);
            assert_eq!(did.result, Ok(()));
            assert_eq!(lines(&did), [format!("POST computes/etl:{verb}")]);
            assert_eq!(did.out, format!("{verb} etl: pending (op_1)\n"));
        }
        let both = ["compute", "start", "etl", "--no-wait", "--timeout", "5m"];
        assert!(Cli::try_parse_from(both).is_err());
    }

    #[test]
    fn an_action_that_does_not_succeed_exits_1_and_says_why() {
        let mut failed = op("failed");
        failed["error"] = json!({"class": "NO_CAPACITY", "message": "no machine is free"});
        let did = run("start etl", vec![accepted("pending"), ok(&failed)]);
        assert_eq!(
            did.result,
            Err((
                api::EXIT_FAILED,
                "start etl failed (operation op_1): NO_CAPACITY: no machine is free".to_owned()
            ))
        );
        let did = run("stop etl", vec![accepted("pending"), ok(&op("cancelled"))]);
        assert_eq!(
            did.result,
            Err((
                api::EXIT_FAILED,
                "stop etl was cancelled (operation op_1)".to_owned()
            ))
        );

        let did = run("start etl --timeout 0s", vec![accepted("pending")]);
        let (code, message) = did.result.unwrap_err();
        assert_eq!(code, api::EXIT_FAILED);
        assert!(
            message.contains("after 0s") && message.contains("op_1"),
            "{message}"
        );
    }

    #[test]
    fn each_action_has_its_own_idempotency_key() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![accepted("pending"), accepted("pending")]);
        let env = signed_in(dir.path(), &fake.url());
        for _ in 0..2 {
            let args = Cli::parse_from(["compute", "start", "etl", "--no-wait"]).args;
            let mut confirm = Confirm {
                terminal: false,
                input: &mut std::io::empty(),
            };
            compute(&args, Some(WS), &env, &mut confirm, &mut Vec::new()).unwrap();
        }
        let sent = fake.requests();
        let [first, second] = sent.as_slice() else {
            panic!("{sent:?}");
        };
        assert!(first.idempotency_key.is_some());
        assert_ne!(first.idempotency_key, second.idempotency_key);
    }

    #[test]
    fn delete_asks_first() {
        let did = typed(
            "delete etl",
            true,
            "y\n",
            vec![ok(&etl("stopped")), Reply::empty(204)],
        );
        assert_eq!(did.result, Ok(()));
        assert_eq!(lines(&did), ["GET computes/etl", "DELETE computes/etl"]);
        assert!(did.out.ends_with("deleted etl\n"), "{}", did.out);

        let did = typed("delete etl", true, "\n", vec![ok(&etl("running"))]);
        assert_eq!(did.result.as_ref().unwrap_err().0, api::EXIT_FAILED);
        assert_eq!(lines(&did), ["GET computes/etl"]);

        for words in ["delete etl", "delete etl --json"] {
            let did = typed(words, words.ends_with("json"), "", Vec::new());
            assert_eq!(did.result.unwrap_err().0, api::EXIT_USAGE);
            assert!(did.requests.is_empty());
        }
        let did = run("delete etl --yes", vec![Reply::empty(204)]);
        assert_eq!(lines(&did), ["DELETE computes/etl"]);
    }
}
