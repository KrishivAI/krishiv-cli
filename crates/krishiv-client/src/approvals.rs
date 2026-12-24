// SPDX-License-Identifier: Apache-2.0
//! `krishiv approvals`: the proposals agents have filed in a workspace, and the person's decision on each.

use std::io::{BufRead, IsTerminal, Write};
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::api::{self, PlatformError};
use crate::routes::{Routes, principal, table, text};
use crate::sql::segment;
use crate::token_store::StoreEnv;

/// `krishiv approvals`.
#[derive(Debug, clap::Args)]
pub struct ApprovalsArgs {
    #[command(subcommand)]
    pub(crate) command: Option<ApprovalsCommand>,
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

/// What to do with proposals; `list` when nothing is named.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum ApprovalsCommand {
    /// List proposals: the ones that wait for a decision.
    List {
        /// Which.
        #[arg(long, value_enum, default_value_t = State::Open)]
        state: State,
    },
    /// Show a proposal in full.
    Show {
        /// The proposal (`prp_...`).
        id: String,
    },
    /// Show a proposal and, once confirmed, apply it.
    Accept {
        /// The proposal.
        id: String,
        /// Do not ask before applying.
        #[arg(long)]
        yes: bool,
    },
    /// Refuse a proposal.
    Reject {
        /// The proposal.
        id: String,
    },
}

/// Which proposals `list` shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum State {
    /// Those that wait for a decision.
    #[default]
    Open,
    /// Every one.
    All,
}

/// Where the confirmation of `accept` comes from.
pub(crate) struct Confirm<'a> {
    /// Whether someone is there to answer.
    pub(crate) terminal: bool,
    /// Their answer.
    pub(crate) input: &'a mut dyn BufRead,
}

/// Runs `krishiv approvals`; the process exit code.
pub fn run_approvals(args: &ApprovalsArgs) -> i32 {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let mut stdin = std::io::stdin().lock();
    let terminal = stdin.is_terminal() && std::io::stdout().is_terminal();
    let workspace = std::env::var("KRISHIV_WORKSPACE")
        .ok()
        .filter(|v| !v.is_empty());
    let result = approvals(
        args,
        workspace.as_deref(),
        &StoreEnv::from_process(),
        &mut Confirm {
            terminal,
            input: &mut stdin,
        },
        &mut out,
    );
    api::finish(result, "approvals", args.json, &mut err)
}

/// `approvals` over `env`.
pub(crate) fn approvals(
    args: &ApprovalsArgs,
    default_workspace: Option<&str>,
    env: &StoreEnv,
    confirm: &mut Confirm<'_>,
    out: &mut dyn Write,
) -> Result<(), PlatformError> {
    let name = args
        .workspace
        .as_deref()
        .or(default_workspace)
        .ok_or_else(|| {
            PlatformError::Usage(
                "name a workspace with --workspace or KRISHIV_WORKSPACE".to_owned(),
            )
        })?;
    let s = Routes::open(args.profile.as_deref(), env)?;
    let base = format!("/api/v1/w/{}/proposals", segment(&s.workspace(name)?));
    let one = |id: &str| format!("{base}/{}", segment(id));
    let open = ApprovalsCommand::List { state: State::Open };
    match args.command.as_ref().unwrap_or(&open) {
        ApprovalsCommand::List { state } => {
            let mut all = s.list(&base)?;
            // The route has no filter.
            if *state == State::Open {
                all.retain(|p| p.get("state").and_then(Value::as_str) == Some("open"));
            }
            if args.json {
                let _ = writeln!(out, "{}", json!({"items": all}));
            } else {
                let rows: Vec<Vec<String>> = all
                    .iter()
                    .map(|p| {
                        vec![
                            text(p, "id"),
                            text(p, "state"),
                            principal(p, "proposer"),
                            text(p, "expires_at"),
                            text(p, "summary"),
                        ]
                    })
                    .collect();
                table(out, &["ID", "STATE", "BY", "EXPIRES", "SUMMARY"], &rows);
            }
        }
        ApprovalsCommand::Show { id } => {
            let p = s.get(&one(id))?;
            if args.json {
                let _ = writeln!(out, "{p}");
            } else {
                show(out, &p);
            }
        }
        ApprovalsCommand::Accept { id, yes } => {
            if !*yes && (args.json || !confirm.terminal) {
                return Err(PlatformError::Usage(
                    "nobody to ask: read the proposal with `krishiv approvals show`, then add --yes"
                        .to_owned(),
                ));
            }
            let p = s.get(&one(id))?;
            waiting(&p, &api::rfc3339_precise(SystemTime::now()))?;
            if !*yes {
                show(out, &p);
                // What the person has not seen is not accepted from a prompt.
                if p.pointer("/payload/held").and_then(Value::as_str) != Some("here")
                    || p.pointer("/payload/arguments").is_none_or(Value::is_null)
                {
                    return Err(PlatformError::Usage(format!(
                        "the change of {} is not shown here; read it in the console and accept it there",
                        api::clean(id)
                    )));
                }
                let _ = write!(out, "Apply this change? [y/N] ");
                let _ = out.flush();
                let mut reply = String::new();
                confirm
                    .input
                    .read_line(&mut reply)
                    .map_err(|e| PlatformError::Other(format!("could not read the answer: {e}")))?;
                if !matches!(reply.trim(), "y" | "Y" | "yes") {
                    return Err(PlatformError::Other("not accepted".to_owned()));
                }
            }
            decided(
                out,
                args.json,
                &s.post(&format!("{}:accept", one(id)), None)?,
            );
        }
        ApprovalsCommand::Reject { id } => {
            decided(
                out,
                args.json,
                &s.post(&format!("{}:reject", one(id)), None)?,
            );
        }
    }
    Ok(())
}

