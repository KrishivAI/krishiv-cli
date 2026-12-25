// SPDX-License-Identifier: Apache-2.0
//! `krishiv agent`: create, list, show, review, admit, suspend and resume agents, and their credentials.

use std::io::Write;

use serde_json::{Value, json};

use crate::api::{self, PlatformError};
use crate::platform::shell_word;
use crate::routes::{Routes, principal, table, text};
use crate::sql::segment;
use crate::token_store::StoreEnv;

const AGENTS: &str = "/api/v1/org/agents";

/// `krishiv agent`.
#[derive(Debug, clap::Args)]
pub struct AgentArgs {
    #[command(subcommand)]
    pub(crate) command: AgentCommand,
    /// The profile (default `KRISHIV_PROFILE`, else `default`).
    #[arg(short = 'p', long, global = true)]
    pub(crate) profile: Option<String>,
    /// Print JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,
}

/// What to do with agents. An agent is named by its name or its id (`sp_...`).
#[derive(Debug, clap::Subcommand)]
pub(crate) enum AgentCommand {
    /// Create an agent.
    Create {
        /// Its name.
        name: String,
        /// Who answers for it: `me`, a person id (`usr_...`) or a team id (`team_...`).
        #[arg(long, default_value = "me")]
        owner: String,
        /// What it is for.
        #[arg(long)]
        purpose: String,
        /// What runs it.
        #[arg(long)]
        software: Option<String>,
    },
    /// List agents.
    List {
        /// Only this owner's: `me`, a person id or a team id.
        #[arg(long)]
        owner: Option<String>,
        /// Only those admitted to this workspace.
        #[arg(short = 'w', long)]
        workspace: Option<String>,
    },
    /// Show one agent.
    Show {
        /// The agent.
        agent: String,
    },
    /// Show an agent's workspaces and credentials, with the command that takes each one away. Roles and
    /// grants are not listed: this is not the full access review.
    Review {
        /// The agent.
        agent: String,
    },
    /// Manage an agent's credentials.
    Credential {
        #[command(subcommand)]
        command: CredentialCommand,
    },
    /// Admit an agent to a workspace.
    Admit {
        /// The agent.
        agent: String,
        /// The workspace.
        #[arg(short = 'w', long)]
        workspace: String,
    },
    /// Take an agent out of a workspace.
    Remove {
        /// The agent.
        agent: String,
        /// The workspace.
        #[arg(short = 'w', long)]
        workspace: String,
    },
    /// Stop an agent: its tokens stop working.
    Suspend {
        /// The agent.
        agent: String,
        /// Why.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Let a suspended agent work again.
    Resume {
        /// The agent.
        agent: String,
    },
}

/// What to do with an agent's credentials.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum CredentialCommand {
    /// Make a credential. Its secret is shown once.
    New {
        /// The agent.
        agent: String,
        /// When it ends (RFC 3339, e.g. `2027-03-01T00:00:00Z`).
        #[arg(long)]
        expires_at: Option<String>,
    },
    /// List an agent's credentials.
    List {
        /// The agent.
        agent: String,
    },
    /// End a credential.
    Revoke {
        /// The agent.
        agent: String,
        /// The credential (`agc_...`).
        credential: String,
    },
}

/// Runs `krishiv agent`; the process exit code.
pub fn run_agent(args: &AgentArgs) -> i32 {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let result = agent(args, &StoreEnv::from_process(), &mut out, &mut err);
    api::finish(result, "agent", args.json, &mut err)
}

