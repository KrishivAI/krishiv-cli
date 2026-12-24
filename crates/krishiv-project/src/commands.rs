// SPDX-License-Identifier: Apache-2.0
//! The commands `krishiv init`, `dev`, `plan`, `deploy`, `rollback`, `export` and `import`, with their clap arguments.
//!
//! Each `run_*` returns the process exit code.

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use krishiv_client::session::{Error, Session, printable};

use crate::ProjectError;
use crate::remote::{Connect, Console, Platform};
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

/// `krishiv export <ADDRESS> [-t <TARGET>]`. Runs on the platform of the target.
#[derive(Debug, clap::Args)]
pub struct ExportArgs {
    /// The object: `saved_query/<name>`, `dashboard/<name>` or `alert/<name>`.
    pub address: String,
    /// The target whose workspace has it; the default target when absent.
    #[arg(short = 't', long)]
    pub target: Option<String>,
    /// Print one JSON object, `{"address", "spec"}`, instead of YAML.
    #[arg(long)]
    pub json: bool,
}

/// `krishiv import <ADDRESS> [-t <TARGET>]`. Runs on the platform of the target; writes `krishiv.yaml`.
#[derive(Debug, clap::Args)]
pub struct ImportArgs {
    /// The object: `saved_query/<name>`, `dashboard/<name>` or `alert/<name>`.
    pub address: String,
    /// The target whose workspace has it; the default target when absent.
    #[arg(short = 't', long)]
    pub target: Option<String>,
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

/// `krishiv rollback -t <TARGET> [--to DEPLOYMENT|VERSION]`. Runs on the platform of the target.
#[derive(Debug, clap::Args)]
pub struct RollbackArgs {
    /// The target; the default target when absent.
    #[arg(short = 't', long)]
    pub target: Option<String>,
    /// What to go back to: a deployment's id, or a version (`sha256:...` or its first 12 digits). 12 to 64
    /// hexadecimal digits without a `-` are read as a version. When absent, the newest earlier deployment that ended
    /// well and differs from the current one.
    #[arg(long, value_name = "DEPLOYMENT|VERSION")]
    pub to: Option<String>,
    /// Run the jobs as this identity instead of the one that deployment named.
    #[arg(long, value_name = "IDENTITY")]
    pub run_as: Option<String>,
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
    run_plan_on(args, root, &mut sign_in, &mut std::io::stdout())
}

/// As [`run_plan`], with the platform `connect` gives and the result on `out`.
pub fn run_plan_on(
    args: &PlanArgs,
    root: &Path,
    connect: &mut Connect<'_>,
    out: &mut dyn Write,
) -> i32 {
    let result = crate::remote::plan(args, root, connect, out);
    report_as(args.json, result, "plan", &mut std::io::stderr())
}

/// Runs `krishiv export`: prints an object of the target's workspace as `krishiv.yaml` declares it and changes
/// nothing; the process exit code.
pub fn run_export(args: &ExportArgs, root: &Path) -> i32 {
    run_export_on(args, root, &mut sign_in, &mut std::io::stdout())
}

/// As [`run_export`], with the platform `connect` gives and the result on `out`.
pub fn run_export_on(
    args: &ExportArgs,
    root: &Path,
    connect: &mut Connect<'_>,
    out: &mut dyn Write,
) -> i32 {
    let result = crate::export::export(args, root, connect, out);
    report_as(args.json, result, "export", &mut std::io::stderr())
}

/// Runs `krishiv import`: adds an object of the target's workspace to the `krishiv.yaml` in the folder `root`; the
/// process exit code.
pub fn run_import(args: &ImportArgs, root: &Path) -> i32 {
    run_import_on(
        args,
        root,
        &mut sign_in,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

/// As [`run_import`], with the platform `connect` gives, the result on `out` and an error on `err`.
pub fn run_import_on(
    args: &ImportArgs,
    root: &Path,
    connect: &mut Connect<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let result = crate::export::import(args, root, connect, out);
    report_as(false, result, "import", err)
}

/// Runs `krishiv deploy` on the project in the folder `root`, as whoever is signed in to the target's platform;
/// the process exit code.
pub fn run_deploy(args: &DeployArgs, root: &Path) -> i32 {
    on_console(|io| run_deploy_on(args, root, io))
}

/// As [`run_deploy`], with what `io` gives.
pub fn run_deploy_on(args: &DeployArgs, root: &Path, io: &mut Console<'_>) -> i32 {
    let result = crate::deploy::deploy(args, root, io);
    report_as(args.json, result, "deploy", io.err)
}

/// Runs `krishiv rollback` on the project in the folder `root`, as whoever is signed in to the target's platform;
/// the process exit code.
pub fn run_rollback(args: &RollbackArgs, root: &Path) -> i32 {
    on_console(|io| run_rollback_on(args, root, io))
}

/// As [`run_rollback`], with what `io` gives.
pub fn run_rollback_on(args: &RollbackArgs, root: &Path, io: &mut Console<'_>) -> i32 {
    let result = crate::deploy::rollback(args, root, io);
    report_as(args.json, result, "rollback", io.err)
}

/// Runs a command with the process's terminal and the stored sign-in.
fn on_console(run: impl FnOnce(&mut Console<'_>) -> i32) -> i32 {
    // The question goes to stderr, so both ends have to be a terminal.
    let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    // A CI runner may well give its jobs a terminal, with nobody at it.
    let may_ask = terminal && !input_is_off(|name| std::env::var_os(name));
    let mut ask = ask_on_terminal;
    run(&mut Console {
        connect: &mut sign_in,
        ask: may_ask.then_some(&mut ask),
        pause: &mut || std::thread::sleep(LOOK_EVERY),
        out: &mut std::io::stdout(),
        err: &mut std::io::stderr(),
    })
}

/// The stored sign-in for the platform `krishiv.yaml` names; says on stderr which one that is.
fn sign_in(platform: &str) -> Result<Box<dyn Platform>, Error> {
    // A closed stderr is no reason to stop.
    let _ = writeln!(
        std::io::stderr().lock(),
        "krishiv: using {} (from krishiv.yaml)",
        printable(platform)
    );
    Ok(Box::new(Session::open(platform)?))
}

/// Whether `KRISHIV_NO_INPUT` or `CI` says that nobody can answer: set, and neither empty nor `false`.
fn input_is_off(var: impl Fn(&str) -> Option<OsString>) -> bool {
    ["KRISHIV_NO_INPUT", "CI"].into_iter().any(|name| {
        var(name).is_some_and(|value| !value.is_empty() && !value.eq_ignore_ascii_case("false"))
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

/// As [`report`], with the error on `err`, as one JSON object when `json`.
fn report_as(
    json: bool,
    result: Result<(), ProjectError>,
    command: &str,
    err: &mut dyn Write,
) -> i32 {
    let Err(e) = result else { return 0 };
    // A closed stderr leaves only the exit code to report the failure.
    let _ = if json {
        writeln!(err, "{}", e.to_json())
    } else {
        let details = e.details().into_iter().map(|line| format!("\n  {line}"));
        writeln!(err, "krishiv {command}: {e}{}", details.collect::<String>())
    };
    e.exit_code().code()
}

/// The exit code; an error goes to stderr.
fn report(result: Result<(), ProjectError>, command: &str) -> i32 {
    report_as(false, result, command, &mut std::io::stderr())
}

#[cfg(test)]
mod tests {
    use super::input_is_off;

    #[test]
    fn nobody_is_asked_in_ci() {
        for (name, value, off) in [
            ("CI", "true", true),
            ("CI", "1", true),
            ("KRISHIV_NO_INPUT", "1", true),
            ("CI", "", false),
            ("CI", "False", false),
            ("TERM", "xterm", false),
        ] {
            let var = |asked: &str| (asked == name).then(|| value.into());
            assert_eq!(input_is_off(var), off, "{name}={value}");
        }
    }
}
