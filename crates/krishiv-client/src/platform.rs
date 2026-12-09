// SPDX-License-Identifier: Apache-2.0
//! `krishiv platform init | status | start | stop`: a platform installed on this machine by its installer
//! (`install.sh`, compose or single-binary form). The installer writes the installation's own host command,
//! `<dir>/krishiv`, next to `.install.json`; these commands call it, so they carry no platform code and stay in
//! step with the installed release. `--print` prints the command instead of running it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::api::{self, EXIT_FAILED, PlatformError};

/// `krishiv platform`.
#[derive(Debug, clap::Args)]
pub struct PlatformArgs {
    /// The installation's folder. Default `KRISHIV_PLATFORM_DIR`, else `~/krishiv` (the installer's default).
    #[arg(long, value_name = "DIR", global = true)]
    pub(crate) dir: Option<PathBuf>,
    /// Print the command that would run, and run nothing.
    #[arg(long, global = true)]
    pub(crate) print: bool,
    /// Output (and errors) as JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    #[command(subcommand)]
    pub(crate) command: PlatformCommand,
}

/// A `krishiv platform` command.
#[derive(Debug, clap::Subcommand)]
pub enum PlatformCommand {
    /// First-run setup: `platformd init`, which prints a one-use setup link for the first admin.
    Init(InitArgs),
    /// Whether the platform is ready, its version and addresses.
    Status,
    /// Start the platform's services (compose form).
    Start,
    /// Stop the platform's services (compose form); data is kept.
    Stop,
}

/// `krishiv platform init`'s flags, passed to `platformd init` as given.
#[derive(Debug, clap::Args)]
pub struct InitArgs {
    /// A new setup link when setup was started and the link is lost.
    #[arg(long)]
    pub(crate) recover: bool,
    /// Print only the link.
    #[arg(long, conflicts_with = "no_link")]
    pub(crate) print_link: bool,
    /// Make no link.
    #[arg(long)]
    pub(crate) no_link: bool,
    /// The region label.
    #[arg(long, value_name = "LABEL")]
    pub(crate) region: Option<String>,
    /// The cell label.
    #[arg(long, value_name = "LABEL")]
    pub(crate) cell: Option<String>,
}

/// The installation's form, from `.install.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    /// `compose.yml` under Docker Compose.
    Compose,
    /// The single `platformd` binary.
    Binary,
}

/// Runs a program: its exit code, and its stdout when `capture` (else stdout is the terminal's).
pub(crate) type Runner<'a> =
    &'a mut dyn FnMut(&Path, &[String], bool) -> std::io::Result<(i32, String)>;

/// Runs `krishiv platform`; the process exit code.
pub fn run_platform(args: &PlatformArgs) -> i32 {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let dir = args.dir.clone().or_else(default_dir);
    let mut runner = run_program;
    let result = platform(args, dir.as_deref(), &mut runner, &mut out);
    match result {
        Ok(code) => code,
        Err(e) => api::finish(Err(e), "platform", args.json, &mut err),
    }
}

/// `KRISHIV_PLATFORM_DIR`, else `$HOME/krishiv`.
fn default_dir() -> Option<PathBuf> {
    std::env::var_os("KRISHIV_PLATFORM_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join("krishiv"))
        })
}

fn run_program(program: &Path, words: &[String], capture: bool) -> std::io::Result<(i32, String)> {
    let mut cmd = Command::new(program);
    cmd.args(words).stdin(Stdio::null());
    if capture {
        let output = cmd.stderr(Stdio::inherit()).output()?;
        let code = output.status.code().unwrap_or(EXIT_FAILED);
        Ok((code, String::from_utf8_lossy(&output.stdout).into_owned()))
    } else {
        let status = cmd.status()?;
        Ok((status.code().unwrap_or(EXIT_FAILED), String::new()))
    }
}