/// `agent` over `env`.
pub(crate) fn agent(
    args: &AgentArgs,
    env: &StoreEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), PlatformError> {
    let s = Routes::open(args.profile.as_deref(), env)?;
    match &args.command {
        AgentCommand::Create {
            name,
            owner,
            purpose,
            software,
        } => {
            let mut body = json!({"name": name, "purpose": purpose, "owner": owner_of(&s, owner)?});
            if let Some(software) = software {
                body["software"] = json!(software);
            }
            let made = s.post(AGENTS, Some(&body))?;
            if args.json {
                let _ = writeln!(out, "{made}");
            } else {
                show(out, &made);
            }
        }
        AgentCommand::List { owner, workspace } => {
            // Before the list is read, so that a mistyped owner costs no request for it.
            let owner = match owner {
                Some(owner) => Some(owner_of(&s, owner)?["id"].clone()),
                None => None,
            };
            let path = match workspace {
                Some(w) => format!("/api/v1/w/{}/agents", segment(&s.workspace(w)?)),
                None => AGENTS.to_owned(),
            };
            let mut all = s.list(&path)?;
            if let Some(id) = owner {
                all.retain(|a| a.pointer("/owner/id") == Some(&id));
            }
            if args.json {
                let _ = writeln!(out, "{}", json!({"items": all}));
            } else {
                let rows: Vec<Vec<String>> = all
                    .iter()
                    .map(|a| {
                        vec![
                            text(a, "name"),
                            text(a, "state"),
                            principal(a, "owner"),
                            text(a, "id"),
                        ]
                    })
                    .collect();
                table(out, &["NAME", "STATE", "OWNER", "ID"], &rows);
            }
        }
        AgentCommand::Show { agent } => {
            let found = find(&s, agent)?;
            if args.json {
                let _ = writeln!(out, "{found}");
            } else {
                show(out, &found);
            }
        }
        AgentCommand::Review { agent } => {
            let profile = api::profile_name(args.profile.as_deref());
            review(&s, agent, &profile, args.json, out, err)?;
        }
        AgentCommand::Credential { command } => {
            let profile = api::profile_name(args.profile.as_deref());
            credential(&s, command, &profile, args.json, out, err)?;
        }
        AgentCommand::Admit { agent, workspace } => {
            let id = id_of(&s, agent)?;
            let ws = s.workspace(workspace)?;
            let admitted = s.post(
                &format!("/api/v1/w/{}/agents", segment(&ws)),
                Some(&json!({"agent": id})),
            )?;
            if args.json {
                let _ = writeln!(out, "{admitted}");
            } else {
                let _ = writeln!(
                    out,
                    "Admitted {} to {}. It can do nothing there until it is granted something.",
                    text(&admitted, "name"),
                    api::clean(workspace)
                );
            }
        }
        AgentCommand::Remove { agent, workspace } => {
            let id = id_of(&s, agent)?;
            let ws = s.workspace(workspace)?;
            s.delete(&format!(
                "/api/v1/w/{}/agents/{}",
                segment(&ws),
                segment(&id)
            ))?;
            done(out, args.json, "removed", &id);
        }
        AgentCommand::Suspend { agent, reason } => {
            let id = id_of(&s, agent)?;
            let body = reason
                .as_ref()
                .map_or_else(|| json!({}), |r| json!({"reason": r}));
            s.post(&format!("{AGENTS}/{}:suspend", segment(&id)), Some(&body))?;
            done(out, args.json, "suspended", &id);
        }
        AgentCommand::Resume { agent } => {
            let id = id_of(&s, agent)?;
            s.post(&format!("{AGENTS}/{}:resume", segment(&id)), None)?;
            done(out, args.json, "resumed", &id);
        }
    }
    Ok(())
}

fn done(out: &mut dyn Write, json_output: bool, what: &str, id: &str) {
    if json_output {
        let _ = writeln!(out, "{}", json!({"id": id, "result": what}));
    } else {
        let _ = writeln!(out, "{what} {id}");
    }
}

/// The `AgentOwner` for `--owner`.
fn owner_of(s: &Routes, owner: &str) -> Result<Value, PlatformError> {
    if owner == "me" {
        return Ok(json!({"kind": "person", "id": s.me()?}));
    }
    let kind = if owner.starts_with("usr_") {
        "person"
    } else if owner.starts_with("team_") {
        "team"
    } else {
        return Err(PlatformError::Usage(format!(
            "--owner `{}`: give `me`, a person id (`usr_...`) or a team id (`team_...`)",
            api::clean(owner)
        )));
    };
    Ok(json!({"kind": kind, "id": owner}))
}

/// Whether `agent` has the form of an agent's id; a name may also start with `sp_`.
fn is_id(agent: &str) -> bool {
    agent.strip_prefix("sp_").is_some_and(|rest| {
        rest.len() == 26
            && rest.starts_with(|c| ('0'..='7').contains(&c))
            && rest
                .bytes()
                .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
    })
}

/// The agent named or identified by `agent`.
fn find(s: &Routes, agent: &str) -> Result<Value, PlatformError> {
    if is_id(agent) {
        return s.get(&format!("{AGENTS}/{}", segment(agent)));
    }
    let mut named = s
        .list(AGENTS)?
        .into_iter()
        .filter(|a| a.get("name").and_then(Value::as_str) == Some(agent));
    let found = named.next().ok_or_else(|| {
        PlatformError::NotFound(format!(
            "no agent named `{}` that you can see",
            api::clean(agent)
        ))
    })?;
    if named.next().is_some() {
        return Err(PlatformError::Usage(format!(
            "more than one agent is named `{}`; give the agent id (`sp_...`)",
            api::clean(agent)
        )));
    }
    Ok(found)
}

