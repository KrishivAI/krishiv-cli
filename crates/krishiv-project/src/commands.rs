// SPDX-License-Identifier: Apache-2.0
//! The commands `krishiv init`, `dev`, `plan`, `deploy` and `rollback`, with their clap arguments.
//!
//! Each `run_*` returns the process exit code. Draft: every command exits 1 with "not built yet".

use std::io::Write;
use std::path::PathBuf;

use crate::ProjectError;

/// `krishiv init [TEMPLATE] [DIR]`. Runs on this machine.
#[derive(Debug, clap::Args)]
pub struct InitArgs {
    /// The template: `jobs` (a SQL job on a schedule and its CI workflow) or `empty`.
    #[arg(default_value = "jobs")]
    pub template: String,
    /// The folder to create; the current one when absent (it must then be empty).
    pub dir: Option<PathBuf>,
    /// The project's name; the folder's name when absent.
    #[arg(long)]
    pub name: Option<String>,
}

/// `krishiv dev [SELECTOR]`. Runs on this machine.
#[derive(Debug, clap::Args)]
pub struct DevArgs {
    /// The jobs to run, by address or glob (`job/daily_*`); all when absent.
    pub selector: Option<String>,
    /// Read the tables of this target through a zero-copy branch instead of the local `data/` folder.
    #[arg(long, value_name = "TARGET")]
    pub from: Option<String>,
    /// Run once and exit instead of running again when a file changes.
    #[arg(long)]
    pub once: bool,
}

/// `krishiv plan -t <TARGET>`. Runs on the platform of the target.
#[derive(Debug, clap::Args)]
pub struct PlanArgs {
    /// The target; the default target when absent.
    #[arg(short = 't', long)]
    pub target: Option<String>,
    /// Also write the plan to this file, for `deploy --plan`.
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
    /// Parameter values that win over the target's, `name=value`.
    #[arg(long = "param", value_name = "NAME=VALUE")]
    pub params: Vec<String>,
    /// Print one JSON object.
    #[arg(long)]
    pub json: bool,
}

/// `krishiv deploy -t <TARGET>`. Runs on the platform of the target.
#[derive(Debug, clap::Args)]
pub struct DeployArgs {
    /// The target; the default target when absent.
    #[arg(short = 't', long)]
    pub target: Option<String>,
    /// Apply exactly this plan (from `plan --out`); exit 6 when the target moved since it was made.
    #[arg(long, value_name = "FILE")]
    pub plan: Option<PathBuf>,
    /// Do not ask before applying (required without a terminal).
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Print one JSON object.
    #[arg(long)]
    pub json: bool,
}

/// `krishiv rollback -t <TARGET> [--to VERSION]`. Runs on the platform of the target.
#[derive(Debug, clap::Args)]
pub struct RollbackArgs {
    /// The target; the default target when absent.
    #[arg(short = 't', long)]
    pub target: Option<String>,
    /// The version to go back to (`sha256:...` or its first 12 digits); the previous one when absent.
    #[arg(long, value_name = "VERSION")]
    pub to: Option<String>,
    /// Do not ask before applying (required without a terminal).
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Print one JSON object.
    #[arg(long)]
    pub json: bool,
}

/// Runs `krishiv init`; the process exit code.
pub fn run_init(_args: &InitArgs) -> i32 {
    report(Err(ProjectError::NotBuilt("init")), "init")
}

/// Runs `krishiv dev`; the process exit code.
pub fn run_dev(_args: &DevArgs, _engine: &mut dyn crate::local::LocalEngine) -> i32 {
    report(Err(ProjectError::NotBuilt("dev")), "dev")
}

/// Runs `krishiv plan`; the process exit code.
pub fn run_plan(_args: &PlanArgs) -> i32 {
    report(Err(ProjectError::NotBuilt("plan")), "plan")
}

/// Runs `krishiv deploy`; the process exit code.
pub fn run_deploy(_args: &DeployArgs) -> i32 {
    report(Err(ProjectError::NotBuilt("deploy")), "deploy")
}

/// Runs `krishiv rollback`; the process exit code.
pub fn run_rollback(_args: &RollbackArgs) -> i32 {
    report(Err(ProjectError::NotBuilt("rollback")), "rollback")
}

fn report(result: Result<(), ProjectError>, command: &str) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            // A closed stderr leaves only the exit code to report the failure.
            let _ = writeln!(std::io::stderr().lock(), "krishiv {command}: {e}");
            e.exit_code().code()
        }
    }
}
