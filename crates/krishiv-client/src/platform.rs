// SPDX-License-Identifier: Apache-2.0
//! `krishiv platform setup | init | status | start | stop`: a platform installed on this machine by its installer
//! (`install.sh`, compose or single-binary form). The installer writes the installation's own host command,
//! `<dir>/bin/krishiv-host` (`<dir>/krishiv` before platform 0.2), next to `.install.json`; these commands call it, so they carry no platform code and stay in
//! step with the installed release. `--print` prints the command instead of running it. `setup` is the one that runs
//! the installer itself ([`setup`](self::setup) module).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::api::{self, EXIT_FAILED, PlatformError};

mod setup;

pub use setup::SetupArgs;

/// `krishiv platform`.
#[derive(Debug, clap::Args)]
pub struct PlatformArgs {
    /// The installation's folder. Default `KRISHIV_PLATFORM_DIR`, else `~/krishiv` (the installer's default).
    /// On Unix the folder and its host command (`<dir>/bin/krishiv-host`, or `<dir>/krishiv`) must belong to you or to root and be writable
    /// by no one else, or nothing runs.
    #[arg(long, value_name = "DIR", global = true)]
    pub(crate) dir: Option<PathBuf>,
    /// Print the command that would run, and run nothing.
    #[arg(long, global = true)]
    pub(crate) print: bool,
    /// `status` and errors as JSON; `init`, `start` and `stop` print what the host command prints.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    #[command(subcommand)]
    pub(crate) command: PlatformCommand,
}

/// A `krishiv platform` command. Each but `setup` runs the installation's host command; its exit code is
/// this command's when it is 0 or 1, and any other code is reported and ends with 1 (130 after Ctrl-C).
#[derive(Debug, clap::Subcommand)]
pub enum PlatformCommand {
    /// Install a platform release: download its `install.sh`, check the SHA-256 against the release's
    /// `SHA256SUMS`, and run it. The exit code is the installer's (0 done or already installed, 1 failed,
    /// 2 something is missing, 3 an install exists, 64 usage).
    Setup(SetupArgs),
    /// First-run setup: the host command's `admin init`, which prints a one-use setup link for the first admin.
    Init(InitArgs),
    /// Whether the platform is ready, its version and addresses.
    Status,
    /// Start the platform's services (compose form).
    Start,
    /// Stop the platform's services (compose form); data is kept.
    Stop,
}

/// `krishiv platform init`'s flags, passed to the host command's `admin init` as given.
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
    let dir = match &args.dir {
        Some(d) => Some(d.clone()),
        None => default_dir(),
    };
    let mut runner = run_program;
    let result = platform(args, dir.as_deref(), &mut runner, &mut out);
    match result {
        Ok(code) => code,
        Err(e) => api::finish(Err(e), "platform", args.json, &mut err),
    }
}

/// `KRISHIV_PLATFORM_DIR`, else `$HOME/krishiv` (`%USERPROFILE%\krishiv` on Windows).
fn default_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    var("KRISHIV_PLATFORM_DIR").map(PathBuf::from).or_else(|| {
        let home = if cfg!(windows) {
            var("USERPROFILE")
        } else {
            var("HOME")
        };
        home.map(|h| PathBuf::from(h).join("krishiv"))
    })
}

/// The installation's host command: `<dir>/bin/krishiv-host`, else `<dir>/krishiv` (releases before 0.2).
fn host_command(dir: &Path) -> PathBuf {
    let host = dir.join("bin").join("krishiv-host");
    // A link that points nowhere is still this installation's: it is reported, not passed over.
    if host.symlink_metadata().is_ok() {
        host
    } else {
        dir.join("krishiv")
    }
}

/// The exit code a program's status stands for: its code, else 128 + the signal that ended it (Unix).
fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(EXIT_FAILED)
}