/// `platform` over `dir`; the exit code of a command that ran, or the error that stopped it first.
pub(crate) fn platform(
    args: &PlatformArgs,
    dir: Option<&Path>,
    runner: Runner<'_>,
    out: &mut dyn Write,
) -> Result<i32, PlatformError> {
    let dir = dir.ok_or_else(|| {
        PlatformError::Usage("no home folder; name the installation with --dir".to_owned())
    })?;
    let form = read_form(dir)?;
    let host = dir.join("krishiv");
    let words: Vec<String> = match &args.command {
        PlatformCommand::Init(init) => {
            let mut w = vec!["admin".to_owned(), "init".to_owned()];
            if init.recover {
                w.push("--recover".to_owned());
            }
            if init.print_link {
                w.push("--print-link".to_owned());
            }
            if init.no_link {
                w.push("--no-link".to_owned());
            }
            if let Some(r) = &init.region {
                w.extend(["--region".to_owned(), r.clone()]);
            }
            if let Some(c) = &init.cell {
                w.extend(["--cell".to_owned(), c.clone()]);
            }
            w
        }
        PlatformCommand::Status => vec!["status".to_owned(), "--json".to_owned()],
        PlatformCommand::Start | PlatformCommand::Stop if form == Form::Binary => {
            return Err(PlatformError::Usage(format!(
                "the single-binary installation at {} runs `platformd serve` under your service manager; \
                 start and stop it there",
                dir.display()
            )));
        }
        PlatformCommand::Start => vec!["start".to_owned()],
        PlatformCommand::Stop => vec!["stop".to_owned()],
    };
    if args.print {
        let mut line = vec![shell_word(&host.display().to_string())];
        line.extend(words.iter().map(|w| shell_word(w)));
        let _ = writeln!(out, "{}", line.join(" "));
        return Ok(0);
    }
    if !host.is_file() {
        return Err(PlatformError::Other(format!(
            "{} is missing; reinstall with the installer's --reuse",
            host.display()
        )));
    }
    let status = matches!(args.command, PlatformCommand::Status);
    let (code, stdout) = runner(&host, &words, status)
        .map_err(|e| PlatformError::Other(format!("cannot run {}: {e}", host.display())))?;
    // The host command's usage exit (64) is ours to explain; it means this CLI and the release disagree.
    if code == 64 {
        return Err(PlatformError::Other(format!(
            "{} refused `{}`: this installation's release does not have the command",
            host.display(),
            words.join(" ")
        )));
    }
    if status {
        print_status(&stdout, args.json, out)?;
    }
    Ok(code)
}

/// The form in `<dir>/.install.json`; a folder without one is no installation.
fn read_form(dir: &Path) -> Result<Form, PlatformError> {
    let marker = dir.join(".install.json");
    let text = std::fs::read_to_string(&marker).map_err(|_| {
        PlatformError::NotFound(format!(
            "no Krishiv platform is installed at {} (no .install.json); install it with install.sh, or name \
             the folder with --dir",
            dir.display()
        ))
    })?;
    let doc: Value = serde_json::from_str(text.trim())
        .map_err(|e| PlatformError::Other(format!("{} is not JSON: {e}", marker.display())))?;
    match doc.get("form").and_then(Value::as_str) {
        Some("compose") => Ok(Form::Compose),
        Some("binary") => Ok(Form::Binary),
        other => Err(PlatformError::Other(format!(
            "{} names an unknown form {:?}",
            marker.display(),
            other.unwrap_or("(none)")
        ))),
    }
}

/// The status line (`{"version", "form", "ready", "reasons", "setup", "console", ...}`): as given with `--json`,
/// else a few lines for a person.
fn print_status(stdout: &str, json: bool, out: &mut dyn Write) -> Result<(), PlatformError> {
    let line = stdout
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    let doc: Value = serde_json::from_str(line).map_err(|_| {
        PlatformError::Other("the installation's status is not a JSON line".to_owned())
    })?;
    if json {
        let _ = writeln!(out, "{doc}");
        return Ok(());
    }
    let text = |k: &str| doc.get(k).and_then(Value::as_str).map(api::clean);
    let ready = doc.get("ready").and_then(Value::as_bool).unwrap_or(false);
    let mut lines = vec![format!("ready: {}", if ready { "yes" } else { "no" })];
    if let Some(reasons) = doc.get("reasons").and_then(Value::as_array) {
        let r: Vec<String> = reasons
            .iter()
            .filter_map(Value::as_str)
            .map(api::clean)
            .collect();
        if !r.is_empty() {
            lines.push(format!("reasons: {}", r.join(", ")));
        }
    }
    for (key, label) in [
        ("version", "version"),
        ("form", "form"),
        ("setup", "setup"),
        ("console", "console"),
    ] {
        if let Some(v) = text(key) {
            lines.push(format!("{label}: {v}"));
        }
    }
    let _ = writeln!(out, "{}", lines.join("\n"));
    Ok(())
}

