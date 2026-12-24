// SPDX-License-Identifier: Apache-2.0
//! `krishiv sql --compute <name>`: a statement on a platform compute through the platform's statements routes
//! (`POST /api/v1/w/{ws}/statements`, the long poll of `GET .../statements/{id}`, then the pages of
//! `GET .../statements/{id}/result`). The rows come back as JSON pages and are printed as a table, CSV, JSON or
//! JSON lines. The engine's local `krishiv sql` is not here: this module only talks to a platform.

use std::io::{ErrorKind, Read, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
/// The least time between two requests that ask for the statement's state: a platform that answers at once
/// (a wait it does not honour, a state it treats as ended) is not asked at network speed.
const POLL_FLOOR: Duration = Duration::from_secs(1);
/// Polls in a row that may answer a state this client does not know before it stops waiting.
const MAX_UNKNOWN_STATES: u32 = 5;
/// Retries of a state or result read that the platform answered 429 or 503.
const BUSY_RETRIES: u32 = 3;
/// The pause before such a retry.
const BUSY_PAUSE: Duration = Duration::from_secs(2);
/// Pages read at most, so a server that keeps answering a next page cannot keep the command running.
const MAX_PAGES: usize = 100_000;
/// The largest result page read: the platform answers pages of up to 16 MiB, but a single row may be up to
/// 64 MiB and comes whole in its page; 1 MiB more for the columns, the token and the headers.
const MAX_RESULT_PAGE_BYTES: usize = 65 * 1024 * 1024;
/// Rows `-o table` and `-o json` hold in memory (they need the whole result before printing anything).
const MAX_BUFFERED_ROWS: usize = 1_000_000;

/// The output format of `krishiv sql --compute`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    /// A table with a header row; control and bidirectional characters shown as escapes (`\n`, `\u{202e}`).
    /// Held in memory: at most 1,000,000 rows.
    Table,
    /// Comma-separated values with a header row, written as the pages arrive. Values as they are, quoted per
    /// RFC 4180 when needed; a null is an empty field, an empty string `""`.
    Csv,
    /// One JSON document: `{"columns": [...], "rows": [[...], ...]}`. Held in memory: at most 1,000,000 rows.
    Json,
    /// One JSON object per row, keys in column order, written as the pages arrive. A repeated column name gets
    /// `_2`, `_3`, ... (noted on stderr).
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
    /// The workspace, by name or id (`ws_...`). Default `KRISHIV_WORKSPACE`, else `default`. A name is
    /// looked up among the workspaces you can see (`GET /api/v1/org/workspaces`) before the statement is sent.
    #[arg(short = 'w', long = "workspace", value_name = "WORKSPACE")]
    pub(crate) workspace: Option<String>,
    /// The profile (default `KRISHIV_PROFILE`, else `default`).
    #[arg(short = 'p', long)]
    pub(crate) profile: Option<String>,
    /// Output format (default `table`).
    #[arg(short = 'o', long = "format", value_enum)]
    pub(crate) format: Option<Format>,
    /// Output as JSON, equal to `-o json`; errors as one JSON object on stderr.
    #[arg(long, conflicts_with = "format")]
    pub(crate) json: bool,
}

impl SqlArgs {
    /// The output format: `--json` is `-o json`; neither is a table.
    fn output(&self) -> Format {
        if self.json {
            Format::Json
        } else {
            self.format.unwrap_or(Format::Table)
        }
    }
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
    /// Notes (a renamed column); the error itself is printed by the caller.
    pub(crate) err: &'a mut dyn Write,
    /// Standard input (`-f -`).
    pub(crate) stdin: &'a mut dyn Read,
    /// Seconds to wait per request (tests make it 0).
    pub(crate) wait_seconds: u32,
    /// Waits (the poll floor, a retry's pause); tests record instead of sleeping.
    pub(crate) pause: &'a mut dyn FnMut(Duration),
    /// The statement's id once the platform accepted it, so a later failure can name it.
    pub(crate) statement: Option<String>,
    /// What a SIGINT or SIGTERM acts on.
    pub(crate) running: &'a Mutex<Slot>,
}

/// A statement the platform accepted and that has not ended: what `:cancel` needs.
#[derive(Clone)]
pub(crate) struct Running {
    client: Client,
    /// `/api/v1/w/{ws}/statements/{statement}`.
    path: String,
    id: String,
    token: String,
}

/// Where the statement of a `krishiv sql --compute` is, as far as a signal cares.
#[derive(Default)]
pub(crate) enum Slot {
    /// Nothing to cancel: a signal only ends the process.
    #[default]
    Idle,
    /// The statement is being sent and its id is not known yet. The first signal is kept until it is.
    Submitting {
        /// Whether a signal arrived meanwhile.
        interrupted: bool,
    },
    /// A signal arrived while it was being sent; the main thread is ending the process, after cancelling the
    /// statement if it got an id. Holds the id until the one report of that interrupt is written, by whichever
    /// thread takes it; `None` when there is nothing left to report.
    Interrupting(Option<String>),
    /// The platform accepted it and it has not ended.
    Running(Running),
    /// The statement (its id) ended and its result is being read: a signal only ends the process.
    Ended(String),
    /// The signal thread is cancelling it and then ends the process.
    #[cfg_attr(
        all(not(unix), not(test)),
        expect(
            dead_code,
            reason = "only the Unix signal thread cancels; Windows Ctrl-C ends the process"
        )
    )]
    Cancelling,
}

/// The statement of this process's `krishiv sql --compute`, for the signal thread.
static RUNNING: Mutex<Slot> = Mutex::new(Slot::Idle);
/// Whether an interrupt is reported as a JSON error object (`--json`), for the signal thread.
static JSON_ERRORS: AtomicBool = AtomicBool::new(false);

/// The time the cancel request may take before the process ends anyway.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// Sends `POST .../statements/{id}:cancel` once; the line saying what came of it. Its failure changes nothing:
/// the process ends with 130 either way.
fn cancel(running: &Running) -> String {
    let client = running.client.clone().with_timeout(CANCEL_TIMEOUT);
    let url = format!("{}:cancel", running.path);
    let outcome = match client.send("POST", &url, Some(&running.token), None) {
        Ok(resp) if (200..300).contains(&resp.status) => "cancel sent".to_owned(),
        Ok(resp) => format!("cancel refused ({})", resp.status),
        Err(e) => format!("cancel not sent: {e}"),
    };
    format!("interrupted; statement {}: {outcome}", running.id)
}

/// Writes the line of [`cancel`] to `err`. With `json`, it is the message of the one JSON error object.
fn report_cancel(message: &str, id: &str, json: bool, err: &mut dyn Write) {
    if json {
        interrupted_json(message, Some(id), err);
    } else {
        // A closed stderr leaves only the exit code.
        let _ = writeln!(err, "{message}");
    }
}