/// That `p` still waits for a decision at `now` (RFC 3339 UTC).
fn waiting(p: &Value, now: &str) -> Result<(), PlatformError> {
    let state = text(p, "state");
    if state != "open" {
        return Err(PlatformError::Other(format!(
            "{} is {state}, not open: there is nothing to accept",
            text(p, "id")
        )));
    }
    // A time that cannot be read is left to the platform, which decides.
    let expires = text(p, "expires_at");
    if api::epoch_of(&expires)
        .zip(api::epoch_of(now))
        .is_some_and(|(e, n)| e <= n)
    {
        return Err(PlatformError::Other(format!(
            "{} expired at {expires}",
            text(p, "id")
        )));
    }
    Ok(())
}

fn decided(out: &mut dyn Write, json_output: bool, p: &Value) {
    if json_output {
        let _ = writeln!(out, "{p}");
    } else {
        let _ = writeln!(out, "{} is now {}", text(p, "id"), text(p, "state"));
        if p.get("error_class").is_some_and(Value::is_string) {
            let _ = writeln!(out, "error: {}", text(p, "error_class"));
        }
    }
}

fn show(out: &mut dyn Write, p: &Value) {
    let _ = writeln!(out, "{} ({})", text(p, "id"), text(p, "state"));
    let _ = writeln!(out, "proposed by: {}", principal(p, "proposer"));
    for (label, key) in [
        ("summary", "summary"),
        ("action", "verb"),
        ("object type", "object_type"),
        ("object", "object_id"),
        ("target", "target"),
        ("created", "created_at"),
        ("expires", "expires_at"),
    ] {
        let _ = writeln!(out, "{label}: {}", text(p, key));
    }
    match p.get("payload") {
        Some(payload) if payload.get("held").and_then(Value::as_str) == Some("here") => {
            let Some(arguments) = payload.get("arguments").filter(|a| !a.is_null()) else {
                let _ = writeln!(out, "change: not in the platform's answer");
                return;
            };
            // JSON escapes control characters; `clean` also removes the ones that reorder text.
            let pretty = serde_json::to_string_pretty(arguments).unwrap_or_default();
            let _ = writeln!(out, "change:");
            for line in pretty.lines() {
                let _ = writeln!(out, "  {}", api::clean(line));
            }
        }
        Some(payload) => {
            let _ = writeln!(
                out,
                "change: stored in the organization's storage (sha256 {}); not shown here",
                text(payload, "sha256")
            );
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{Fake, Reply};
    use crate::testing::{list, ok, signed_in};

    const WS: &str = "ws_01jde6x3rgf8xsrbaebxn7q34x";

    fn proposal(state: &str, held: &str) -> Value {
        json!({"id": "prp_1", "state": state, "summary": "drop t", "verb": "drop",
               "proposer": {"kind": "agent", "id": "sp_1", "name": "nightly"},
               "payload": {"held": held, "arguments": {"table": "t"}, "sha256": "ab"}})
    }

    fn run(
        command: Option<ApprovalsCommand>,
        terminal: bool,
        typed: &str,
        replies: Vec<Reply>,
    ) -> (String, Vec<String>, Result<(), i32>) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(replies);
        let env = signed_in(dir.path(), &fake.url());
        let args = ApprovalsArgs {
            command,
            workspace: None,
            profile: None,
            json: false,
        };
        let mut input = typed.as_bytes();
        let mut out = Vec::new();
        let mut confirm = Confirm {
            terminal,
            input: &mut input,
        };
        let result =
            approvals(&args, Some(WS), &env, &mut confirm, &mut out).map_err(|e| e.exit_code());
        let requests = fake
            .requests()
            .iter()
            .map(crate::fake::Request::line)
            .collect();
        (String::from_utf8(out).unwrap(), requests, result)
    }

    fn accept(yes: bool) -> Option<ApprovalsCommand> {
        Some(ApprovalsCommand::Accept {
            id: "prp_1".into(),
            yes,
        })
    }

    #[test]
    fn list_is_the_default() {
        let (out, requests, result) = run(None, false, "", vec![list(&[proposal("open", "here")])]);
        assert_eq!(result, Ok(()));
        assert_eq!(
            requests,
            [format!("GET /api/v1/w/{WS}/proposals?page_size=1000")]
        );
        assert!(out.contains("nightly") && out.contains("drop t"), "{out}");
    }

    #[test]
    fn accept_shows_the_change_and_applies_it_on_yes_only() {
        let (out, requests, result) = run(
            accept(false),
            true,
            "y\n",
            vec![
                ok(&proposal("open", "here")),
                ok(&proposal("applied", "here")),
            ],
        );
        assert_eq!(result, Ok(()));
        assert!(
            out.contains("\"table\": \"t\"") && out.contains("is now applied"),
            "{out}"
        );
        assert_eq!(
            requests[1],
            format!("POST /api/v1/w/{WS}/proposals/prp_1:accept")
        );
        let (_, requests, result) = run(
            accept(false),
            true,
            "\n",
            vec![ok(&proposal("open", "here"))],
        );
        assert_eq!(result, Err(crate::api::EXIT_FAILED));
        assert_eq!(requests.len(), 1);
    }

    #[test]
    fn accept_without_a_terminal_or_a_visible_change_needs_the_flag() {
        let (_, requests, result) = run(accept(false), false, "", Vec::new());
        assert_eq!(result, Err(crate::api::EXIT_USAGE));
        assert!(requests.is_empty());
        let (out, requests, result) = run(
            accept(false),
            true,
            "y\n",
            vec![ok(&proposal("open", "storage"))],
        );
        assert_eq!(result, Err(crate::api::EXIT_USAGE));
        assert_eq!(requests.len(), 1);
        assert!(out.contains("sha256 ab"), "{out}");
        let (_, requests, result) = run(
            accept(true),
            false,
            "",
            vec![
                ok(&proposal("open", "storage")),
                ok(&proposal("applied", "here")),
            ],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn a_change_that_is_not_in_the_answer_is_not_asked_about() {
        let mut bare = proposal("open", "here");
        bare["payload"] = json!({"held": "here", "sha256": "ab"});
        let (out, requests, result) = run(accept(false), true, "y\n", vec![ok(&bare)]);
        assert_eq!(result, Err(crate::api::EXIT_USAGE));
        assert_eq!(requests.len(), 1);
        assert!(!out.contains("null") && !out.contains("[y/N]"), "{out}");
    }

    #[test]
    fn an_expiry_with_an_offset_is_read_as_its_instant() {
        let mut p = proposal("open", "here");
        p["expires_at"] = json!("2027-01-01T11:00:00-01:00");
        assert!(waiting(&p, "2027-01-01T11:30:00Z").is_ok());
        assert!(waiting(&p, "2027-01-01T12:00:00Z").is_err());
        p["expires_at"] = json!("2027-01-01T12:00:00.900Z");
        assert!(waiting(&p, "2027-01-01T12:00:00.100000000Z").is_ok());
        assert!(waiting(&p, "2027-01-01T12:00:00.900000000Z").is_err());
    }

    #[test]
    fn nothing_but_an_open_unexpired_proposal_is_accepted() {
        let mut old = proposal("open", "here");
        old["expires_at"] = json!("2020-01-01T00:00:00Z");
        for found in [proposal("rejected", "here"), old] {
            for yes in [false, true] {
                let (_, requests, result) = run(accept(yes), true, "y\n", vec![ok(&found)]);
                assert_eq!(result, Err(crate::api::EXIT_FAILED));
                assert_eq!(requests.len(), 1);
            }
        }
    }

    #[test]
    fn list_shows_open_proposals_unless_all_are_asked_for() {
        let mut done = proposal("applied", "here");
        done["id"] = json!("prp_2");
        let both = || vec![list(&[proposal("open", "here"), done.clone()])];
        let (out, ..) = run(None, false, "", both());
        assert!(out.contains("prp_1") && !out.contains("prp_2"), "{out}");
        let all = Some(ApprovalsCommand::List { state: State::All });
        let (out, ..) = run(all, false, "", both());
        assert!(out.contains("prp_2"), "{out}");
    }

    #[test]
    fn show_and_reject() {
        let (out, ..) = run(
            Some(ApprovalsCommand::Show { id: "prp_1".into() }),
            false,
            "",
            vec![ok(&proposal("open", "here"))],
        );
        assert!(out.contains("proposed by: nightly"), "{out}");
        let (out, requests, _) = run(
            Some(ApprovalsCommand::Reject { id: "prp_1".into() }),
            false,
            "",
            vec![ok(&proposal("rejected", "here"))],
        );
        assert_eq!(
            requests,
            [format!("POST /api/v1/w/{WS}/proposals/prp_1:reject")]
        );
        assert!(out.contains("is now rejected"), "{out}");
    }
}
