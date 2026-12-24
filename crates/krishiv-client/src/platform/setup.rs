// SPDX-License-Identifier: Apache-2.0
//! `krishiv platform setup`: install a platform release on this machine with that release's own installer.
//!
//! `install.sh` and `SHA256SUMS` of one named release are fetched over HTTPS with `curl` (the installer needs it
//! too). The installer runs only when its SHA-256 is the one `SHA256SUMS` gives for it, and its exit code is
//! passed on. Both files come from the same release, so the check finds a damaged or partial download; who
//! published them is HTTPS's answer (and the release's Sigstore bundles, for a person who checks them).

use std::io::Write;
use std::path::{Path, PathBuf};

use aws_lc_rs::digest;

use super::{Runner, emit, shell_word, trusted};
use crate::api::PlatformError;

/// The platform release installed when `--version` is not given. Release preparation raises it.
pub(super) const DEFAULT_RELEASE: &str = "0.1.0";

/// Where a release's files are.
const RELEASES: &str = "https://github.com/KrishivAI/krishiv-platform/releases/download";

/// `krishiv platform setup`.
#[derive(Debug, clap::Args)]
pub struct SetupArgs {
    /// Then open the setup page in this machine's browser (the host command's `setup --open`).
    #[arg(long)]
    pub(crate) open: bool,
    /// The platform release to install, for example `0.1.0`.
    #[arg(long = "version", value_name = "VERSION", default_value = DEFAULT_RELEASE)]
    pub(crate) release: String,
    /// Keep an installation that is already there, with its data, and start it (the installer's `--reuse`).
    #[arg(long)]
    pub(crate) reuse: bool,
}

/// A folder only this user can enter, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path =
            std::env::temp_dir().join(format!("krishiv-setup-{}-{nanos}", std::process::id()));
        // Not recursive: a folder someone else made under this name is an error, not ours to use.
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `release` without its optional `v`, refused unless it is a plain version: it becomes part of a URL.
fn version(release: &str) -> Result<&str, PlatformError> {
    let v = release.strip_prefix('v').unwrap_or(release);
    let plain = v.starts_with(|c: char| c.is_ascii_digit())
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !v.contains("..");
    if plain {
        Ok(v)
    } else {
        Err(PlatformError::Usage(format!(
            "`{release}` is not a release version, for example {DEFAULT_RELEASE}"
        )))
    }
}

/// The `curl` words that write `url` to stdout: HTTPS only, redirects included. `-q` comes first so that
/// no `.curlrc` can turn certificate checks off or add a proxy.
fn fetch_words(url: &str) -> Vec<String> {
    [
        "-q",
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--connect-timeout",
        "30",
        "--max-time",
        "120",
        "--max-filesize",
        "4194304",
        url,
    ]
    .map(str::to_owned)
    .to_vec()
}

fn fetch(url: &str, runner: Runner<'_>) -> Result<String, PlatformError> {
    let (code, body) = runner(Path::new("curl"), &fetch_words(url), true)
        .map_err(|e| PlatformError::Other(format!("cannot run curl: {e}")))?;
    if code == 0 {
        Ok(body)
    } else {
        Err(PlatformError::Other(format!(
            "cannot download {url} (curl exited with {code}); nothing was installed"
        )))
    }
}

/// The one sum `sums` (the output of `sha256sum`) gives for `name`.
fn listed_sum<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    let mut found = sums.lines().filter_map(|line| {
        let (sum, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim_start();
        let file = file.strip_prefix('*').unwrap_or(file);
        let file = file.strip_prefix("./").unwrap_or(file);
        (file == name).then_some(sum)
    });
    let sum = found.next()?;
    found.next().is_none().then_some(sum)
}