/// The `--json` error object of an interrupt, with the statement's id when it is known.
fn interrupted_json(message: &str, statement: Option<&str>, err: &mut dyn Write) {
    let mut doc = PlatformError::Interrupted.to_json();
    doc["error"]["message"] = Value::String(message.to_owned());
    if let Some(id) = statement {
        doc["error"]["statement"] = Value::String(id.to_owned());
    }
    // A closed stderr leaves only the exit code.
    let _ = writeln!(err, "{doc}");
}

/// What the signal thread does for one SIGINT or SIGTERM; whether the process ends now. While the statement is
/// being sent, the first signal waits for the id (see [`accept`]) and a second one ends the process without a
/// cancel.
#[cfg_attr(
    all(not(unix), not(test)),
    expect(
        dead_code,
        reason = "only the Unix signal thread cancels; Windows Ctrl-C ends the process"
    )
)]
fn on_signal(slot: &Mutex<Slot>, json: bool, err: &mut dyn Write) -> bool {
    let Ok(mut state) = slot.lock() else {
        return true;
    };
    let statement = match std::mem::replace(&mut *state, Slot::Cancelling) {
        Slot::Running(running) => {
            drop(state);
            report_cancel(&cancel(&running), &running.id, json, err);
            return true;
        }
        Slot::Submitting { interrupted: false } => {
            *state = Slot::Submitting { interrupted: true };
            // With `--json` the one object comes once the outcome is known.
            if !json {
                // A closed stderr changes nothing about the cancel.
                let _ = writeln!(
                    err,
                    "interrupted; waiting for the statement's id to cancel it (interrupt again to \
                     exit now)"
                );
            }
            return false;
        }
        Slot::Ended(id) => Some(id),
        // Ends the process at once. One report: nothing more when the main thread has written it.
        Slot::Interrupting(owed) => {
            *state = Slot::Interrupting(None);
            if let Some(id) = owed {
                let message =
                    format!("interrupted; statement {id}: exiting before the cancel was answered");
                report_cancel(&message, &id, json, err);
            }
            return true;
        }
        Slot::Idle | Slot::Submitting { interrupted: true } | Slot::Cancelling => None,
    };
    if json {
        interrupted_json("interrupted", statement.as_deref(), err);
    }
    true
}

/// The platform accepted the statement: a later signal cancels it. A signal that arrived while it was being
/// sent cancels it here. One lock for the check and the change, so a signal cannot fall between them.
fn accept(
    slot: &Mutex<Slot>,
    running: Running,
    json: bool,
    err: &mut dyn Write,
) -> Result<(), PlatformError> {
    let Ok(mut state) = slot.lock() else {
        return Ok(());
    };
    match *state {
        Slot::Submitting { interrupted: true } => {
            *state = Slot::Interrupting(Some(running.id.clone()));
            // Unlocked for the request: a second signal ends the process at once.
            drop(state);
            let message = cancel(&running);
            // Written under the lock, so a second signal cannot end the process halfway through the line.
            if let Ok(mut state) = slot.lock()
                && let Slot::Interrupting(owed) = &mut *state
                && owed.take().is_some()
            {
                report_cancel(&message, &running.id, json, err);
            }
            Err(PlatformError::Interrupted)
        }
        Slot::Cancelling => Ok(()),
        _ => {
            *state = Slot::Running(running);
            Ok(())
        }
    }
}

/// The run is over: nothing is left to cancel. False when the signal thread is cancelling, so this thread must
/// not end the process. One lock for the check and the change.
fn release(slot: &Mutex<Slot>) -> bool {
    let Ok(mut state) = slot.lock() else {
        return true;
    };
    match *state {
        Slot::Cancelling => return false,
        // Kept: the interrupt is reported, and a late signal must not report it again.
        Slot::Interrupting(_) => {}
        _ => *state = Slot::Idle,
    }
    true
}

/// The submit failed. Whether a signal arrived while it was being sent; with `json`, the interrupt's one object is
/// written here, under the lock, so a second signal writes no other and cannot end the process halfway through it.
fn end_unsubmitted(slot: &Mutex<Slot>, json: bool, err: &mut dyn Write) -> bool {
    let Ok(mut state) = slot.lock() else {
        return false;
    };
    match *state {
        Slot::Submitting { interrupted: true } => {
            *state = Slot::Interrupting(None);
            if json {
                interrupted_json(
                    "interrupted; the statement's id is not known, so it was not cancelled",
                    None,
                    err,
                );
            }
            true
        }
        // A second signal has reported it and is ending the process.
        Slot::Cancelling => true,
        _ => false,
    }
}

/// From the first call on, a SIGINT or SIGTERM cancels the running statement (if any) and ends the process
/// with exit code 130. The handling stays for the life of the process (a signal handler cannot be given back),
/// so a later signal also ends it with 130. Not on Windows, where Ctrl-C ends the process without a cancel.
fn cancel_on_interrupt() {
    #[cfg(unix)]
    {
        static INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        INSTALLED.get_or_init(|| {
            use signal_hook::consts::{SIGINT, SIGTERM};
            // Without the handler the signals keep their default action: the process ends, no cancel.
            let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGINT, SIGTERM]) else {
                return;
            };
            std::thread::spawn(move || {
                for _ in signals.forever() {
                    // Unlocked stderr: the main thread must never make this thread wait.
                    let json = JSON_ERRORS.load(Ordering::SeqCst);
                    if on_signal(&RUNNING, json, &mut std::io::stderr()) {
                        std::process::exit(crate::platform::EXIT_INTERRUPTED);
                    }
                }
            });
        });
    }
}

impl std::fmt::Debug for SqlIo<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlIo")
            .field("env", &self.env)
            .field("compute", &self.compute)
            .field("workspace", &self.workspace)
            .field("statement", &self.statement)
            .finish_non_exhaustive()
    }
}

/// Runs `krishiv sql --compute`; the process exit code.
pub fn run_sql(args: &SqlArgs) -> i32 {
    JSON_ERRORS.store(args.json, Ordering::SeqCst);
    cancel_on_interrupt();
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    // Not locked for the run: the signal thread writes to stderr while the statement is polled.
    let mut err = std::io::stderr();
    let mut stdin = std::io::stdin().lock();
    let mut sleep = std::thread::sleep;
    let mut io = SqlIo {
        env: StoreEnv::from_process(),
        compute: var("KRISHIV_COMPUTE"),
        workspace: var("KRISHIV_WORKSPACE"),
        out: &mut out,
        err: &mut err,
        stdin: &mut stdin,
        wait_seconds: WAIT_SECONDS,
        pause: &mut sleep,
        statement: None,
        running: &RUNNING,
    };
    let result = sql(args, &mut io);
    if !release(&RUNNING) {
        // The signal thread ends the process once the cancel is answered; this thread must not end it first.
        loop {
            std::thread::park();
        }
    }
    let statement = io.statement.take();
    finish_sql(result, statement.as_deref(), args.json, &mut err)
}

