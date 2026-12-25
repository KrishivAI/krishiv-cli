// SPDX-License-Identifier: Apache-2.0
//! `krishiv mcp config`: what to put in an MCP client so that it reaches a workspace. It holds no token: the
//! client signs in by OAuth.

use std::io::Write;

use serde_json::json;

use crate::api::{self, PlatformError, client_for, profile_name};
use crate::http::is_loopback;
use crate::platform::emit;
use crate::sql::segment;
use crate::token_store::StoreEnv;

/// `krishiv mcp`.
#[derive(Debug, clap::Args)]
pub struct McpArgs {
    #[command(subcommand)]
    pub(crate) command: McpCommand,
}

/// What to do about MCP.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum McpCommand {
    /// Print the setup of an MCP client for a workspace.
    Config(ConfigArgs),
}

/// `krishiv mcp config`.
#[derive(Debug, clap::Args)]
pub(crate) struct ConfigArgs {
    /// The client.
    #[arg(long, value_enum, default_value_t = McpClient::Claude)]
    pub(crate) client: McpClient,
    /// The workspace, by name or id (default `KRISHIV_WORKSPACE`).
    #[arg(short = 'w', long)]
    pub(crate) workspace: Option<String>,
    /// The compute the tools run on (default: the agent's or the workspace's).
    #[arg(long)]
    pub(crate) compute: Option<String>,
    /// The profile whose platform to name (default `KRISHIV_PROFILE`, else `default`).
    #[arg(short = 'p', long)]
    pub(crate) profile: Option<String>,
    /// The host of the MCP server, when it is not the platform's own (only a platform on this machine
    /// serves both on one host).
    #[arg(long)]
    pub(crate) mcp_host: Option<String>,
}

/// The clients whose setup is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum McpClient {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
    /// Cursor (`.cursor/mcp.json`).
    Cursor,
    /// VS Code (`.vscode/mcp.json`).
    Vscode,
    /// Any other client of MCP's streamable HTTP transport.
    Other,
}

/// The host of the platform that is signed in to.
fn platform_host(args: &ConfigArgs, env: &StoreEnv) -> Result<String, PlatformError> {
    if args.profile.is_none()
        && let Some(host) = &env.host
    {
        return Ok(host.clone());
    }
    let profile = profile_name(args.profile.as_deref());
    // A named profile means its platform, not the one of an environment token.
    let mut env = env.clone();
    if args.profile.is_some() {
        env.token = None;
    }
    let (stored, _) = env.load(&profile)?.ok_or_else(|| {
        PlatformError::Auth(format!(
            "no platform to name (profile `{profile}`); run `krishiv login https://<host>` or set \
             KRISHIV_HOST"
        ))
    })?;
    Ok(stored.host)
}

/// Runs `krishiv mcp`; the process exit code.
pub fn run_mcp(args: &McpArgs) -> i32 {
    let McpCommand::Config(args) = &args.command;
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let workspace = std::env::var("KRISHIV_WORKSPACE")
        .ok()
        .filter(|v| !v.is_empty());
    let result = config(
        args,
        workspace.as_deref(),
        &StoreEnv::from_process(),
        &mut out,
    );
    api::finish(result, "mcp config", false, &mut err)
}

