// SPDX-License-Identifier: Apache-2.0
//! The commands `krishiv init`, `dev`, `plan`, `deploy` and `rollback`, with their clap arguments.
//!
//! Each `run_*` returns the process exit code.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use krishiv_client::session::Session;

use crate::ProjectError;
use crate::remote::{Connect, Console};
use crate::template::{TEMPLATES, Template};

/// How often `krishiv dev` looks for changed files.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// How often `krishiv deploy` and `rollback` look whether the platform is done.
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// `krishiv init [TEMPLATE] [DIR]`. Runs on this machine.
#[derive(Debug, clap::Args)]
pub struct InitArgs {
    /// The template: `jobs` (a SQL job on a schedule and its CI workflow) or `empty`.
    #[arg(default_value = "jobs")]
    pub template: String,
    /// The folder to create; the current one when absent. It must be empty, a `.git` folder aside.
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
    /// Apply exactly this plan (from `plan --out`); exit 6 when the target moved since it was made. Without it,
    /// a plan is made now.
    #[arg(long, value_name = "FILE")]
    pub plan: Option<PathBuf>,
    /// Parameter values that win over the target's, `name=value`. A plan file has its own.
    #[arg(long = "param", value_name = "NAME=VALUE", conflicts_with = "plan")]
    pub params: Vec<String>,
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
pub fn run_init(args: &InitArgs) -> i32 {
    report(init(args, &mut std::io::stdout().lock()), "init")
}

fn init(args: &InitArgs, out: &mut dyn Write) -> Result<(), ProjectError> {
    let template = Template::find(&args.template).ok_or_else(|| {
        let known: Vec<_> = TEMPLATES
            .iter()
            .map(|t| format!("{} ({})", t.name, t.about))
            .collect();
        ProjectError::Usage(format!(
            "no template `{}`; there are: {}",
            args.template,
            known.join(", ")
        ))
    })?;
    let dir = args.dir.clone().unwrap_or_else(|| PathBuf::from("."));
    let name = match &args.name {
        Some(name) => name.clone(),
        None => folder_name(&dir)?,
    };
    let files = template.write(&name, &dir)?;
    // The files are written; a closed stdout does not undo that.
    let _ = writeln!(out, "Created the project `{name}` in {}:", dir.display());
    for file in files {
        let _ = writeln!(out, "  {file}");
    }
    let _ = writeln!(
        out,
        "Next: run `krishiv dev --once`; to deploy, set your platform in krishiv.yaml and run `krishiv plan`."
    );
    Ok(())
}

/// The last part of the folder's full path, so `.` has a name too.
fn folder_name(dir: &Path) -> Result<String, ProjectError> {
    let full = std::path::absolute(dir).map_err(|source| ProjectError::Io {
        path: dir.display().to_string(),
        source,
    })?;
    full.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| {
            ProjectError::Usage(format!(
                "`{}` has no name to call the project by; use `--name <NAME>`",
                dir.display()
            ))
        })
}

/// Runs `krishiv dev` on the project in the folder `root`; the process exit code.
///
/// Without `--once` it runs again when a file changes and returns only on an error of the first run.
pub fn run_dev(args: &DevArgs, root: &Path, engine: &mut dyn crate::local::LocalEngine) -> i32 {
    let out = &mut std::io::stdout();
    let selector = args.selector.as_deref();
    let result = if args.from.is_some() {
        Err(ProjectError::NotBuilt("dev --from"))
    } else if args.once {
        crate::dev::run(root, selector, engine, out)
    } else {
        crate::dev::watch(root, selector, engine, out, &mut || {
            std::thread::sleep(WATCH_EVERY);
            true
        })
    };
    report(result, "dev")
}

/// Runs `krishiv plan` on the project in the folder `root`, as whoever is signed in to the target's platform;
/// the process exit code.
pub fn run_plan(args: &PlanArgs, root: &Path) -> i32 {
    let connect: &mut Connect<'_> = &mut |platform| Ok(Box::new(Session::open(platform)?));
    run_plan_on(args, root, connect, &mut std::io::stdout())
}

/// As [`run_plan`], with the platform `connect` gives and the result on `out`.
pub fn run_plan_on(
    args: &PlanArgs,
    root: &Path,
    connect: &mut Connect<'_>,
    out: &mut dyn Write,
) -> i32 {
    report_as(
        args.json,
        crate::remote::plan(args, root, connect, out),
        "plan",
    )
}

/// Runs `krishiv deploy` on the project in the folder `root`, as whoever is signed in to the target's platform;
/// the process exit code.
pub fn run_deploy(args: &DeployArgs, root: &Path) -> i32 {
    on_console(|io| run_deploy_on(args, root, io))
}

/// As [`run_deploy`], with what `io` gives.
pub fn run_deploy_on(args: &DeployArgs, root: &Path, io: &mut Console<'_>) -> i32 {
    report_as(args.json, crate::deploy::deploy(args, root, io), "deploy")
}

/// Runs `krishiv rollback` on the project in the folder `root`, as whoever is signed in to the target's platform;
/// the process exit code.
pub fn run_rollback(args: &RollbackArgs, root: &Path) -> i32 {
    on_console(|io| run_rollback_on(args, root, io))
}

/// As [`run_rollback`], with what `io` gives.
pub fn run_rollback_on(args: &RollbackArgs, root: &Path, io: &mut Console<'_>) -> i32 {
    report_as(
        args.json,
        crate::deploy::rollback(args, root, io),
        "rollback",
    )
}

/// Runs a command with the process's terminal and the stored sign-in.
fn on_console(run: impl FnOnce(&mut Console<'_>) -> i32) -> i32 {
    // The question goes to stderr, so both ends have to be a terminal.
    let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let mut ask = ask_on_terminal;
    run(&mut Console {
        connect: &mut |platform| Ok(Box::new(Session::open(platform)?)),
        ask: terminal.then_some(&mut ask),
        pause: &mut || std::thread::sleep(LOOK_EVERY),
        out: &mut std::io::stdout(),
    })
}

/// Anything but `y` or `yes` is no.
fn ask_on_terminal(question: &str) -> bool {
    let mut err = std::io::stderr().lock();
    let mut answer = String::new();
    write!(err, "{question} [y/N] ")
        .and_then(|()| err.flush())
        .and_then(|()| std::io::stdin().read_line(&mut answer))
        .is_ok()
        && matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

/// As [`report`], with the error as one JSON object when `json`.
fn report_as(json: bool, result: Result<(), ProjectError>, command: &str) -> i32 {
    if let (true, Err(e)) = (json, &result) {
        // A closed stderr leaves only the exit code to report the failure.
        let _ = writeln!(std::io::stderr().lock(), "{}", e.to_json());
        return e.exit_code().code();
    }
    report(result, command)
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
