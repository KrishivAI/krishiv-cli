// SPDX-License-Identifier: Apache-2.0
//! A minimal `krishiv` binary over the command library, for trying the login slice against a platform:
//! `cargo run --example krishiv -- login https://host:port`, then `whoami` and `logout`.

use clap::{Parser, Subcommand};
use krishiv_client::commands::{
    ApiArgs, LoginArgs, LogoutArgs, WhoamiArgs, run_api, run_login, run_logout, run_whoami,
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
    /// Call the platform's API directly.
    Api(ApiArgs),
}

fn main() {
    let cli = Cli::parse();
    let code = match &cli.command {
        Command::Login(args) => run_login(args),
        Command::Whoami(args) => run_whoami(args),
        Command::Logout(args) => run_logout(args),
        Command::Api(args) => run_api(args),
    };
    std::process::exit(code);
}