/// `mcp config` over `env`. The host is `--mcp-host`; without it the platform's (`KRISHIV_HOST` unless
/// `--profile` is given, else the signed-in profile's), only when that is this machine.
pub(crate) fn config(
    args: &ConfigArgs,
    default_workspace: Option<&str>,
    env: &StoreEnv,
    out: &mut dyn Write,
) -> Result<(), PlatformError> {
    let workspace = args
        .workspace
        .as_deref()
        .or(default_workspace)
        .ok_or_else(|| {
            PlatformError::Usage(
                "name a workspace with --workspace or KRISHIV_WORKSPACE".to_owned(),
            )
        })?;
    let base = match &args.mcp_host {
        Some(host) => client_for(host)?.base().clone(),
        None => {
            let base = client_for(&platform_host(args, env)?)?.base().clone();
            if !is_loopback(&base.host) {
                return Err(PlatformError::Usage(
                    "the MCP server has its own address; name it with --mcp-host".to_owned(),
                ));
            }
            base
        }
    }
    .to_url();
    // `segment` leaves nothing a shell or a JSON string would read as more than text.
    let mut url = format!(
        "{}/w/{}/mcp",
        base.trim_end_matches('/'),
        segment(workspace)
    );
    if let Some(compute) = &args.compute {
        url.push_str(&format!("/c/{}", segment(compute)));
    }
    let text = match args.client {
        McpClient::Claude => format!("claude mcp add --transport http krishiv {url}"),
        McpClient::Codex => {
            format!("codex mcp add krishiv --url {url}\ncodex mcp login krishiv")
        }
        McpClient::Cursor => json!({"mcpServers": {"krishiv": {"url": url}}}).to_string(),
        McpClient::Vscode => {
            json!({"servers": {"krishiv": {"type": "http", "url": url}}}).to_string()
        }
        McpClient::Other => {
            json!({"mcpServers": {"krishiv": {"type": "http", "url": url}}}).to_string()
        }
    };
    emit(out, &text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token_store::StoredToken;

    fn run(client: McpClient, compute: Option<&str>) -> String {
        let args = ConfigArgs {
            client,
            workspace: Some("default".into()),
            compute: compute.map(str::to_owned),
            profile: None,
            mcp_host: None,
        };
        let env = StoreEnv {
            host: Some("http://localhost:8470".into()),
            ..StoreEnv::default()
        };
        let mut out = Vec::new();
        config(&args, None, &env, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn each_client_gets_its_setup() {
        let url = "http://localhost:8470/w/default/mcp";
        assert_eq!(
            run(McpClient::Claude, None),
            format!("claude mcp add --transport http krishiv {url}\n")
        );
        assert!(run(McpClient::Codex, None).ends_with("codex mcp login krishiv\n"));
        assert_eq!(
            run(McpClient::Cursor, None),
            format!("{{\"mcpServers\":{{\"krishiv\":{{\"url\":\"{url}\"}}}}}}\n")
        );
        assert!(run(McpClient::Vscode, None).starts_with("{\"servers\""));
        assert!(run(McpClient::Other, Some("big one")).contains("/mcp/c/big%20one"));
    }

    #[test]
    fn a_remote_platform_needs_the_mcp_host_named() {
        let mut args = ConfigArgs {
            client: McpClient::Claude,
            workspace: Some("default".into()),
            compute: Some("a\"; rm -rf ~".into()),
            profile: None,
            mcp_host: None,
        };
        let env = StoreEnv {
            host: Some("https://platform.example".into()),
            ..StoreEnv::default()
        };
        let mut out = Vec::new();
        let unnamed = config(&args, None, &env, &mut out).unwrap_err();
        assert_eq!(unnamed.exit_code(), crate::api::EXIT_USAGE);
        args.mcp_host = Some("http://mcp.example".into());
        assert!(config(&args, None, &env, &mut out).is_err());
        assert!(out.is_empty());
        args.mcp_host = Some("mcp.example".into());
        config(&args, None, &env, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("https://mcp.example"), "{text}");
        assert!(text.contains("/mcp/c/a%22%3B%20rm%20-rf%20~\n"), "{text}");
    }

    #[test]
    fn a_named_profile_wins_over_the_environments_token_and_host() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = StoreEnv {
            credentials: Some(dir.path().join("credentials.json")),
            ..StoreEnv::default()
        };
        env.save(
            "local",
            StoredToken {
                host: "http://localhost:8470".to_owned(),
                token: "kcli_t".to_owned(),
                expires_at: None,
            },
        )
        .unwrap();
        env.token = Some("kpat_t".to_owned());
        env.host = Some("https://platform.example".to_owned());
        let args = ConfigArgs {
            client: McpClient::Claude,
            workspace: Some("default".into()),
            compute: None,
            profile: Some("local".into()),
            mcp_host: None,
        };
        let mut out = Vec::new();
        config(&args, None, &env, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("http://localhost:8470/"), "{text}");
    }

    #[test]
    fn a_workspace_and_a_platform_are_needed() {
        let args = ConfigArgs {
            client: McpClient::Claude,
            workspace: None,
            compute: None,
            profile: None,
            mcp_host: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let env = StoreEnv {
            credentials: Some(dir.path().join("credentials.json")),
            ..StoreEnv::default()
        };
        let mut out = Vec::new();
        let none = config(&args, None, &env, &mut out).unwrap_err();
        assert_eq!(none.exit_code(), crate::api::EXIT_USAGE);
        let no_host = config(&args, Some("default"), &env, &mut out).unwrap_err();
        assert_eq!(no_host.exit_code(), crate::api::EXIT_AUTH);
    }
}
