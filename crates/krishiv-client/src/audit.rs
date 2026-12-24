// SPDX-License-Identifier: Apache-2.0
//! `krishiv audit`: search a workspace's audit log and read one record.

use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::api::{self, PlatformError};
use crate::duration::seconds;
use crate::routes::{MAX_PAGES, Routes, principal, table, text};
use crate::sql::segment;
use crate::token_store::StoreEnv;

/// The most records one request asks for.
const PAGE: usize = 1000;

/// `krishiv audit`.
#[derive(Debug, clap::Args)]
pub struct AuditArgs {
    #[command(subcommand)]
    pub(crate) command: AuditCommand,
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

/// What to do with the audit log.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum AuditCommand {
    /// Find records, newest first.
    Search(Search),
    /// Show one record.
    Show {
        /// Its id.
        id: String,
    },
    /// List the actions the audit log records.
    Actions,
}

/// What `audit search` looks for.
#[derive(Debug, clap::Args)]
pub(crate) struct Search {
    /// Whose action it is: the id of a person or service principal.
    #[arg(long, value_name = "ID")]
    principal: Option<String>,
    /// The agent that acted for them: its id.
    #[arg(long, value_name = "ID")]
    actor: Option<String>,
    /// The action, or the start of one ending in a dot, such as `compute.`.
    #[arg(long)]
    action: Option<String>,
    /// How it ended.
    #[arg(long, value_enum)]
    outcome: Option<Outcome>,
    /// From this time on: RFC 3339, or how long ago, such as `2h` (default: 24 hours before `--until`; less than 31 days).
    #[arg(long, value_name = "TIME")]
    since: Option<String>,
    /// Up to this time: RFC 3339, or how long ago (default: now).
    #[arg(long, value_name = "TIME")]
    until: Option<String>,
    /// The most records to print.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=10_000))]
    limit: u32,
}

/// How an audited action ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Outcome {
    /// It was done.
    Allowed,
    /// It was refused.
    Denied,
    /// It was allowed and failed.
    Failed,
}

/// Runs `krishiv audit`; the process exit code.
pub fn run_audit(args: &AuditArgs) -> i32 {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let workspace = std::env::var("KRISHIV_WORKSPACE")
        .ok()
        .filter(|v| !v.is_empty());
    let result = audit(
        args,
        workspace.as_deref(),
        &StoreEnv::from_process(),
        SystemTime::now(),
        &mut out,
    );
    api::finish(result, "audit", args.json, &mut err)
}

/// `audit` over `env` at `now`.
pub(crate) fn audit(
    args: &AuditArgs,
    default_workspace: Option<&str>,
    env: &StoreEnv,
    now: SystemTime,
    out: &mut dyn Write,
) -> Result<(), PlatformError> {
    // The actions are the platform's, not a workspace's.
    if matches!(args.command, AuditCommand::Actions) {
        let s = Routes::open(args.profile.as_deref(), env)?;
        actions(out, args.json, &s.get("/api/v1/audit/actions")?);
        return Ok(());
    }
    let query = match &args.command {
        AuditCommand::Search(search) => search.query(now)?,
        _ => String::new(),
    };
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
    let base = format!("/api/v1/w/{}/audit", segment(&s.workspace(workspace)?));
    match &args.command {
        AuditCommand::Search(search) => {
            let limit = usize::try_from(search.limit).unwrap_or(usize::MAX);
            let (found, more) = search_pages(&s, &base, &query, limit)?;
            if args.json {
                let _ = writeln!(out, "{}", json!({"items": found, "more": more}));
            } else {
                records(out, &found);
                if more {
                    let _ = writeln!(out, "there are more: raise --limit or narrow the search");
                }
            }
        }
        AuditCommand::Show { id } => {
            let r = s.get(&format!("{base}/{}", segment(id)))?;
            if args.json {
                let _ = writeln!(out, "{r}");
            } else {
                show(out, &r);
            }
        }
        AuditCommand::Actions => {}
    }
    Ok(())
}

