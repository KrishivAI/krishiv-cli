// SPDX-License-Identifier: Apache-2.0
//! The command `krishiv convert`, with its clap arguments.

use std::io::Write;
use std::path::PathBuf;

use crate::{ConvertError, Options, Outcome, Project};

/// `krishiv convert <FILE> [DIR]`. Runs on this machine.
#[derive(Debug, clap::Args)]
pub struct ConvertArgs {
    /// A Databricks bundle (its folder or databricks.yml), the settings of one pipeline (.yml or .json), a .py or .sql
    /// file, or a folder of them.
    #[arg(value_name = "FILE")]
    pub input: PathBuf,
    /// The folder to create; the project's name in the current folder when absent. It must be empty, a `.git` folder
    /// aside.
    pub dir: Option<PathBuf>,
    /// The project's name; taken from the input when absent.
    #[arg(long)]
    pub name: Option<String>,
    /// The folder the pipelines keep their state in, such as `s3://bucket/pipelines`. Each gets its own folder there.
    #[arg(long, value_name = "URI")]
    pub storage: Option<String>,
    /// Print the report and write nothing; exit 1 when something does not carry over.
    #[arg(long, conflicts_with = "dir")]
    pub check: bool,
    /// Print the report as one JSON object; an error is one on stderr.
    #[arg(long)]
    pub json: bool,
}

/// Runs `krishiv convert`; the process exit code: 0, 1 when it failed or `--check` found something, 2 for wrong use.
pub fn run_convert(args: &ConvertArgs) -> i32 {
    run(
        args,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    )
}

fn run(args: &ConvertArgs, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let e = match convert(args, out) {
        Ok(code) => return code,
        Err(e) => e,
    };
    let message = printable(&e.to_string());
    let (code, name) = match e {
        ConvertError::Usage(_) => (2, "usage"),
        _ => (1, "failed"),
    };
    // A closed stderr leaves only the exit code to report the failure.
    let _ = if args.json {
        // The same object for every `krishiv` command.
        let doc = serde_json::json!({"error": {
            "code": name,
            "class": null,
            "sqlstate": null,
            "message": message,
            "hint": null,
            "request_id": null,
        }});
        writeln!(err, "{doc}")
    } else {
        writeln!(err, "krishiv convert: {message}")
    };
    code
}

fn convert(args: &ConvertArgs, out: &mut dyn Write) -> Result<i32, ConvertError> {
    let options = Options {
        name: args.name.clone(),
        storage: args.storage.clone(),
    };
    let project = Project::convert(&args.input, &options)?;
    let report = &project.report;
    let dir = args
        .dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(&project.name));
    if !args.check {
        project.write(&dir)?;
    }
    let printed = if args.json {
        writeln!(out, "{:#}", report.to_json())
    } else if args.check {
        write!(out, "{}", printable(&report.to_markdown()))
    } else {
        let counts: Vec<String> = Outcome::ALL
            .iter()
            .map(|&o| format!("{} {}", report.count(o), o.label()))
            .collect();
        writeln!(
            out,
            "Created the project `{}` in {}: {}.\nNext: read {}.",
            project.name,
            dir.display(),
            counts.join(", "),
            dir.join("migration-report.md").display()
        )
    };
    // With `--check` the report is nowhere else. Without it the project is written, and a closed stdout does not undo that.
    if args.check {
        printed
            .and_then(|()| out.flush())
            .map_err(|source| ConvertError::Io {
                path: "standard output".into(),
                source,
            })?;
    }
    Ok(i32::from(args.check && !report.is_complete()))
}

/// Without control characters: the text comes from files that may not be ours, and may be shown on a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind, Write};
    use std::path::Path;

    use super::{ConvertArgs, run};

    /// A stdout that nobody reads; with `true` it fails only when flushed.
    struct Closed(bool);

    impl Write for Closed {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0 {
                Ok(bytes.len())
            } else {
                Err(Error::from(ErrorKind::BrokenPipe))
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(Error::from(ErrorKind::BrokenPipe))
        }
    }

    fn args(input: &Path, json: bool) -> ConvertArgs {
        ConvertArgs {
            input: input.to_owned(),
            dir: None,
            name: None,
            storage: None,
            check: true,
            json,
        }
    }

    #[test]
    fn an_error_is_text_or_one_json_object() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.yml");
        std::fs::write(&broken, "a: [\n").unwrap();
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        for (input, code, name) in [(&broken, 1, "failed"), (&empty, 2, "usage")] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(run(&args(input, true), &mut out, &mut err), code);
            assert!(out.is_empty());
            let doc: serde_json::Value = serde_json::from_slice(&err).unwrap();
            assert_eq!(doc["error"]["code"], name);
            let message = doc["error"]["message"].as_str().unwrap();

            let mut err = Vec::new();
            assert_eq!(run(&args(input, false), &mut out, &mut err), code);
            assert_eq!(
                String::from_utf8(err).unwrap(),
                format!("krishiv convert: {message}\n")
            );
        }
    }

    #[test]
    fn a_report_that_cannot_be_printed_fails_the_check_only() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("a.sql");
        std::fs::write(&input, "CREATE MATERIALIZED VIEW a AS SELECT 1;\n").unwrap();
        for json in [false, true] {
            let mut args = args(&input, json);
            assert_eq!(run(&args, &mut Vec::new(), &mut Vec::new()), 0);
            for late in [false, true] {
                let mut err = Vec::new();
                assert_eq!(run(&args, &mut Closed(late), &mut err), 1);
                assert!(String::from_utf8(err).unwrap().contains("standard output"));
            }
            args.check = false;
            args.dir = Some(dir.path().join(format!("out-{json}")));
            assert_eq!(run(&args, &mut Closed(false), &mut Vec::new()), 0);
        }
    }
}