fn run_program(program: &Path, words: &[String], capture: bool) -> std::io::Result<(i32, String)> {
    let mut cmd = Command::new(program);
    // The host command works on the machine, not the API: it has no use for the API token.
    cmd.args(words)
        .stdin(Stdio::null())
        .env_remove("KRISHIV_TOKEN");
    if capture {
        let output = cmd.stderr(Stdio::inherit()).output()?;
        let code = exit_code(output.status);
        Ok((code, String::from_utf8_lossy(&output.stdout).into_owned()))
    } else {
        let status = cmd.status()?;
        Ok((exit_code(status), String::new()))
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
    // An empty folder would look up the marker and the host command in the working directory, and run a bare
    // `krishiv` found through PATH.
    if dir.as_os_str().is_empty() {
        return Err(PlatformError::Usage(
            "--dir is empty; name the installation's folder".to_owned(),
        ));
    }
    let dir = std::path::absolute(dir).map_err(|e| {
        PlatformError::Usage(format!("cannot make {} absolute: {e}", dir.display()))
    })?;
    let dir = dir.as_path();
    if let PlatformCommand::Setup(setup_args) = &args.command {
        return setup::setup(setup_args, dir, args.print, runner, out);
    }
    let form = read_form(dir)?;
    let host = host_command(dir);
    let words: Vec<String> = match &args.command {
        // Returned above.
        PlatformCommand::Setup(_) => Vec::new(),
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
        emit(out, &line.join(" "))?;
        return Ok(0);
    }
    if !host.is_file() {
        return Err(PlatformError::Other(format!(
            "{} is missing; reinstall with the installer's --reuse",
            host.display()
        )));
    }
    trusted(dir, &host)?;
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
    match code {
        0 | EXIT_FAILED => {}
        EXIT_INTERRUPTED => return Ok(code),
        _ if code > 128 => {
            return Err(PlatformError::Other(format!(
                "{} was ended by signal {}",
                host.display(),
                code - 128
            )));
        }
        _ => {
            return Err(PlatformError::Other(format!(
                "{} `{}` exited with {code}",
                host.display(),
                words.join(" ")
            )));
        }
    }
    if status {
        print_status(&stdout, args.json, out)?;
    }
    Ok(code)
}

/// The exit code after Ctrl-C (128 + SIGINT, as a shell reports an interrupted command); `sql` exits with it
/// after SIGINT or SIGTERM too.
pub(crate) const EXIT_INTERRUPTED: i32 = 130;

/// On Unix, refuses to run `host` unless the installation folder, the folder `host` is in (`bin`), the host
/// command and (when it is a link) the file it points to and that file's folder each belong to this user or to
/// root and are writable by no one else, a linked folder judged by what it points to as well: a host command
/// another user can replace would run their code as you. Elsewhere it checks nothing.
fn trusted(dir: &Path, host: &Path) -> Result<(), PlatformError> {
    #[cfg(unix)]
    {
        let resolve = |path: &Path| {
            std::fs::canonicalize(path).map_err(|e| {
                PlatformError::Other(format!("cannot resolve {}: {e}", path.display()))
            })
        };
        let target = resolve(host)?;
        let mut paths = vec![dir.to_path_buf(), resolve(dir)?];
        // Whoever can write the folder holding `host` can replace it after this check.
        if let Some(parent) = host.parent() {
            paths.extend([parent.to_path_buf(), resolve(parent)?]);
        }
        paths.extend([host.to_path_buf(), target.clone()]);
        if let Some(parent) = target.parent() {
            paths.push(parent.to_path_buf());
        }
        let me = rustix::process::getuid().as_raw();
        for path in paths {
            check_owner(&path, me)?;
        }
    }
    let _ = (dir, host);
    Ok(())
}

/// `path` (not following a link) belongs to `me` or root and is not writable by group or others. A link's own
/// mode is not checked: no system uses it.
#[cfg(unix)]
fn check_owner(path: &Path, me: u32) -> Result<(), PlatformError> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| PlatformError::Other(format!("cannot read {}: {e}", path.display())))?;
    if meta.uid() != me && meta.uid() != 0 {
        return Err(PlatformError::Other(format!(
            "{} belongs to user {}, not to you or root; it is not run",
            path.display(),
            meta.uid()
        )));
    }
    if !meta.file_type().is_symlink() && meta.mode() & 0o022 != 0 {
        return Err(PlatformError::Other(format!(
            "{} is writable by group or others (mode {:o}); it is not run until that is removed (chmod go-w)",
            path.display(),
            meta.mode() & 0o7777
        )));
    }
    Ok(())
}