impl Search {
    /// The query parameters of the filters, each with its leading `&`.
    fn query(&self, now: SystemTime) -> Result<String, PlatformError> {
        let outcome = self.outcome.map(|o| {
            match o {
                Outcome::Allowed => "allowed",
                Outcome::Denied => "denied",
                Outcome::Failed => "failed",
            }
            .to_owned()
        });
        let since = time("--since", self.since.as_deref(), now)?;
        let until = time("--until", self.until.as_deref(), now)?;
        let mut query = String::new();
        for (key, value) in [
            ("principal", self.principal.as_ref()),
            ("actor", self.actor.as_ref()),
            ("action", self.action.as_ref()),
            ("outcome", outcome.as_ref()),
            ("from", since.as_ref()),
            ("to", until.as_ref()),
        ] {
            if let Some(value) = value {
                query.push_str(&format!("&{key}={}", segment(value)));
            }
        }
        Ok(query)
    }
}

/// The time `given` names, as RFC 3339 in UTC: a time, or a duration as that long before `now`.
fn time(flag: &str, given: Option<&str>, now: SystemTime) -> Result<Option<String>, PlatformError> {
    let Some(given) = given else {
        return Ok(None);
    };
    if let Some((at, nanos)) = api::epoch_of(given) {
        let at = u64::try_from(at).map_err(|_| {
            PlatformError::Usage(format!("{flag} `{}` is before 1970", api::clean(given)))
        })?;
        return Ok(Some(if nanos == 0 {
            api::rfc3339(at)
        } else {
            api::rfc3339_precise(UNIX_EPOCH + Duration::new(at, nanos))
        }));
    }
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    seconds(given)
        .ok()
        .and_then(|ago| now.checked_sub(ago))
        .map(|at| Some(api::rfc3339(at)))
        .ok_or_else(|| {
            PlatformError::Usage(format!(
                "{flag} `{}` is neither an RFC 3339 time nor a duration such as 2h or 7d",
                api::clean(given)
            ))
        })
}

/// Up to `limit` records, and whether there are more. Each request is itself audited, so no more pages are read
/// than `limit` needs, and never more than `MAX_PAGES`.
fn search_pages(
    s: &Routes,
    base: &str,
    query: &str,
    limit: usize,
) -> Result<(Vec<Value>, bool), PlatformError> {
    let mut found: Vec<Value> = Vec::new();
    let mut next: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut url = format!(
            "{base}?page_size={}{query}",
            (limit - found.len()).min(PAGE)
        );
        if let Some(token) = &next {
            url.push_str(&format!("&page_token={}", segment(token)));
        }
        let mut page = s.get(&url)?;
        let Some(Value::Array(items)) = page.get_mut("items").map(Value::take) else {
            return Err(api::missing("audit", "items"));
        };
        let empty = items.is_empty();
        found.extend(items);
        let before = next.take();
        next = page
            .get("next_page_token")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if found.len() >= limit {
            let more = next.is_some() || found.len() > limit;
            found.truncate(limit);
            return Ok((found, more));
        }
        // A page that brings nothing and does not move on would be asked for for ever.
        if next.is_none() || (empty && next == before) {
            return Ok((found, false));
        }
    }
    Ok((found, true))
}

fn records(out: &mut dyn Write, found: &[Value]) {
    let rows: Vec<Vec<String>> = found
        .iter()
        .map(|r| {
            vec![
                text(r, "at"),
                text(r, "outcome"),
                text(r, "action"),
                who(r),
                object(r),
                text(r, "id"),
            ]
        })
        .collect();
    table(out, &["AT", "OUTCOME", "ACTION", "BY", "ON", "ID"], &rows);
}

/// Whose action `r` is, and the agent that acted for them.
fn who(r: &Value) -> String {
    let by = principal(r, "principal");
    match principal(r, "actor").as_str() {
        "-" => by,
        actor if actor == by => by,
        actor => format!("{by} via {actor}"),
    }
}