/// The id of `agent`.
fn id_of(s: &Routes, agent: &str) -> Result<String, PlatformError> {
    if is_id(agent) {
        return Ok(agent.to_owned());
    }
    find(s, agent)?
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| api::missing(AGENTS, "items[].id"))
}

fn show(out: &mut dyn Write, a: &Value) {
    let _ = writeln!(out, "{} ({})", text(a, "name"), text(a, "id"));
    let _ = writeln!(out, "state: {}", text(a, "state"));
    for (label, key) in [
        ("suspended as", "suspended_as"),
        ("suspension reason", "suspension_reason"),
        ("tokens end at", "tokens_end_at"),
        ("software", "software"),
    ] {
        if a.get(key).is_some_and(Value::is_string) {
            let _ = writeln!(out, "{label}: {}", text(a, key));
        }
    }
    let _ = writeln!(out, "owner: {}", principal(a, "owner"));
    let _ = writeln!(out, "purpose: {}", text(a, "purpose"));
    let _ = writeln!(out, "created: {}", text(a, "created_at"));
}

fn credential_rows(all: &[Value]) -> Vec<Vec<String>> {
    all.iter()
        .map(|c| {
            [
                "id",
                "client_id",
                "created_at",
                "expires_at",
                "last_used_at",
            ]
            .iter()
            .map(|k| text(c, k))
            .collect()
        })
        .collect()
}

const CREDENTIAL_HEADER: [&str; 5] = ["ID", "CLIENT ID", "CREATED", "EXPIRES", "LAST USED"];

fn credential(
    s: &Routes,
    command: &CredentialCommand,
    profile: &str,
    json_output: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), PlatformError> {
    let path = |id: &str| format!("{AGENTS}/{}/credentials", segment(id));
    match command {
        CredentialCommand::New { agent, expires_at } => {
            let id = id_of(s, agent)?;
            let url = path(&id);
            let body = expires_at
                .as_ref()
                .map_or_else(|| json!({}), |e| json!({"expires_at": e}));
            let made = s.post(&url, Some(&body))?;
            // The secret is shown once: a credential whose secret did not arrive is named, to be revoked.
            let lost = |e: std::io::Error| {
                PlatformError::Other(format!(
                    "credential {} was made but its secret could not be written ({e}); end it with `krishiv \
                     agent credential revoke {} {} --profile {}`",
                    text(&made, "id"),
                    api::clean(&id),
                    text(&made, "id"),
                    shell_word(profile)
                ))
            };
            if json_output {
                return writeln!(out, "{made}")
                    .and_then(|()| out.flush())
                    .map_err(lost);
            }
            let secret = made
                .get("client_secret")
                .and_then(Value::as_str)
                .ok_or_else(|| api::missing(&url, "client_secret"))?;
            writeln!(
                out,
                "client id:     {}\nclient secret: {}\nexpires:       {}",
                text(&made, "client_id"),
                api::clean(secret),
                text(&made, "expires_at")
            )
            .and_then(|()| out.flush())
            .map_err(lost)?;
            let _ = writeln!(
                err,
                "The secret is not shown again. Keep it in your secret store, never in a prompt or a file in \
                 the repository."
            );
        }
        CredentialCommand::List { agent } => {
            let all = s.list(&path(&id_of(s, agent)?))?;
            if json_output {
                let _ = writeln!(out, "{}", json!({"items": all}));
            } else {
                table(out, &CREDENTIAL_HEADER, &credential_rows(&all));
            }
        }
        CredentialCommand::Revoke { agent, credential } => {
            let url = path(&id_of(s, agent)?);
            s.delete(&format!("{url}/{}", segment(credential)))?;
            done(out, json_output, "revoked", credential);
        }
    }
    Ok(())
}