/// [`api::finish`] with the statement's id when it was accepted: a `statement` field of the JSON error, else a
/// line after a text error that does not name it. After an interrupt, only the exit code.
pub(crate) fn finish_sql(
    result: Result<(), PlatformError>,
    statement: Option<&str>,
    json: bool,
    err: &mut dyn Write,
) -> i32 {
    let note = match (&result, statement) {
        (Err(PlatformError::Interrupted), _) => return crate::platform::EXIT_INTERRUPTED,
        (Err(e), Some(id)) if json => {
            let mut doc = e.to_json();
            doc["error"]["statement"] = Value::String(api::clean(id));
            // A closed stderr leaves only the exit code to report the failure.
            let _ = writeln!(err, "{doc}");
            return e.exit_code();
        }
        (Err(e), Some(id)) if !matches!(e, PlatformError::Statement(_)) => Some(id),
        _ => None,
    };
    let code = api::finish(result, "sql", json, err);
    if let Some(id) = note {
        // A closed stderr leaves only the exit code to report the failure.
        let _ = writeln!(err, "statement: {}", api::clean(id));
    }
    code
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
    let ws = workspace_id(&client, token, &workspace, io.pause)?;
    let base = format!("/api/v1/w/{}/statements", segment(&ws));

    // No wait on the submit: the id is what a signal needs to cancel, so it is asked for at once.
    let body = json!({"text": text, "compute": compute, "wait_timeout": 0});
    set_slot(io.running, Slot::Submitting { interrupted: false });
    let submitted = client
        .send_with(
            "POST",
            &base,
            Some(token),
            Some(body.to_string().as_bytes()),
            &[("Idempotency-Key", &idempotency_key())],
        )
        .map_err(PlatformError::from)
        .and_then(|resp| answer(&client, &resp))
        .and_then(|statement| {
            let id = statement
                .get("id")
                .and_then(Value::as_str)
                .map(api::clean)
                .ok_or_else(|| missing(&base, "id"))?;
            Ok((statement, id))
        });
    let (mut statement, id) = match submitted {
        Ok(submitted) => submitted,
        Err(e) => {
            return Err(if end_unsubmitted(io.running, args.json, io.err) {
                PlatformError::Interrupted
            } else {
                e
            });
        }
    };
    io.statement = Some(id.clone());
    let path = format!("{base}/{}", segment(&id));
    let running = Running {
        client: client.clone(),
        path: path.clone(),
        id: id.clone(),
        token: token.to_owned(),
    };
    accept(io.running, running, args.json, io.err)?;
    let mut last_poll: Option<Instant> = None;
    let mut unknown = 0;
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
            Some("pending" | "running") => unknown = 0,
            // The enum is open: a newer platform may add a state. Wait, but not forever.
            Some(other) => {
                unknown += 1;
                if unknown >= MAX_UNKNOWN_STATES {
                    return Err(PlatformError::Other(format!(
                        "statement {id} is in state `{}`, which this krishiv does not know \
                         ({MAX_UNKNOWN_STATES} answers in a row); stopped waiting",
                        api::clean(other)
                    )));
                }
            }
            None => return Err(missing(&path, "state")),
        }
        if let Some(since) = last_poll.map(|at| at.elapsed())
            && since < POLL_FLOOR
        {
            (io.pause)(POLL_FLOOR - since);
        }
        last_poll = Some(Instant::now());
        let url = format!("{path}?wait_timeout={}", io.wait_seconds);
        statement = read(&client, &url, token, io.pause)?;
    }
    // Ended: a signal from here on only ends the process.
    set_slot(io.running, Slot::Ended(id));

    let pages = client.clone().with_max_response(MAX_RESULT_PAGE_BYTES);
    let mut out = Output::new(args.output());
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let url = match &page_token {
            None => format!("{path}/result"),
            Some(t) => format!("{path}/result?page_token={}", segment(t)),
        };
        let page = read(&pages, &url, token, io.pause)?;
        let page_rows = page
            .get("rows")
            .and_then(Value::as_array)
            .ok_or_else(|| missing(&url, "rows"))?;
        let written = if out.columns.is_none() {
            let columns = page
                .get("columns")
                .and_then(Value::as_array)
                .ok_or_else(|| missing(&url, "columns"))?
                .iter()
                .map(|c| {
                    c.get("name")
                        .and_then(Value::as_str)
                        .map_or_else(String::new, str::to_owned)
                })
                .collect();
            out.start(columns, io.out, io.err)
                .and_then(|()| out.page(&url, page_rows, io.out))
        } else {
            out.page(&url, page_rows, io.out)
        };
        if let Some(stop) = written.err() {
            return stop.into_result();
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
    match out
        .end(io.out)
        .and_then(|()| io.out.flush().map_err(Stop::Write))
    {
        Ok(()) => Ok(()),
        Err(stop) => stop.into_result(),
    }
}

fn set_slot(slot: &Mutex<Slot>, state: Slot) {
    // A poisoned lock means the signal thread panicked: there is nothing left to tell it. A cancel under way
    // stays: the signal thread ends the process.
    if let Ok(mut s) = slot.lock()
        && !matches!(*s, Slot::Cancelling)
    {
        *s = state;
    }
}

/// Pages of the workspace list read at most while looking up a name.
const MAX_WORKSPACE_PAGES: usize = 100;

/// Whether `text` has the shape of a workspace id: `ws_` and 26 lower-case Crockford base32 characters. No
/// workspace name has that shape (the platform refuses one), so such a value is used as the id.
fn is_workspace_id(text: &str) -> bool {
    text.strip_prefix("ws_").is_some_and(|rest| {
        rest.len() == 26
            && rest.bytes().all(|b| {
                b.is_ascii_digit()
                    || (b.is_ascii_lowercase() && !matches!(b, b'i' | b'l' | b'o' | b'u'))
            })
    })
}