/// What `r` acted on: its kind, and its name or else its id.
fn object(r: &Value) -> String {
    let Some(o) = r.get("object").filter(|o| o.is_object()) else {
        return "-".to_owned();
    };
    match principal(r, "object").as_str() {
        "-" => text(o, "kind"),
        name => format!("{} {name}", text(o, "kind")),
    }
}

fn show(out: &mut dyn Write, r: &Value) {
    let _ = writeln!(out, "{}", text(r, "id"));
    for (label, value) in [
        ("at", text(r, "at")),
        ("action", text(r, "action")),
        ("outcome", text(r, "outcome")),
        ("reason", text(r, "reason_class")),
        ("by", who(r)),
        ("on", object(r)),
        ("privilege", text(r, "privilege")),
        ("source", text(r, "source")),
        ("client", text(r, "client")),
        ("address", text(r, "client_ip")),
        ("compute", text(r, "compute_id")),
        ("query", text(r, "query_id")),
        ("support id", text(r, "support_id")),
    ] {
        if value != "-" {
            let _ = writeln!(out, "{label}: {value}");
        }
    }
    if let Some(n) = r.get("repeat_count").and_then(Value::as_u64) {
        let _ = writeln!(out, "times: {n}");
    }
    let none = |v: String| if v == "-" { "(none)".to_owned() } else { v };
    for c in r
        .get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let _ = writeln!(
            out,
            "changed {}: {} -> {}",
            text(c, "field"),
            none(text(c, "from")),
            none(text(c, "to"))
        );
    }
    if let Some(details) = r.get("details").and_then(Value::as_object) {
        for (key, value) in details {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            let _ = writeln!(out, "{}: {}", api::clean(key), api::clean(&value));
        }
    }
}