fn sha256_hex(bytes: &[u8]) -> String {
    digest::digest(&digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Runs `krishiv platform setup` into `dir` (absolute); the installer's exit code, or, after a successful
/// install with `--open`, the exit code of the installation's `setup --open`.
pub(super) fn setup(
    args: &SetupArgs,
    dir: &Path,
    print: bool,
    runner: Runner<'_>,
    out: &mut dyn Write,
) -> Result<i32, PlatformError> {
    let release = version(&args.release)?;
    let base = format!("{RELEASES}/v{release}");
    let script_url = format!("{base}/install.sh");
    let sums_url = format!("{base}/SHA256SUMS");
    let folder = dir
        .to_str()
        .ok_or_else(|| PlatformError::Usage(format!("{} is not valid UTF-8", dir.display())))?;
    let mut options = vec!["--dir".to_owned(), folder.to_owned()];
    if args.reuse {
        options.push("--reuse".to_owned());
    }
    if print {
        let quoted: Vec<String> = options.iter().map(|w| shell_word(w)).collect();
        let mut lines = vec![
            format!("# download {script_url} and check it against {sums_url}"),
            format!("sh install.sh {}", quoted.join(" ")),
        ];
        if args.open {
            lines.push(format!(
                "{} setup --open",
                shell_word(&super::host_command(dir).display().to_string())
            ));
        }
        emit(out, &lines.join("\n"))?;
        return Ok(0);
    }
    if cfg!(windows) {
        return Err(PlatformError::Usage(
            "the platform's installer needs Linux or macOS".to_owned(),
        ));
    }

    let sums = fetch(&sums_url, &mut *runner)?;
    let script = fetch(&script_url, &mut *runner)?;
    let want = listed_sum(&sums, "install.sh").ok_or_else(|| {
        PlatformError::Other(format!(
            "{sums_url} does not give one sum for install.sh; nothing was installed"
        ))
    })?;
    let got = sha256_hex(script.as_bytes());
    if !got.eq_ignore_ascii_case(want) {
        return Err(PlatformError::Other(format!(
            "checksum mismatch: install.sh of {release} (expected {want}, got {got}); nothing was installed"
        )));
    }

    let code = {
        let scratch = Scratch::new()
            .map_err(|e| PlatformError::Other(format!("cannot make a temporary folder: {e}")))?;
        let path = scratch.0.join("install.sh");
        std::fs::write(&path, &script)
            .map_err(|e| PlatformError::Other(format!("cannot write {}: {e}", path.display())))?;
        let mut words = vec![path.display().to_string()];
        words.extend(options);
        runner(Path::new("sh"), &words, false)
            .map_err(|e| PlatformError::Other(format!("cannot run sh: {e}")))?
            .0
    };
    if code != 0 || !args.open {
        return Ok(code);
    }
    // Looked up only now: the installer has written it.
    let host = super::host_command(dir);
    trusted(dir, &host)?;
    // Stdout stays the terminal's: the host command prints one fixed line, and the one-use link never passes
    // through this process.
    let (code, _) = runner(&host, &["setup".to_owned(), "--open".to_owned()], false)
        .map_err(|e| PlatformError::Other(format!("cannot run {}: {e}", host.display())))?;
    Ok(code)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::api::{EXIT_FAILED, EXIT_USAGE};
    use crate::platform::run_program;

    /// What a run did: its result, the programs it started, what it printed and where the installer was.
    struct Ran {
        result: Result<i32, PlatformError>,
        calls: Vec<String>,
        out: String,
        script: Option<PathBuf>,
    }

    /// The release a fake `curl` serves. `sh` runs the served installer for real; the host command is only
    /// recorded, and answers `open`.
    fn run(args: &SetupArgs, dir: &Path, script: &str, sums: Option<&str>, open: i32) -> Ran {
        let good = format!("{}  install.sh\n", sha256_hex(script.as_bytes()));
        let sums = sums.map_or(good, str::to_owned);
        let mut calls = Vec::new();
        let mut at = None;
        let mut runner = |program: &Path, words: &[String], capture: bool| {
            if program == Path::new("curl") {
                let url = words.last().map_or("", String::as_str);
                calls.push(format!("curl {url}"));
                assert!(capture);
                assert_eq!(words[2..4], ["--proto", "=https"]);
                let body = if url.ends_with("SHA256SUMS") {
                    sums.clone()
                } else {
                    script.to_owned()
                };
                Ok((0, body))
            } else if program == Path::new("sh") {
                calls.push(format!("sh {}", words[1..].join(" ")));
                at = Some(PathBuf::from(&words[0]));
                let folder = Path::new(&words[0]).parent().unwrap();
                let mode = std::fs::metadata(folder).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700);
                run_program(program, words, capture)
            } else {
                calls.push(format!("{} {}", program.display(), words.join(" ")));
                Ok((open, String::new()))
            }
        };
        let mut out = Vec::new();
        let result = setup(args, dir, false, &mut runner, &mut out);
        Ran {
            result,
            calls,
            out: String::from_utf8(out).unwrap(),
            script: at,
        }
    }

    fn args(open: bool) -> SetupArgs {
        SetupArgs {
            open,
            release: DEFAULT_RELEASE.to_owned(),
            reuse: false,
        }
    }

    /// An installation folder with a host command this user alone can write.
    fn installed() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let host = dir.path().join("krishiv");
        std::fs::write(&host, "#!/bin/sh\n").unwrap();
        for p in [dir.path().to_path_buf(), host] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir
    }

    #[test]
    fn curl_reads_no_config_file() {
        // `-q` disables `.curlrc` only as the first argument.
        assert_eq!(fetch_words("https://example.invalid/x")[0], "-q");
    }

    #[test]
    fn a_checked_installer_runs_with_the_folder_and_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let ran = run(
            &args(false),
            dir.path(),
            "[ \"$1\" = --dir ] || exit 64\ntouch \"$2/ran\"\n",
            None,
            0,
        );
        assert_eq!(ran.result.unwrap(), 0);
        assert!(dir.path().join("ran").is_file());
        assert_eq!(
            ran.calls,
            [
                format!("curl {RELEASES}/v0.1.0/SHA256SUMS"),
                format!("curl {RELEASES}/v0.1.0/install.sh"),
                format!("sh --dir {}", dir.path().display()),
            ]
        );
        let script = ran.script.unwrap();
        assert!(!script.exists() && !script.parent().unwrap().exists());
    }

    #[test]
    fn a_wrong_missing_or_doubled_sum_runs_nothing() {
        let dir = installed();
        let zero = "0".repeat(64);
        let script = "exit 0\n";
        let right = sha256_hex(script.as_bytes());
        for (sums, message) in [
            (format!("{zero}  install.sh\n"), "checksum mismatch"),
            (format!("{right}  compose.yml\n"), "does not give one sum"),
            (String::new(), "does not give one sum"),
            (
                format!("{right}  install.sh\n{zero}  install.sh\n"),
                "does not give one sum",
            ),
        ] {
            let ran = run(&args(true), dir.path(), script, Some(&sums), 0);
            let e = ran.result.unwrap_err();
            assert_eq!(e.exit_code(), EXIT_FAILED);
            assert!(e.to_string().contains(message), "{e}");
            assert!(e.to_string().contains("nothing was installed"), "{e}");
            assert_eq!(ran.calls.len(), 2, "{:?}", ran.calls);
        }
        // `sha256sum`'s other spellings of a name, and the known sum of `abc`.
        assert_eq!(listed_sum("aa *./install.sh\n", "install.sh"), Some("aa"));
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_failed_download_runs_nothing() {
        let mut calls = 0;
        let mut runner = |_: &Path, _: &[String], _: bool| {
            calls += 1;
            Ok((22, String::new()))
        };
        let e = setup(
            &args(false),
            Path::new("/x"),
            false,
            &mut runner,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(e.to_string().contains("curl exited with 22"), "{e}");
        assert_eq!(calls, 1);
    }

    #[test]
    fn the_installers_refusals_keep_their_exit_codes_and_open_nothing() {
        let dir = installed();
        for (script, code) in [
            ("echo 'missing: Docker 24 or later' >&2\nexit 2\n", 2),
            ("echo 'missing: port 8470 in use' >&2\nexit 2\n", 2),
            ("exit 3\n", 3),
            ("exit 1\n", 1),
        ] {
            let ran = run(&args(true), dir.path(), script, None, 0);
            assert_eq!(ran.result.unwrap(), code);
            assert_eq!(ran.calls.len(), 3, "{:?}", ran.calls);
        }
    }

    #[test]
    fn a_second_run_opens_the_setup_page_and_passes_on_its_exit_code() {
        let dir = installed();
        let host = dir.path().join("krishiv");
        for open in [0, 4, 1] {
            let ran = run(&args(true), dir.path(), "exit 0\n", None, open);
            assert_eq!(ran.result.unwrap(), open);
            assert_eq!(
                ran.calls.last().unwrap(),
                &format!("{} setup --open", host.display())
            );
            assert_eq!(ran.out, "");
        }
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o757)).unwrap();
        let ran = run(&args(true), dir.path(), "exit 0\n", None, 0);
        assert!(ran.result.is_err());
        assert_eq!(ran.calls.len(), 3, "{:?}", ran.calls);
    }

    #[test]
    fn reuse_is_passed_on_and_print_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = args(false);
        a.reuse = true;
        let ran = run(&a, dir.path(), "[ \"$3\" = --reuse ] || exit 64\n", None, 0);
        assert_eq!(ran.result.unwrap(), 0);

        a.open = true;
        a.release = "v1.2.3-rc.1".to_owned();
        let mut runner = |_: &Path, _: &[String], _: bool| -> std::io::Result<(i32, String)> {
            Err(std::io::Error::other("nothing runs"))
        };
        let mut out = Vec::new();
        let code = setup(&a, Path::new("/opt/k s"), true, &mut runner, &mut out).unwrap();
        assert_eq!(code, 0);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!(
                "# download {RELEASES}/v1.2.3-rc.1/install.sh and check it against \
                 {RELEASES}/v1.2.3-rc.1/SHA256SUMS\n\
                 sh install.sh --dir '/opt/k s' --reuse\n\
                 '/opt/k s/krishiv' setup --open\n"
            )
        );
    }

    #[test]
    fn print_fails_when_the_lines_cannot_be_written_but_not_when_the_pipe_closed() {
        struct Failing(std::io::ErrorKind);
        impl Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let print = |kind| {
            let mut runner = |_: &Path, _: &[String], _: bool| Ok((0, String::new()));
            setup(
                &args(false),
                Path::new("/x"),
                true,
                &mut runner,
                &mut Failing(kind),
            )
        };
        let e = print(std::io::ErrorKind::StorageFull).unwrap_err();
        assert!(e.to_string().starts_with("cannot write the output"), "{e}");
        assert_eq!(print(std::io::ErrorKind::BrokenPipe).unwrap(), 0);
    }

    #[test]
    fn a_version_that_would_change_the_address_is_refused() {
        for bad in ["", "v", "latest", "1.0/../x", "1..2", "1.0?x", "1.0 "] {
            let e = version(bad).unwrap_err();
            assert_eq!(e.exit_code(), EXIT_USAGE, "{bad}");
        }
        assert_eq!(version("v0.2.0").unwrap(), "0.2.0");
    }
}
