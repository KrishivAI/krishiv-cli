// SPDX-License-Identifier: Apache-2.0
//! A minimal `krishiv` binary over the command library, for trying the login slice against a platform:
//! `cargo run --example krishiv -- login https://host:port`, then `whoami`, `sql -c <compute> -e '<sql>'`,
//! `platform status` and `logout`.

use clap::{Parser, Subcommand};
use krishiv_client::commands::{
    AgentArgs, ApiArgs, ApprovalsArgs, AuditArgs, ComputeArgs, ConnectionArgs, LoginArgs,
    LogoutArgs, McpArgs, PlatformArgs, SqlArgs, WhoamiArgs, run_agent, run_api, run_approvals,
    run_audit, run_compute, run_connection, run_login, run_logout, run_mcp, run_platform, run_sql,
    run_whoami,
};

/// The Krishiv command line (example build).
#[derive(Debug, Parser)]
#[command(name = "krishiv", version = krishiv_client::VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sign in to a Krishiv platform.
    Login(LoginArgs),
    /// Show who is signed in.
    Whoami(WhoamiArgs),
    /// Forget the stored token.
    Logout(LogoutArgs),
    /// Run a statement on a platform compute.
    Sql(SqlArgs),
    /// Manage a platform installed on this machine.
    Platform(PlatformArgs),
    /// Call the platform's API directly.
    Api(ApiArgs),
    /// Manage agents: identities that AI tools sign in as.
    Agent(AgentArgs),
    /// Connect an MCP client to a workspace.
    Mcp(McpArgs),
    /// Decide what agents have proposed.
    Approvals(ApprovalsArgs),
    /// Manage the computes of a workspace.
    Compute(ComputeArgs),
    /// Manage the connections of a workspace to databases.
    Connection(ConnectionArgs),
    /// Search a workspace's audit log.
    Audit(AuditArgs),
}

fn main() {
    let cli = Cli::parse();
    let code = match &cli.command {
        Command::Login(args) => run_login(args),
        Command::Whoami(args) => run_whoami(args),
        Command::Logout(args) => run_logout(args),
        Command::Sql(args) => run_sql(args),
        Command::Platform(args) => run_platform(args),
        Command::Api(args) => run_api(args),
        Command::Agent(args) => run_agent(args),
        Command::Mcp(args) => run_mcp(args),
        Command::Approvals(args) => run_approvals(args),
        Command::Compute(args) => run_compute(args),
        Command::Connection(args) => run_connection(args),
        Command::Audit(args) => run_audit(args),
    };
    std::process::exit(code);
}