fn actions(out: &mut dyn Write, json_output: bool, answer: &Value) {
    if json_output {
        let _ = writeln!(out, "{answer}");
        return;
    }
    let rows: Vec<Vec<String>> = answer
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| vec![text(a, "action"), text(a, "resource"), text(a, "verb")])
        .collect();
    table(out, &["ACTION", "RESOURCE", "VERB"], &rows);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{Fake, Reply};
    use crate::testing::{list, ok, signed_in};
    use clap::Parser;

    const WS: &str = "ws_01jde6x3rgf8xsrbaebxn7q34x";

    #[derive(Debug, clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: AuditArgs,
    }

    fn run(words: &str, replies: Vec<Reply>) -> (String, Vec<String>, Result<(), i32>) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(replies);
        let env = signed_in(dir.path(), &fake.url());
        let args = Cli::parse_from(std::iter::once("audit").chain(words.split(' '))).args;
        let mut out = Vec::new();
        // 2026-12-24T12:00:00Z
        let now = UNIX_EPOCH + Duration::from_secs(1_798_113_600);
        let result = audit(&args, Some(WS), &env, now, &mut out).map_err(|e| e.exit_code());
        let requests = fake
            .requests()
            .iter()
            .map(|r| r.line().replace(&format!("/api/v1/w/{WS}/"), ""))
            .collect();
        (String::from_utf8(out).unwrap(), requests, result)
    }

    fn record(id: &str) -> Value {
        json!({"id": id, "at": "2026-12-24T11:00:00Z", "source": "api", "action": "compute.start",
               "outcome": "denied", "reason_class": "PERMISSION_DENIED",
               "principal": {"id": "usr_1", "kind": "user", "name": "Asha"},
               "actor": {"id": "sp_1", "kind": "agent", "name": "nightly"},
               "object": {"kind": "compute", "id": "cmp_1", "name": "etl"},
               "changes": [{"field": "size", "from": null, "to": "M"}],
               "repeat_count": 3, "details": {"attempt": 2, "note": "again"}})
    }

    fn page(ids: &[&str], next: Option<&str>) -> Reply {
        let items: Vec<Value> = ids.iter().map(|id| record(id)).collect();
        ok(&json!({"items": items, "next_page_token": next}))
    }

    #[test]
    fn search_sends_its_filters() {
        let (out, requests, result) = run(
            "search --principal usr_1 --actor sp_1 --action compute. --outcome denied --since 2h \
             --until 2026-12-24T11:30:00.5+01:00",
            vec![list(&[record("aud_1")])],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            requests,
            [
                "GET audit?page_size=50&principal=usr_1&actor=sp_1&action=compute.&outcome=denied\
              &from=2026-12-24T10%3A00%3A00Z&to=2026-12-24T10%3A30%3A00.500000000Z"
            ]
        );
        assert!(
            out.contains("Asha via nightly") && out.contains("compute etl"),
            "{out}"
        );
    }

    #[test]
    fn search_reads_no_more_pages_than_the_limit_needs() {
        let (out, requests, result) = run(
            "search --limit 3",
            vec![page(&["a", "b"], Some("t 1")), page(&["c"], Some("t2"))],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            requests,
            [
                "GET audit?page_size=3",
                "GET audit?page_size=1&page_token=t%201"
            ]
        );
        assert!(out.contains("there are more"), "{out}");

        let (out, _, _) = run("search --limit 3 --json", vec![page(&["a"], None)]);
        let answer: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(answer, json!({"items": [record("a")], "more": false}));
    }

    #[test]
    fn search_asks_for_what_is_missing_and_ends() {
        let ids: Vec<String> = (0..1000).map(|n| format!("aud_{n}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let (_, requests, result) = run(
            "search --limit 1500",
            vec![page(&ids, Some("t1")), page(&["last"], None)],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            requests,
            [
                "GET audit?page_size=1000",
                "GET audit?page_size=500&page_token=t1"
            ]
        );

        // An empty page that does not move on.
        let stuck = vec![page(&[], Some("t1")), page(&[], Some("t1"))];
        let (_, requests, result) = run("search", stuck);
        assert_eq!((requests.len(), result), (2, Ok(())));

        // Empty pages that always move on.
        let endless = (0..MAX_PAGES)
            .map(|n| page(&[], Some(&format!("t{n}"))))
            .collect();
        let (out, requests, result) = run("search", endless);
        assert_eq!((requests.len(), result), (MAX_PAGES, Ok(())));
        assert!(out.contains("there are more"), "{out}");
    }

    #[test]
    fn a_time_that_is_none_is_usage() {
        for words in [
            "search --since yesterday",
            "search --until 99999d",
            "search --since 1969-12-31T23:00:00Z",
            "search --since 2026-02-29T00:00:00Z",
        ] {
            let (_, requests, result) = run(words, Vec::new());
            assert_eq!(result, Err(api::EXIT_USAGE), "{words}");
            assert!(requests.is_empty());
        }
    }

    #[test]
    fn show_prints_what_the_record_holds() {
        let (out, requests, result) = run("show aud_1", vec![ok(&record("aud_1"))]);
        assert_eq!(result, Ok(()));
        assert_eq!(requests, ["GET audit/aud_1"]);
        for part in [
            "reason: PERMISSION_DENIED",
            "times: 3",
            "changed size: (none) -> M",
            "attempt: 2",
            "note: again",
        ] {
            assert!(out.contains(part), "{part}: {out}");
        }
        assert!(!out.contains("compute: "), "{out}");
    }

    #[test]
    fn actions_need_no_workspace() {
        let answer = json!({"actions": [{"action": "compute.start", "resource": "compute", "verb": "start"}]});
        let (out, requests, result) = run("actions", vec![ok(&answer)]);
        assert_eq!(result, Ok(()));
        assert_eq!(requests, ["GET /api/v1/audit/actions"]);
        assert!(out.contains("compute.start"), "{out}");
    }
}