/// `word` quoted for a POSIX shell when it needs it.
fn shell_word(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./=:@%+,".contains(&b))
    {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{EXIT_NOT_FOUND, EXIT_USAGE};

    fn install(form: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".install.json"),
            format!(
                "{{\"version\":\"0.1.0\",\"form\":\"{form}\",\"compose_project\":\"krishiv\"}}\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.path().join("krishiv"), "#!/bin/sh\n").unwrap();
        dir
    }

    fn args(command: PlatformCommand) -> PlatformArgs {
        PlatformArgs {
            dir: None,
            print: false,
            json: false,
            command,
        }
    }

    /// One recorded call: the program, its words, and whether stdout was captured.
    type Call = (PathBuf, Vec<String>, bool);

    /// Runs `args` with a runner that records the call and answers `answer`.
    fn run_with(
        args: &PlatformArgs,
        dir: &Path,
        answer: (i32, &str),
    ) -> (Result<i32, PlatformError>, Vec<Call>, String) {
        let mut calls = Vec::new();
        let mut runner = |p: &Path, w: &[String], c: bool| {
            calls.push((p.to_path_buf(), w.to_vec(), c));
            Ok((answer.0, answer.1.to_owned()))
        };
        let mut out = Vec::new();
        let result = platform(args, Some(dir), &mut runner, &mut out);
        (result, calls, String::from_utf8(out).unwrap())
    }

    #[test]
    fn each_command_calls_the_installations_host_command() {
        let dir = install("compose");
        let host = dir.path().join("krishiv");
        let init = PlatformCommand::Init(InitArgs {
            recover: true,
            print_link: true,
            no_link: false,
            region: Some("eu".to_owned()),
            cell: None,
        });
        for (command, words) in [
            (
                init,
                vec![
                    "admin",
                    "init",
                    "--recover",
                    "--print-link",
                    "--region",
                    "eu",
                ],
            ),
            (PlatformCommand::Start, vec!["start"]),
            (PlatformCommand::Stop, vec!["stop"]),
        ] {
            let (result, calls, _) = run_with(&args(command), dir.path(), (0, ""));
            assert_eq!(result.unwrap(), 0);
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, host);
            assert_eq!(calls[0].1, words);
            assert!(!calls[0].2, "only status captures stdout");
        }
    }

    #[test]
    fn status_prints_the_line_or_a_summary_and_keeps_its_exit_code() {
        let dir = install("compose");
        let line = r#"{"version":"0.1.0","form":"compose","ready":false,"reasons":["platformd_unreachable"],"setup":"unknown","console":"http://localhost:8470","telemetry":"off"}"#;
        let (result, calls, out) = run_with(
            &args(PlatformCommand::Status),
            dir.path(),
            (1, &format!("{line}\n")),
        );
        assert_eq!(result.unwrap(), 1);
        assert_eq!(calls[0].1, ["status", "--json"]);
        assert!(calls[0].2);
        assert_eq!(
            out,
            "ready: no\nreasons: platformd_unreachable\nversion: 0.1.0\nform: compose\nsetup: unknown\n\
             console: http://localhost:8470\n"
        );

        let mut a = args(PlatformCommand::Status);
        a.json = true;
        let (result, _, out) = run_with(&a, dir.path(), (0, &format!("starting\n{line}\n")));
        assert_eq!(result.unwrap(), 0);
        let doc: Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(doc["reasons"][0], "platformd_unreachable");
    }

    #[test]
    fn print_runs_nothing() {
        let dir = install("compose");
        let mut a = args(PlatformCommand::Start);
        a.print = true;
        let (result, calls, out) = run_with(&a, dir.path(), (0, ""));
        assert_eq!(result.unwrap(), 0);
        assert!(calls.is_empty());
        assert_eq!(
            out,
            format!(
                "{} start\n",
                shell_word(&dir.path().join("krishiv").display().to_string())
            )
        );
        assert_eq!(shell_word("it's"), "'it'\\''s'");
    }

    #[test]
    fn no_installation_binary_start_and_an_old_release() {
        let empty = tempfile::tempdir().unwrap();
        let (result, calls, _) = run_with(&args(PlatformCommand::Status), empty.path(), (0, ""));
        let e = result.unwrap_err();
        assert_eq!(e.exit_code(), EXIT_NOT_FOUND, "{e}");
        assert!(calls.is_empty());

        let dir = install("binary");
        let (result, calls, _) = run_with(&args(PlatformCommand::Start), dir.path(), (0, ""));
        assert_eq!(result.unwrap_err().exit_code(), EXIT_USAGE);
        assert!(calls.is_empty());

        let dir = install("compose");
        let (result, _, _) = run_with(&args(PlatformCommand::Stop), dir.path(), (64, ""));
        let e = result.unwrap_err();
        assert_eq!(e.exit_code(), EXIT_FAILED);
        assert!(e.to_string().contains("does not have the command"), "{e}");
    }

    /// The real process path: a host command that is a shell script.
    #[cfg(unix)]
    #[test]
    fn runs_the_host_command_as_a_process() {
        use std::os::unix::fs::PermissionsExt;
        let dir = install("compose");
        let host = dir.path().join("krishiv");
        std::fs::write(
            &host,
            "#!/bin/sh\n[ \"$1 $2\" = 'status --json' ] || exit 64\n\
             echo '{\"version\":\"0.1.0\",\"form\":\"compose\",\"ready\":true,\"reasons\":[],\"setup\":\"done\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut runner = run_program;
        let mut out = Vec::new();
        let code = platform(
            &args(PlatformCommand::Status),
            Some(dir.path()),
            &mut runner,
            &mut out,
        )
        .unwrap();
        assert_eq!(code, 0);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "ready: yes\nversion: 0.1.0\nform: compose\nsetup: done\n"
        );
    }
}