/// The agent, the workspaces that admit it and its credentials. Grants and roles have no route that lists
/// them by agent, so the output says where to see them.
fn review(
    s: &Routes,
    agent: &str,
    profile: &str,
    json_output: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), PlatformError> {
    let found = find(s, agent)?;
    let id = found
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| api::missing(AGENTS, "id"))?
        .to_owned();
    let mut admitted = Vec::new();
    let mut not_checked = Vec::new();
    for ws in s.list("/api/v1/org/workspaces")? {
        let (ws_id, name) = (text(&ws, "id"), text(&ws, "name"));
        match s.list(&format!("/api/v1/w/{}/agents", segment(&ws_id))) {
            Ok(agents) => {
                if agents
                    .iter()
                    .any(|a| a.get("id").and_then(Value::as_str) == Some(id.as_str()))
                {
                    admitted.push((ws_id, name));
                }
            }
            // One workspace the caller may not read must not hide the others. Every other failure ends the
            // review: it says nothing about the workspaces that were not reached.
            Err(PlatformError::Api(e)) if matches!(e.status, 403 | 404) => {
                // The JSON answer lists these, and stderr is left to the one error object.
                if !json_output {
                    let _ = writeln!(err, "not checked: workspace {name}: {e}");
                }
                not_checked.push(name);
            }
            Err(e) => return Err(e),
        }
    }
    let credentials = s.list(&format!("{AGENTS}/{}/credentials", segment(&id)))?;
    if json_output {
        let _ = writeln!(
            out,
            "{}",
            json!({"agent": found, "workspaces": names(&admitted), "not_checked": not_checked,
                   "credentials": credentials})
        );
        return complete(&not_checked);
    }
    show(out, &found);
    // The commands take the id: a name can hold what a shell would read as more than text.
    let by_id = api::clean(&id);
    // A command copied from here must reach the platform that was reviewed.
    let profile = shell_word(profile);
    let _ = writeln!(out, "\nworkspaces:");
    if admitted.is_empty() {
        let _ = writeln!(out, "  none");
    }
    for (ws_id, name) in &admitted {
        let _ = writeln!(
            out,
            "  {name}    remove: krishiv agent remove {by_id} -w {ws_id} --profile {profile}"
        );
    }
    let _ = writeln!(out, "\ncredentials:");
    table(out, &CREDENTIAL_HEADER, &credential_rows(&credentials));
    let _ = writeln!(
        out,
        "  end one: krishiv agent credential revoke {by_id} <ID> --profile {profile}"
    );
    let _ = writeln!(
        out,
        "\nRoles and grants are not listed here; see the agent in the console."
    );
    complete(&not_checked)
}

fn names(all: &[(String, String)]) -> Vec<&str> {
    all.iter().map(|(_, name)| name.as_str()).collect()
}