/// The form in `<dir>/.install.json`; a folder without one is no installation.
fn read_form(dir: &Path) -> Result<Form, PlatformError> {
    let marker = dir.join(".install.json");
    let text = std::fs::read_to_string(&marker).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            PlatformError::NotFound(format!(
                "no Krishiv platform is installed at {} (no .install.json); install it with install.sh, or \
                 name the folder with --dir",
                dir.display()
            ))
        } else {
            PlatformError::Other(format!("cannot read {}: {e}", marker.display()))
        }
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
        return emit(out, &doc.to_string());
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
    emit(out, &lines.join("\n"))
}

/// Writes `text` and a newline to `out`. A reader that closed the pipe wants no more, so that is not an error;
/// any other failure is, or a lost result would exit 0.
pub(crate) fn emit(out: &mut dyn Write, text: &str) -> Result<(), PlatformError> {
    match writeln!(out, "{text}").and_then(|()| out.flush()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(PlatformError::Other(format!(
            "cannot write the output: {e}"
        ))),
        _ => Ok(()),
    }
}

/// `word` quoted for a POSIX shell when it needs it.
pub(crate) fn shell_word(word: &str) -> String {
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
        install_in(form, &std::env::temp_dir())
    }

    /// An installation in a new folder under `parent`.
    fn install_in(form: &str, parent: &Path) -> tempfile::TempDir {
        let dir = tempfile::tempdir_in(parent).unwrap();
        std::fs::write(
            dir.path().join(".install.json"),
            format!(
                "{{\"version\":\"0.1.0\",\"form\":\"{form}\",\"compose_project\":\"krishiv\"}}\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.path().join("krishiv"), "#!/bin/sh\n").unwrap();
        // Writable by the owner only, whatever the umask: the host command is refused otherwise.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [dir.path().to_path_buf(), dir.path().join("krishiv")] {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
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

    #[test]
    fn an_empty_dir_is_refused_and_a_relative_one_made_absolute() {
        let (result, calls, _) = run_with(&args(PlatformCommand::Status), Path::new(""), (0, ""));
        assert_eq!(result.unwrap_err().exit_code(), EXIT_USAGE);
        assert!(calls.is_empty());

        // Under the current folder, so the relative path needs no drive (Windows keeps temp on another one).
        let cwd = std::env::current_dir().unwrap();
        let dir = install_in("compose", &cwd);
        let relative: PathBuf = dir.path().strip_prefix(&cwd).unwrap().to_path_buf();
        assert!(relative.is_relative());
        let (result, calls, _) = run_with(&args(PlatformCommand::Start), &relative, (0, ""));
        assert_eq!(result.unwrap(), 0);
        assert!(calls[0].0.is_absolute(), "{:?}", calls[0].0);
    }

    #[test]
    fn host_exit_codes_other_than_0_1_and_130_fail_with_the_code() {
        let dir = install("compose");
        for (code, want) in [
            (0, Ok(0)),
            (1, Ok(1)),
            (130, Ok(130)),
            (2, Err("exited with 2")),
            (137, Err("ended by signal 9")),
        ] {
            let (result, _, _) = run_with(&args(PlatformCommand::Start), dir.path(), (code, ""));
            match (result, want) {
                (Ok(got), Ok(w)) => assert_eq!(got, w),
                (Err(e), Err(w)) => {
                    assert_eq!(e.exit_code(), EXIT_FAILED);
                    assert!(e.to_string().contains(w), "{e}");
                }
                (got, w) => panic!("{code}: {got:?} vs {w:?}"),
            }
        }
    }

    #[test]
    fn an_unreadable_marker_is_not_called_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".install.json")).unwrap();
        let (result, _, _) = run_with(&args(PlatformCommand::Status), dir.path(), (0, ""));
        let e = result.unwrap_err();
        assert_eq!(e.exit_code(), EXIT_FAILED, "{e}");
        assert!(e.to_string().contains("cannot read"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_host_command_others_can_write_is_not_run() {
        use std::os::unix::fs::PermissionsExt;
        let dir = install("compose");
        let host = dir.path().join("krishiv");
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o757)).unwrap();
        let (result, calls, _) = run_with(&args(PlatformCommand::Start), dir.path(), (0, ""));
        let e = result.unwrap_err();
        assert!(e.to_string().contains("writable by group or others"), "{e}");
        assert!(calls.is_empty());

        // A link is judged by what it points to.
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o755)).unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::set_permissions(other.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let real = other.path().join("krishiv");
        std::fs::rename(&host, &real).unwrap();
        std::os::unix::fs::symlink(&real, &host).unwrap();
        let (result, calls, _) = run_with(&args(PlatformCommand::Start), dir.path(), (0, ""));
        let e = result.unwrap_err();
        let target_dir = std::fs::canonicalize(other.path()).unwrap();
        assert!(
            e.to_string().contains(&target_dir.display().to_string()),
            "{e}"
        );
        assert!(e.to_string().contains("writable by group or others"), "{e}");
        assert!(calls.is_empty());

        std::fs::set_permissions(other.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let (result, calls, _) = run_with(&args(PlatformCommand::Start), dir.path(), (0, ""));
        assert_eq!(result.unwrap(), 0);
        assert_eq!(calls.len(), 1);

        // The folder itself.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
        let (result, _, _) = run_with(&args(PlatformCommand::Start), dir.path(), (0, ""));
        assert!(result.is_err());
    }

    #[test]
    fn the_host_command_under_bin_is_preferred_to_the_old_one() {
        let dir = install("compose");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let host = bin.join("krishiv-host");
        std::fs::write(&host, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&bin, &host] {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let (result, calls, _) = run_with(&args(PlatformCommand::Start), dir.path(), (0, ""));
        assert_eq!(result.unwrap(), 0);
        assert_eq!(calls[0].0, host);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_others_can_write_on_the_way_to_the_host_command_stops_it() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let mode = |p: &Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        let start = |dir: &Path| run_with(&args(PlatformCommand::Start), dir, (0, ""));

        // `bin/krishiv-host` links to a protected file elsewhere: whoever writes `bin` can repoint it.
        let dir = install("compose");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        symlink(dir.path().join("krishiv"), bin.join("krishiv-host")).unwrap();
        mode(&bin, 0o777);
        let (result, calls, _) = start(dir.path());
        let e = result.unwrap_err();
        assert!(e.to_string().contains("writable by group or others"), "{e}");
        assert!(calls.is_empty());
        mode(&bin, 0o755);
        assert_eq!(start(dir.path()).0.unwrap(), 0);

        // `bin` is itself a link: the folder it points to is judged.
        let other = tempfile::tempdir().unwrap();
        let real = other.path().join("bin");
        std::fs::rename(&bin, &real).unwrap();
        symlink(&real, &bin).unwrap();
        mode(&real, 0o770);
        let (result, calls, _) = start(dir.path());
        assert!(result.is_err());
        assert!(calls.is_empty());
        mode(&real, 0o755);
        assert_eq!(start(dir.path()).0.unwrap(), 0);

        // So is the folder a linked installation folder points to.
        let link = other.path().join("install");
        symlink(dir.path(), &link).unwrap();
        assert_eq!(start(&link).0.unwrap(), 0);
        mode(dir.path(), 0o770);
        let (result, calls, _) = start(&link);
        assert!(result.is_err());
        assert!(calls.is_empty());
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

    /// A writer that fails every write with one kind of error.
    struct Failing(std::io::ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(self.0.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_output_write_is_an_error_unless_the_pipe_closed() {
        let line = r#"{"ready": true}"#;
        for json in [true, false] {
            let mut full = Failing(std::io::ErrorKind::StorageFull);
            let e = print_status(line, json, &mut full).unwrap_err();
            assert!(e.to_string().starts_with("cannot write the output"), "{e}");
            let mut closed = Failing(std::io::ErrorKind::BrokenPipe);
            print_status(line, json, &mut closed).unwrap();
        }
    }
}