/// The id of the workspace `name`: the value itself when it is an id, else the workspace of that name among
/// those the caller can see. The statements routes take only an id. The platform compares names after Unicode
/// case folding and NFC; this looks for the name as written first, then for one equal ignoring case (Unicode
/// lower case), which finds the same workspace for every name that is already in NFC. A name the workspace
/// had before a rename is not found here: the error says to use the id.
pub(crate) fn workspace_id(
    client: &Client,
    token: &str,
    name: &str,
    pause: &mut dyn FnMut(Duration),
) -> Result<String, PlatformError> {
    if is_workspace_id(name) {
        return Ok(name.to_owned());
    }
    let lower = name.to_lowercase();
    let mut folded = None;
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_WORKSPACE_PAGES {
        let url = match &page_token {
            None => "/api/v1/org/workspaces?page_size=1000".to_owned(),
            Some(t) => format!(
                "/api/v1/org/workspaces?page_size=1000&page_token={}",
                segment(t)
            ),
        };
        let page = read(client, &url, token, pause)?;
        let items = page
            .get("items")
            .and_then(Value::as_array)
            .ok_or_else(|| missing(&url, "items"))?;
        for item in items {
            let field = |k: &str| item.get(k).and_then(Value::as_str);
            let (Some(id), Some(item_name)) = (field("id"), field("name")) else {
                return Err(missing(&url, "items[].id"));
            };
            if item_name == name {
                return Ok(api::clean(id));
            }
            if folded.is_none() && item_name.to_lowercase() == lower {
                folded = Some(api::clean(id));
            }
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
    if page_token.is_some() && folded.is_none() {
        return Err(PlatformError::Other(format!(
            "the workspace list has more than {MAX_WORKSPACE_PAGES} pages; give the workspace's id (`ws_...`)"
        )));
    }
    folded.ok_or_else(|| {
        PlatformError::NotFound(format!(
            "no workspace named `{}` that you can see; give its id (`ws_...`) with --workspace",
            api::clean(name)
        ))
    })
}

/// A `GET` of the statement's state or a result page, retried when the platform is busy (429, 503).
pub(crate) fn read(
    client: &Client,
    url: &str,
    token: &str,
    pause: &mut dyn FnMut(Duration),
) -> Result<Value, PlatformError> {
    let mut tries = 0;
    loop {
        let resp = client.send("GET", url, Some(token), None)?;
        if matches!(resp.status, 429 | 503) && tries < BUSY_RETRIES {
            tries += 1;
            pause(BUSY_PAUSE);
            continue;
        }
        return answer(client, &resp);
    }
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

/// The JSON of a 2xx answer. A 401 is [`PlatformError::Auth`] with the way back in (`krishiv login`); a 403
/// and every other status stay the platform's error, whose status picks the exit code.
pub(crate) fn answer(
    client: &Client,
    resp: &crate::http::Response,
) -> Result<Value, PlatformError> {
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

/// A key unique to this submit. The platform runs a statement once per key, so a later retry of the same
/// submit (after an answer lost on the way back) would send this key again; this client does not retry yet.
pub(crate) fn idempotency_key() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("krishiv-cli-{:x}-{nanos:x}", std::process::id())
}

/// Why writing the result stopped.
#[derive(Debug)]
enum Stop {
    /// Writing failed; a closed pipe (`| head`) ends the command quietly.
    Write(std::io::Error),
    /// The result cannot be printed in this format.
    Refused(PlatformError),
}

impl Stop {
    fn into_result(self) -> Result<(), PlatformError> {
        match self {
            Self::Write(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
            Self::Write(e) => Err(PlatformError::Other(format!(
                "cannot write the result: {e}"
            ))),
            Self::Refused(e) => Err(e),
        }
    }
}

impl From<std::io::Error> for Stop {
    fn from(e: std::io::Error) -> Self {
        Self::Write(e)
    }
}

/// The result as it is written: CSV and JSON lines page by page, the table and the JSON document at the end.
#[derive(Debug)]
struct Output {
    format: Format,
    /// The column names as the platform gave them; `None` before the first page.
    columns: Option<Vec<String>>,
    /// JSON lines keys (column names made unique), each already a JSON string.
    keys: Vec<String>,
    /// The rows of a table or JSON document.
    held: Vec<Vec<Value>>,
    /// The most rows `held` takes ([`MAX_BUFFERED_ROWS`]; tests lower it).
    limit: usize,
}

impl Output {
    fn new(format: Format) -> Self {
        Self {
            format,
            columns: None,
            keys: Vec::new(),
            held: Vec::new(),
            limit: MAX_BUFFERED_ROWS,
        }
    }

    /// The columns arrived (first page): CSV writes its header, JSON lines settles its keys.
    fn start(
        &mut self,
        columns: Vec<String>,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<(), Stop> {
        match self.format {
            Format::Csv if !columns.is_empty() => {
                let header: Vec<String> = columns.iter().map(|c| csv(c)).collect();
                writeln!(out, "{}", header.join(","))?;
            }
            Format::Jsonl => {
                let (keys, renamed) = unique_names(&columns);
                if !renamed.is_empty() {
                    // A closed stderr only loses the note.
                    let _ = writeln!(
                        err,
                        "krishiv sql: repeated column names renamed in JSON lines: {}",
                        renamed.join(", ")
                    );
                }
                self.keys = keys
                    .iter()
                    .map(|k| Value::from(k.as_str()).to_string())
                    .collect();
            }
            _ => {}
        }
        self.columns = Some(columns);
        Ok(())
    }

    /// One page's rows: each an array with one value per column.
    fn page(&mut self, url: &str, rows: &[Value], out: &mut dyn Write) -> Result<(), Stop> {
        let width = self.columns.as_ref().map_or(0, Vec::len);
        for row in rows {
            let values = row
                .as_array()
                .filter(|v| v.len() == width)
                .ok_or_else(|| {
                    Stop::Refused(PlatformError::Other(format!(
                        "the platform's answer to {url} has a row that is not an array of {width} values"
                    )))
                })?;
            match self.format {
                Format::Csv => {
                    let line: Vec<String> = values.iter().map(csv_value).collect();
                    writeln!(out, "{}", line.join(","))?;
                }
                Format::Jsonl => {
                    let mut line = String::from("{");
                    for (i, (k, v)) in self.keys.iter().zip(values).enumerate() {
                        if i > 0 {
                            line.push(',');
                        }
                        line.push_str(k);
                        line.push(':');
                        line.push_str(&v.to_string());
                    }
                    line.push('}');
                    writeln!(out, "{line}")?;
                }
                Format::Table | Format::Json => {
                    if self.held.len() >= self.limit {
                        return Err(Stop::Refused(PlatformError::Other(format!(
                            "the result has more than {} rows, which `-o {}` holds in \
                             memory; use -o csv or -o jsonl, which write the rows as they arrive",
                            self.limit,
                            if self.format == Format::Table {
                                "table"
                            } else {
                                "json"
                            }
                        ))));
                    }
                    self.held.push(values.clone());
                }
            }
        }
        Ok(())
    }

    /// The last page was read: the table or the JSON document is written.
    fn end(&mut self, out: &mut dyn Write) -> Result<(), Stop> {
        let columns = self.columns.take().unwrap_or_default();
        match self.format {
            Format::Json => writeln!(out, "{}", json!({"columns": columns, "rows": self.held}))?,
            Format::Table if columns.is_empty() => writeln!(out, "ok")?,
            Format::Table => table(&columns, &self.held, out)?,
            Format::Csv | Format::Jsonl => {}
        }
        Ok(())
    }
}

/// `columns` made unique for JSON object keys: a repeated name gets `_2`, `_3`, ... (skipping names taken);
/// also the `from -> to` renames.
fn unique_names(columns: &[String]) -> (Vec<String>, Vec<String>) {
    let mut taken: std::collections::HashSet<String> = columns.iter().cloned().collect();
    let mut seen = std::collections::HashSet::new();
    let mut renamed = Vec::new();
    let names = columns
        .iter()
        .map(|c| {
            if seen.insert(c.clone()) {
                return c.clone();
            }
            let mut n = 2;
            let name = loop {
                let candidate = format!("{c}_{n}");
                if !taken.contains(&candidate) {
                    break candidate;
                }
                n += 1;
            };
            taken.insert(name.clone());
            renamed.push(format!("{} -> {}", api::clean(c), api::clean(&name)));
            name
        })
        .collect();
    (names, renamed)
}

/// A value as a CSV field: null empty, a string as it is (an empty string `""`), the rest as JSON.
fn csv_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) if s.is_empty() => "\"\"".to_owned(),
        Value::String(s) => csv(s),
        other => csv(&other.to_string()),
    }
}

/// `text` as a CSV field, quoted per RFC 4180 when it holds a comma, a quote or a line break.
fn csv(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// `text` safe for a terminal: control and bidirectional characters as escapes (`\n`, `\t`, `\r`,
/// `\u{1b}`, `\u{202e}`), everything else as it is.
fn escape(text: &str) -> String {
    let mut s = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            '\r' => s.push_str("\\r"),
            c if c.is_control()
                || matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') =>
            {
                s.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
            }
            c => s.push(c),
        }
    }
    s
}

/// A value as a table cell: `NULL`, a string as it is, the rest (nested values too) as JSON; then escaped.
fn table_cell(v: &Value) -> String {
    match v {
        Value::Null => "NULL".to_owned(),
        Value::String(s) => escape(s),
        other => escape(&other.to_string()),
    }
}

/// The table. Widths count `char`s (`unicode-width` is not a dependency), so wide (CJK) and combining
/// characters misalign their column.
fn table(columns: &[String], rows: &[Vec<Value>], out: &mut dyn Write) -> std::io::Result<()> {
    let header: Vec<String> = columns.iter().map(|c| escape(c)).collect();
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|r| r.iter().map(table_cell).collect())
        .collect();
    let mut widths: Vec<usize> = header.iter().map(|c| c.chars().count()).collect();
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
    writeln!(out, "{}", line(&header))?;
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

    const WS: &str = "ws_01jde6x3rgf8xsrbaebxn7q34x";

    /// A page of `GET /api/v1/org/workspaces`.
    fn workspaces(items: &[(&str, &str)], next: Option<&str>) -> Reply {
        let items: Vec<Value> = items
            .iter()
            .map(|(id, name)| {
                json!({"id": id, "name": name, "endpoint_label": "x", "state": "active",
                       "version": 1, "created_at": "2026-12-09T00:00:00Z"})
            })
            .collect();
        let mut body = json!({"items": items});
        if let Some(t) = next {
            body["next_page_token"] = json!(t);
        }
        Reply::json(200, &body)
    }

    fn args(sql: &str) -> SqlArgs {
        SqlArgs {
            execute: Some(sql.to_owned()),
            file: None,
            compute: Some("main".to_owned()),
            workspace: Some(WS.to_owned()),
            profile: None,
            format: None,
            json: false,
        }
    }

    fn run_with(args: &SqlArgs, env: StoreEnv) -> (i32, String, String) {
        let (code, out, err, _) = run_paused(args, env);
        (code, out, err)
    }

    /// [`run_with`], also returning the pauses asked for.
    fn run_paused(args: &SqlArgs, env: StoreEnv) -> (i32, String, String, Vec<Duration>) {
        let mut out = Vec::new();
        let (code, err, pauses) = run_into(args, env, &mut out);
        (code, String::from_utf8(out).unwrap(), err, pauses)
    }

    fn run_into(
        args: &SqlArgs,
        env: StoreEnv,
        out: &mut dyn Write,
    ) -> (i32, String, Vec<Duration>) {
        let mut err = Vec::new();
        let mut stdin: &[u8] = b"";
        let mut pauses = Vec::new();
        let mut pause = |d: Duration| pauses.push(d);
        let mut io = SqlIo {
            env,
            compute: None,
            workspace: None,
            out,
            err: &mut err,
            stdin: &mut stdin,
            wait_seconds: 0,
            pause: &mut pause,
            statement: None,
            running: &Mutex::new(Slot::Idle),
        };
        let result = sql(args, &mut io);
        let statement = io.statement.take();
        let code = finish_sql(result, statement.as_deref(), args.json, &mut err);
        (code, String::from_utf8(err).unwrap(), pauses)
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
            workspaces(
                &[("ws_01jde6x3rgf8xsrbaebxn7q34y", "Acme"), (WS, "default")],
                None,
            ),
            statement("pending"),
            statement("running"),
            statement("succeeded"),
            page(&json!([[1, "a"]]), Some("c/2")),
            page(&json!([[2, null]]), None),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.workspace = None;
        let (code, out, err) = run_with(&a, env);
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
                "GET /api/v1/org/workspaces?page_size=1000",
                "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q34x/statements",
                "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q34x/statements/stmt_1?wait_timeout=0",
                "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q34x/statements/stmt_1?wait_timeout=0",
                "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q34x/statements/stmt_1/result",
                "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q34x/statements/stmt_1/result?page_token=c%2F2",
            ]
        );
        let body: Value = serde_json::from_str(&reqs[1].body).unwrap();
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
            a.format = Some(format);
            let (code, out, err) = run_with(&a, env);
            assert_eq!(code, 0, "{err}");
            assert_eq!(out, want, "{format:?}");
            assert_eq!(
                fake.requests()[0].line(),
                "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q34x/statements"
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
                             "request_id": null, "statement": "stmt_9"}})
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
    fn a_workspace_name_is_looked_up_across_pages_exact_name_first() {
        let other = "ws_01jde6x3rgf8xsrbaebxn7q34y";
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![
            workspaces(&[(other, "sales team")], Some("p/2")),
            workspaces(&[(WS, "Sales Team")], None),
            statement("succeeded"),
            page(&json!([]), None),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.workspace = Some("Sales Team".to_owned());
        let (code, _, err) = run_with(&a, env);
        assert_eq!(code, 0, "{err}");
        let lines: Vec<String> = fake
            .requests()
            .iter()
            .map(crate::fake::Request::line)
            .collect();
        assert_eq!(
            lines[1],
            "GET /api/v1/org/workspaces?page_size=1000&page_token=p%2F2"
        );
        assert_eq!(lines[2], format!("POST /api/v1/w/{WS}/statements"));
    }

    #[test]
    fn a_workspace_name_matches_ignoring_case_or_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![
            workspaces(&[(WS, "Ünits")], None),
            statement("succeeded"),
            page(&json!([]), None),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.workspace = Some("üNITS".to_owned());
        let (code, _, err) = run_with(&a, env);
        assert_eq!(code, 0, "{err}");
        assert_eq!(
            fake.requests()[1].line(),
            format!("POST /api/v1/w/{WS}/statements")
        );

        let fake = Fake::start(vec![workspaces(&[(WS, "default")], None)]);
        let env = signed_in(dir.path(), &fake.url());
        a.workspace = Some("nope".to_owned());
        let (code, _, err) = run_with(&a, env);
        assert_eq!(code, EXIT_NOT_FOUND, "{err}");
        assert!(err.contains("`nope`") && err.contains("ws_..."), "{err}");
        assert_eq!(fake.requests().len(), 1);
    }

    #[test]
    fn workspace_id_shape() {
        assert!(is_workspace_id(WS));
        for not in [
            "ws_",
            "default",
            "ws_01JDE6X3RGF8XSRBAEBXN7Q34X",
            "ws_01jde6x3rgf8xsrbaebxn7q34i",
            "ws_01jde6x3rgf8xsrbaebxn7q34",
            "wx_01jde6x3rgf8xsrbaebxn7q34x",
        ] {
            assert!(!is_workspace_id(not), "{not}");
        }
    }

    #[test]
    fn the_running_statement_is_known_until_it_ends_and_cancel_posts_once() {
        let dir = tempfile::tempdir().unwrap();
        // The second poll fails: the statement is still running, so a signal now would cancel it.
        let fake = Fake::start(vec![statement("running"), Reply::json(500, &json!({}))]);
        let env = signed_in(dir.path(), &fake.url());
        let slot = Mutex::new(Slot::Idle);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut stdin: &[u8] = b"";
        let mut pause = |_| {};
        let mut io = SqlIo {
            env: env.clone(),
            compute: None,
            workspace: None,
            out: &mut out,
            err: &mut err,
            stdin: &mut stdin,
            wait_seconds: 0,
            pause: &mut pause,
            statement: None,
            running: &slot,
        };
        assert!(sql(&args("select 1"), &mut io).is_err());
        let Slot::Running(running) = std::mem::take(&mut *slot.lock().unwrap()) else {
            panic!("the statement is running");
        };
        assert_eq!(running.id, "stmt_1");

        let fake = Fake::start(vec![statement("cancelled")]);
        let running = Running {
            client: api::client_for(&fake.url()).unwrap(),
            ..running
        };
        let mut err = Vec::new();
        report_cancel(&cancel(&running), &running.id, false, &mut err);
        let reqs = fake.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].line(),
            format!("POST /api/v1/w/{WS}/statements/stmt_1:cancel")
        );
        assert_eq!(reqs[0].bearer.as_deref(), Some("kcli_t"));
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "interrupted; statement stmt_1: cancel sent\n"
        );

        // A statement that ended leaves nothing to cancel.
        let fake = Fake::start(vec![statement("succeeded"), page(&json!([]), None)]);
        let env = signed_in(dir.path(), &fake.url());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut io = SqlIo {
            env,
            compute: None,
            workspace: None,
            out: &mut out,
            err: &mut err,
            stdin: &mut stdin,
            wait_seconds: 0,
            pause: &mut pause,
            statement: None,
            running: &slot,
        };
        sql(&args("select 1"), &mut io).unwrap();
        assert!(matches!(&*slot.lock().unwrap(), Slot::Ended(id) if id == "stmt_1"));
    }

    fn running_at(url: &str) -> Running {
        Running {
            client: api::client_for(url).unwrap(),
            path: format!("/api/v1/w/{WS}/statements/stmt_1"),
            id: "stmt_1".to_owned(),
            token: "kcli_t".to_owned(),
        }
    }

    #[test]
    fn a_signal_while_submitting_cancels_once_the_id_is_known() {
        let fake = Fake::start(vec![statement("cancelled")]);
        let slot = Mutex::new(Slot::Submitting { interrupted: false });
        let mut err = Vec::new();
        assert!(!on_signal(&slot, false, &mut err), "waits for the id");
        assert!(matches!(
            *slot.lock().unwrap(),
            Slot::Submitting { interrupted: true }
        ));
        let result = accept(&slot, running_at(&fake.url()), false, &mut err);
        assert!(matches!(result, Err(PlatformError::Interrupted)));
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(
            fake.requests()[0].line(),
            format!("POST /api/v1/w/{WS}/statements/stmt_1:cancel")
        );
        let text = String::from_utf8(err).unwrap();
        assert!(text.ends_with("statement stmt_1: cancel sent\n"), "{text}");

        let mut err = Vec::new();
        let code = finish_sql(result, Some("stmt_1"), true, &mut err);
        assert_eq!(code, crate::platform::EXIT_INTERRUPTED);
        assert!(err.is_empty(), "the cancel line already said it");
    }

    #[test]
    fn a_second_signal_during_the_cancel_reports_the_id_and_the_cancel_does_not_again() {
        for json in [false, true] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let slot = Mutex::new(Slot::Submitting { interrupted: true });
            let mut main_err = Vec::new();
            let second = std::thread::scope(|scope| {
                let server = scope.spawn(|| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = [0_u8; 4096];
                    assert!(std::io::Read::read(&mut stream, &mut request).unwrap() > 0);
                    // The cancel is sent and not answered.
                    let mut err = Vec::new();
                    assert!(on_signal(&slot, json, &mut err));
                    stream
                        .write_all(
                            b"HTTP/1.1 200 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .unwrap();
                    err
                });
                assert!(accept(&slot, running_at(&url), json, &mut main_err).is_err());
                server.join().unwrap()
            });
            assert!(main_err.is_empty(), "the second signal reported it");
            let text = String::from_utf8(second).unwrap();
            assert_eq!(text.lines().count(), 1, "{text}");
            assert!(text.contains("stmt_1"), "{text}");
        }
    }

    #[test]
    fn a_second_signal_and_a_signal_with_nothing_to_cancel_end_the_process() {
        let slot = Mutex::new(Slot::Submitting { interrupted: true });
        assert!(on_signal(&slot, false, &mut Vec::new()));
        let slot = Mutex::new(Slot::Idle);
        assert!(on_signal(&slot, false, &mut Vec::new()));
        // The main thread does not take back a cancel under way.
        set_slot(&slot, Slot::Idle);
        assert!(matches!(*slot.lock().unwrap(), Slot::Cancelling));
    }

    #[test]
    fn with_json_an_interrupt_is_one_error_object() {
        let object = |err: &[u8]| -> Value { serde_json::from_slice(err).unwrap() };

        // While submitting: nothing until the id is known, then the cancel's outcome.
        let fake = Fake::start(vec![statement("cancelled")]);
        let slot = Mutex::new(Slot::Submitting { interrupted: false });
        let mut err = Vec::new();
        assert!(!on_signal(&slot, true, &mut err));
        assert!(err.is_empty());
        assert!(accept(&slot, running_at(&fake.url()), true, &mut err).is_err());
        let doc = object(&err);
        assert_eq!(doc["error"]["code"], "interrupted");
        assert_eq!(doc["error"]["statement"], "stmt_1");
        assert_eq!(
            doc["error"]["message"],
            "interrupted; statement stmt_1: cancel sent"
        );
        // A second signal after that object writes no second one, before or after the run is released.
        assert!(release(&slot));
        let mut err = Vec::new();
        assert!(on_signal(&slot, true, &mut err));
        assert!(err.is_empty());

        // The submit fails after a signal: one object, and a second signal adds none.
        let slot = Mutex::new(Slot::Submitting { interrupted: false });
        let mut err = Vec::new();
        assert!(!on_signal(&slot, true, &mut err));
        assert!(end_unsubmitted(&slot, true, &mut err));
        assert_eq!(object(&err)["error"]["code"], "interrupted");
        let mut err = Vec::new();
        assert!(on_signal(&slot, true, &mut err));
        assert!(err.is_empty());

        // Running: the signal thread's cancel.
        let fake = Fake::start(vec![statement("cancelled")]);
        let slot = Mutex::new(Slot::Running(running_at(&fake.url())));
        let mut err = Vec::new();
        assert!(on_signal(&slot, true, &mut err));
        assert_eq!(object(&err)["error"]["statement"], "stmt_1");

        // Nothing to cancel: the object still comes, with the id once it is known.
        let mut err = Vec::new();
        assert!(on_signal(&Mutex::new(Slot::Idle), true, &mut err));
        assert_eq!(object(&err)["error"]["code"], "interrupted");
        let mut err = Vec::new();
        let slot = Mutex::new(Slot::Ended("stmt_1".to_owned()));
        assert!(on_signal(&slot, true, &mut err));
        assert_eq!(object(&err)["error"]["statement"], "stmt_1");
    }

    #[test]
    fn a_finished_run_does_not_end_the_process_during_a_cancel() {
        let slot = Mutex::new(Slot::Ended("stmt_1".to_owned()));
        assert!(release(&slot));
        assert!(matches!(*slot.lock().unwrap(), Slot::Idle));
        let slot = Mutex::new(Slot::Cancelling);
        assert!(!release(&slot));
        assert!(matches!(*slot.lock().unwrap(), Slot::Cancelling));
    }

    #[test]
    fn a_json_error_after_the_submit_names_the_statement() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![statement("running"), Reply::json(500, &json!({}))]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.json = true;
        let (code, _, err) = run_with(&a, env);
        assert_eq!(code, 1, "{err}");
        let doc: Value = serde_json::from_str(err.trim()).unwrap();
        assert_eq!(doc["error"]["statement"], "stmt_1", "{err}");
    }

    #[test]
    fn a_result_page_over_8_mib_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let big = "x".repeat(9 * 1024 * 1024);
        let fake = Fake::start(vec![statement("succeeded"), page(&json!([[1, big]]), None)]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.format = Some(Format::Csv);
        let (code, out, err) = run_with(&a, env);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out.len(), "id,name\n1,\n".len() + big.len());

        // Every other answer keeps the 8 MiB cap.
        let fake = Fake::start(vec![Reply::json(
            200,
            &json!({"id": "stmt_1", "state": "running", "pad": big}),
        )]);
        let env = signed_in(dir.path(), &fake.url());
        let (code, _, err) = run_with(&a, env);
        assert_eq!(code, 1, "{err}");
        assert!(err.contains("larger than 8388608 bytes"), "{err}");
    }

    #[test]
    fn segment_encodes_reserved_characters() {
        assert_eq!(segment("ws_1-a.b~"), "ws_1-a.b~");
        assert_eq!(segment("a b/c:d%"), "a%20b%2Fc%3Ad%25");
        assert_eq!(segment("é"), "%C3%A9");
    }

    fn columns_page(columns: &[&str], rows: &Value) -> Reply {
        let cols: Vec<Value> = columns
            .iter()
            .map(|c| json!({"name": c, "type": "string", "nullable": true}))
            .collect();
        Reply::json(200, &json!({"columns": cols, "rows": rows}))
    }

    #[test]
    fn polls_no_faster_than_the_floor_and_names_the_statement_on_an_unknown_state() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![
            statement("running"),
            statement("running"),
            statement("running"),
            statement("succeeded"),
            page(&json!([]), None),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let (code, _, err, pauses) = run_paused(&args("select 1"), env);
        assert_eq!(code, 0, "{err}");
        // The first GET follows the POST at once; the floor holds between polls.
        assert_eq!(pauses.len(), 2, "{pauses:?}");
        assert!(
            pauses
                .iter()
                .all(|p| *p > Duration::from_millis(500) && *p <= POLL_FLOOR),
            "{pauses:?}"
        );

        let fake = Fake::start(vec![
            statement("pending"),
            statement("expired"),
            statement("expired"),
            statement("expired"),
            statement("expired"),
            statement("expired"),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let (code, out, err, pauses) = run_paused(&args("select 1"), env);
        assert_eq!(code, EXIT_FAILED);
        assert_eq!(out, "");
        assert_eq!(pauses.len(), 4);
        assert_eq!(
            err,
            "krishiv sql: statement stmt_1 is in state `expired`, which this krishiv does not know \
             (5 answers in a row); stopped waiting\nstatement: stmt_1\n"
        );
        assert_eq!(fake.requests().len(), 6);
    }

    #[test]
    fn busy_reads_are_retried_and_a_later_failure_names_the_statement() {
        let dir = tempfile::tempdir().unwrap();
        let busy = |status| {
            Reply::json(
                status,
                &json!({"error": {"code": "busy", "message": "busy"}}),
            )
        };
        let fake = Fake::start(vec![
            statement("running"),
            busy(429),
            busy(503),
            statement("succeeded"),
            busy(503),
            page(&json!([[1, "a"]]), None),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.format = Some(Format::Csv);
        let (code, out, err, pauses) = run_paused(&a, env);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "id,name\n1,a\n");
        let busy_pauses = pauses.iter().filter(|p| **p == BUSY_PAUSE).count();
        assert_eq!(busy_pauses, 3, "{pauses:?}");

        // Out of retries: the platform's error, then the statement's id.
        let fake = Fake::start(vec![
            statement("succeeded"),
            busy(503),
            busy(503),
            busy(503),
            busy(503),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let (code, _, err, pauses) = run_paused(&args("select 1"), env.clone());
        assert_eq!(code, EXIT_FAILED, "{err}");
        assert_eq!(pauses, [BUSY_PAUSE; 3]);
        assert!(err.ends_with("\nstatement: stmt_1\n"), "{err}");

        // With --json stderr stays one JSON object.
        let fake = Fake::start(vec![statement("succeeded"), Reply::json(404, &json!({}))]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.json = true;
        let (code, _, err) = run_with(&a, env);
        assert_eq!(code, EXIT_NOT_FOUND);
        let doc: Value = serde_json::from_str(err.trim()).unwrap();
        assert!(doc["error"].is_object(), "{err}");
    }

    #[test]
    fn values_keep_their_characters_per_format() {
        let value = "a\tb\nc\"d\u{1b}[31m\u{202e}e";
        for (format, want) in [
            (
                Format::Csv,
                "v,w\n\"a\tb\nc\"\"d\u{1b}[31m\u{202e}e\",\"\"\n".to_owned(),
            ),
            (
                Format::Jsonl,
                format!("{{\"v\":{},\"w\":\"\"}}\n", Value::from(value)),
            ),
            (
                Format::Table,
                "+------------------------------+---+\n\
                 | v                            | w |\n\
                 +------------------------------+---+\n\
                 | a\\tb\\nc\"d\\u{1b}[31m\\u{202e}e |   |\n\
                 +------------------------------+---+\n\
                 1 row\n"
                    .to_owned(),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let fake = Fake::start(vec![
                statement("succeeded"),
                columns_page(&["v", "w"], &json!([[value, ""]])),
            ]);
            let env = signed_in(dir.path(), &fake.url());
            let mut a = args("select 1");
            a.format = Some(format);
            let (code, out, err) = run_with(&a, env);
            assert_eq!(code, 0, "{err}");
            assert_eq!(out, want, "{format:?}");
        }
    }

    #[test]
    fn nested_table_values_are_escaped() {
        assert_eq!(
            table_cell(&json!({"k": ["x\u{202e}y"]})),
            "{\"k\":[\"x\\u{202e}y\"]}"
        );
        assert_eq!(table_cell(&json!(null)), "NULL");
        assert_eq!(csv_value(&json!(null)), "");
        assert_eq!(csv_value(&json!([1, 2])), "\"[1,2]\"");
    }

    #[test]
    fn json_lines_keep_column_order_and_rename_repeated_names() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![
            statement("succeeded"),
            columns_page(&["b", "a", "a", "a_2"], &json!([[1, 2, 3, 4]])),
        ]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.format = Some(Format::Jsonl);
        let (code, out, err) = run_with(&a, env);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "{\"b\":1,\"a\":2,\"a_3\":3,\"a_2\":4}\n");
        assert_eq!(
            err,
            "krishiv sql: repeated column names renamed in JSON lines: a -> a_3\n"
        );
    }

    #[test]
    fn a_malformed_row_is_refused_and_no_columns_print_ok() {
        for rows in [json!([[1]]), json!([{"id": 1, "name": "a"}])] {
            let dir = tempfile::tempdir().unwrap();
            let fake = Fake::start(vec![statement("succeeded"), page(&rows, None)]);
            let env = signed_in(dir.path(), &fake.url());
            let (code, out, err) = run_with(&args("select 1"), env);
            assert_eq!(code, EXIT_FAILED);
            assert_eq!(out, "");
            assert!(err.contains("not an array of 2 values"), "{err}");
            assert!(err.ends_with("statement: stmt_1\n"), "{err}");
        }

        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![statement("succeeded"), columns_page(&[], &json!([]))]);
        let env = signed_in(dir.path(), &fake.url());
        let (code, out, err) = run_with(&args("create table t (a int)"), env);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "ok\n");
    }

    #[test]
    fn json_flag_is_the_json_format_and_conflicts_with_format() {
        #[derive(Debug, clap::Parser)]
        struct Cli {
            #[command(flatten)]
            sql: SqlArgs,
        }
        use clap::Parser as _;
        let cli = Cli::try_parse_from(["krishiv", "-e", "select 1", "--json"]).unwrap();
        assert_eq!(cli.sql.output(), Format::Json);
        let cli = Cli::try_parse_from(["krishiv", "-e", "select 1"]).unwrap();
        assert_eq!(cli.sql.output(), Format::Table);
        let cli = Cli::try_parse_from(["krishiv", "-e", "select 1", "-o", "csv"]).unwrap();
        assert_eq!(cli.sql.output(), Format::Csv);
        assert!(Cli::try_parse_from(["krishiv", "-e", "x", "--json", "-o", "csv"]).is_err());

        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(vec![statement("succeeded"), page(&json!([[1, "a"]]), None)]);
        let env = signed_in(dir.path(), &fake.url());
        let mut a = args("select 1");
        a.json = true;
        let (code, out, err) = run_with(&a, env);
        assert_eq!(code, 0, "{err}");
        assert_eq!(
            out,
            "{\"columns\":[\"id\",\"name\"],\"rows\":[[1,\"a\"]]}\n"
        );
    }

    #[test]
    fn held_formats_stop_at_their_row_limit() {
        for format in [Format::Table, Format::Json] {
            let mut o = Output::new(format);
            o.limit = 2;
            let mut out = Vec::new();
            let mut err = Vec::new();
            o.start(vec!["a".to_owned()], &mut out, &mut err).unwrap();
            o.page("/r", &[json!([1]), json!([2])], &mut out).unwrap();
            let Err(Stop::Refused(e)) = o.page("/r", &[json!([3])], &mut out) else {
                panic!("no refusal for {format:?}");
            };
            assert!(e.to_string().contains("more than 2 rows"), "{e}");
            assert!(e.to_string().contains("-o csv or -o jsonl"), "{e}");
            assert!(out.is_empty());
        }
        // The streamed formats have no limit.
        let mut o = Output::new(Format::Csv);
        o.limit = 0;
        let mut out = Vec::new();
        o.start(vec!["a".to_owned()], &mut out, &mut Vec::new())
            .unwrap();
        o.page("/r", &[json!([1])], &mut out).unwrap();
        assert_eq!(out, b"a\n1\n");
    }

    /// A writer that fails every write with `kind`.
    struct Failing(ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(self.0))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from(self.0))
        }
    }

    #[test]
    fn a_closed_pipe_ends_quietly_and_other_write_errors_fail() {
        for (kind, want) in [
            (ErrorKind::BrokenPipe, 0),
            (ErrorKind::StorageFull, EXIT_FAILED),
        ] {
            for format in [Format::Csv, Format::Table] {
                let dir = tempfile::tempdir().unwrap();
                let fake = Fake::start(vec![
                    statement("succeeded"),
                    page(&json!([[1, "a"]]), Some("p2")),
                    page(&json!([[2, "b"]]), None),
                ]);
                let env = signed_in(dir.path(), &fake.url());
                let mut a = args("select 1");
                a.format = Some(format);
                let (code, err, _) = run_into(&a, env, &mut Failing(kind));
                assert_eq!(code, want, "{kind:?} {format:?}: {err}");
                if want == 0 {
                    assert_eq!(err, "");
                } else {
                    assert!(err.contains("cannot write the result"), "{err}");
                }
                // CSV stops at the first page; the table writes only after the last.
                let reads = fake.requests().len();
                assert_eq!(
                    reads,
                    if format == Format::Csv { 2 } else { 3 },
                    "{format:?}"
                );
            }
        }
    }
}