/// A review that left workspaces out does not succeed.
fn complete(not_checked: &[String]) -> Result<(), PlatformError> {
    if not_checked.is_empty() {
        return Ok(());
    }
    Err(PlatformError::Other(format!(
        "incomplete: {} workspace(s) not checked",
        not_checked.len()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{Fake, Reply};
    use crate::testing::{list, ok, signed_in};

    const SP: &str = "sp_01jde6x3rgf8xsrbaebxn7q34x";

    fn one_agent() -> Value {
        json!({"id": SP, "name": "nightly", "state": "active", "purpose": "reports",
               "owner": {"kind": "team", "id": "team_1", "name": "data-eng"},
               "created_at": "2026-12-22T00:00:00Z"})
    }

    /// Output, warnings, the requests as line and body, and the exit code of a failure.
    type Ran = (String, String, Vec<(String, String)>, Result<(), i32>);

    fn run(command: AgentCommand, json_output: bool, replies: Vec<Reply>) -> Ran {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(replies);
        let env = signed_in(dir.path(), &fake.url());
        let args = AgentArgs {
            command,
            profile: None,
            json: json_output,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let result = agent(&args, &env, &mut out, &mut err).map_err(|e| e.exit_code());
        let requests = fake
            .requests()
            .iter()
            .map(|r| (r.line(), r.body.clone()))
            .collect();
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
            requests,
            result,
        )
    }

    #[test]
    fn create_sends_the_owner_by_kind() {
        let (out, _, requests, result) = run(
            AgentCommand::Create {
                name: "nightly".into(),
                owner: "team_1".into(),
                purpose: "reports".into(),
                software: Some("cron".into()),
            },
            false,
            vec![Reply::json(201, &one_agent())],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(requests[0].0, "POST /api/v1/org/agents");
        let body: Value = serde_json::from_str(&requests[0].1).unwrap();
        assert_eq!(body["owner"], json!({"kind": "team", "id": "team_1"}));
        assert_eq!(body["software"], "cron");
        assert!(out.contains("owner: data-eng"), "{out}");
    }

    #[test]
    fn an_owner_that_is_no_id_is_a_usage_error() {
        let (_, _, requests, result) = run(
            AgentCommand::List {
                owner: Some("data-eng".into()),
                workspace: None,
            },
            false,
            vec![list(&[])],
        );
        assert_eq!(result, Err(crate::api::EXIT_USAGE));
        assert!(requests.is_empty());
    }

    #[test]
    fn list_keeps_only_the_owners_agents() {
        let other = json!({"id": "sp_2", "name": "other", "state": "active",
                           "owner": {"kind": "person", "id": "usr_2"}});
        let (out, ..) = run(
            AgentCommand::List {
                owner: Some("team_1".into()),
                workspace: None,
            },
            false,
            vec![list(&[one_agent(), other])],
        );
        assert!(out.contains("nightly") && !out.contains("other"), "{out}");
    }

    #[test]
    fn a_name_two_agents_share_changes_nothing() {
        let (_, _, requests, result) = run(
            AgentCommand::Suspend {
                agent: "nightly".into(),
                reason: Some("leak".into()),
            },
            false,
            vec![list(&[one_agent(), one_agent()])],
        );
        assert_eq!(result, Err(crate::api::EXIT_USAGE));
        assert_eq!(requests.len(), 1);
    }

    #[test]
    fn a_name_is_looked_up_and_an_unknown_one_is_not_found() {
        let (_, _, requests, result) = run(
            AgentCommand::Suspend {
                agent: "nightly".into(),
                reason: Some("leak".into()),
            },
            false,
            vec![list(&[one_agent()]), ok(&one_agent())],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            requests[1],
            (
                format!("POST /api/v1/org/agents/{SP}:suspend"),
                r#"{"reason":"leak"}"#.to_owned()
            )
        );
        let (.., result) = run(
            AgentCommand::Show {
                agent: "nobody".into(),
            },
            false,
            vec![list(&[one_agent()])],
        );
        assert_eq!(result, Err(crate::api::EXIT_NOT_FOUND));
    }

    #[test]
    fn a_name_that_starts_like_an_id_is_looked_up() {
        let mut named = one_agent();
        named["name"] = json!("sp_nightly");
        let (_, _, requests, result) = run(
            AgentCommand::Resume {
                agent: "sp_nightly".into(),
            },
            false,
            vec![list(&[named]), ok(&one_agent())],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            requests[1].0,
            format!("POST /api/v1/org/agents/{SP}:resume")
        );
    }

    #[test]
    fn a_secret_that_cannot_be_written_names_the_credential_to_revoke() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        for json in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let made = json!({"id": "agc_1", "client_id": "cid", "client_secret": "s3cret"});
            let fake = Fake::start(vec![Reply::json(201, &made)]);
            let env = signed_in(dir.path(), &fake.url());
            let args = AgentArgs {
                command: AgentCommand::Credential {
                    command: CredentialCommand::New {
                        agent: SP.into(),
                        expires_at: None,
                    },
                },
                profile: Some("default".into()),
                json,
            };
            let failed = agent(&args, &env, &mut Closed, &mut Vec::new()).unwrap_err();
            let said = failed.to_string();
            assert!(
                said.contains(&format!("revoke {SP} agc_1 --profile default")),
                "{said}"
            );
            assert!(!said.contains("s3cret"), "{said}");
        }
    }

    #[test]
    fn a_new_credential_prints_the_secret_once_with_a_warning() {
        let made = json!({"id": "agc_1", "client_id": "cid", "client_secret": "s3cret",
                          "created_at": "a", "expires_at": "b"});
        let (out, err, requests, result) = run(
            AgentCommand::Credential {
                command: CredentialCommand::New {
                    agent: SP.into(),
                    expires_at: None,
                },
            },
            false,
            vec![Reply::json(201, &made)],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            requests[0].0,
            format!("POST /api/v1/org/agents/{SP}/credentials")
        );
        assert!(out.contains("client secret: s3cret"), "{out}");
        assert!(err.contains("not shown again"), "{err}");
    }

    #[test]
    fn revoke_resume_admit_and_remove_use_their_routes() {
        let (_, _, requests, _) = run(
            AgentCommand::Credential {
                command: CredentialCommand::Revoke {
                    agent: SP.into(),
                    credential: "agc_1".into(),
                },
            },
            false,
            vec![Reply::empty(204)],
        );
        assert_eq!(
            requests[0].0,
            format!("DELETE /api/v1/org/agents/{SP}/credentials/agc_1")
        );
        let (_, _, requests, _) = run(
            AgentCommand::Resume { agent: SP.into() },
            true,
            vec![ok(&one_agent())],
        );
        assert_eq!(
            requests[0].0,
            format!("POST /api/v1/org/agents/{SP}:resume")
        );
        let ws = "ws_01jde6x3rgf8xsrbaebxn7q34x";
        let (out, _, requests, _) = run(
            AgentCommand::Admit {
                agent: SP.into(),
                workspace: ws.into(),
            },
            false,
            vec![Reply::json(201, &one_agent())],
        );
        assert_eq!(
            requests[0],
            (
                format!("POST /api/v1/w/{ws}/agents"),
                format!(r#"{{"agent":"{SP}"}}"#)
            )
        );
        assert!(out.contains("granted"), "{out}");
        let (_, _, requests, _) = run(
            AgentCommand::Remove {
                agent: SP.into(),
                workspace: ws.into(),
            },
            false,
            vec![Reply::empty(204)],
        );
        assert_eq!(requests[0].0, format!("DELETE /api/v1/w/{ws}/agents/{SP}"));
    }

    #[test]
    fn review_names_the_workspaces_and_says_which_it_could_not_read() {
        let spaces = list(&[
            json!({"id": "ws_a", "name": "prod"}),
            json!({"id": "ws_b", "name": "secret"}),
        ]);
        let denied = Reply::json(
            403,
            &json!({"error": {"code": "forbidden", "message": "no"}}),
        );
        let (out, err, _, result) = run(
            AgentCommand::Review { agent: SP.into() },
            false,
            vec![
                ok(&one_agent()),
                spaces,
                list(&[one_agent()]),
                denied,
                list(&[json!({"id": "agc_1", "client_id": "cid"})]),
            ],
        );
        assert_eq!(result, Err(crate::api::EXIT_FAILED));
        assert!(
            out.contains(&format!("krishiv agent remove {SP} -w ws_a")),
            "{out}"
        );
        assert!(out.contains("agc_1"), "{out}");
        assert!(err.contains("not checked: workspace secret"), "{err}");
        assert!(out.contains("-w ws_a --profile "), "{out}");
    }

    #[test]
    fn review_json_lists_what_it_did_not_check_and_stops_on_other_failures() {
        let spaces = || list(&[json!({"id": "ws_b", "name": "secret"})]);
        let answer =
            |status: u16| Reply::json(status, &json!({"error": {"code": "x", "message": "no"}}));
        let (out, err, _, result) = run(
            AgentCommand::Review { agent: SP.into() },
            true,
            vec![ok(&one_agent()), spaces(), answer(403), list(&[])],
        );
        assert!(err.is_empty(), "{err}");
        assert_eq!(result, Err(crate::api::EXIT_FAILED));
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["not_checked"], json!(["secret"]));
        let (out, _, requests, result) = run(
            AgentCommand::Review { agent: SP.into() },
            true,
            vec![ok(&one_agent()), spaces(), answer(401)],
        );
        assert_eq!(result, Err(crate::api::EXIT_AUTH));
        assert_eq!(requests.len(), 3);
        assert!(out.is_empty(), "{out}");
    }

    #[test]
    fn list_in_a_workspace_and_credentials_use_their_routes_and_follow_pages() {
        let ws = "ws_01jde6x3rgf8xsrbaebxn7q34x";
        let first = Reply::json(
            200,
            &json!({"items": [one_agent()], "next_page_token": "p 2"}),
        );
        let (out, _, requests, result) = run(
            AgentCommand::List {
                owner: None,
                workspace: Some(ws.into()),
            },
            false,
            vec![first, list(&[])],
        );
        assert_eq!(result, Ok(()));
        assert!(out.contains("nightly"), "{out}");
        assert_eq!(
            requests[1].0,
            format!("GET /api/v1/w/{ws}/agents?page_size=1000&page_token=p%202")
        );
        let (_, _, requests, result) = run(
            AgentCommand::Credential {
                command: CredentialCommand::List { agent: SP.into() },
            },
            false,
            vec![list(&[])],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            requests[0].0,
            format!("GET /api/v1/org/agents/{SP}/credentials?page_size=1000")
        );
    }

    #[test]
    fn server_text_cannot_steer_the_terminal() {
        let mut agent = one_agent();
        agent["purpose"] = json!("a\u{1b}[2Jb\u{202e}c");
        let (out, ..) = run(
            AgentCommand::Show { agent: SP.into() },
            false,
            vec![ok(&agent)],
        );
        assert!(out.contains("purpose: a[2Jbc"), "{out}");
    }
}
