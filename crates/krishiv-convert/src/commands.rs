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
    /// Print the report as one JSON object.
    #[arg(long)]
    pub json: bool,
}

/// Runs `krishiv convert`; the process exit code: 0, 1 when it failed or `--check` found something, 2 for wrong use.
pub fn run_convert(args: &ConvertArgs) -> i32 {
    match convert(args, &mut std::io::stdout().lock()) {
        Ok(code) => code,
        Err(e) => {
            // A closed stderr leaves only the exit code to report the failure.
            let _ = writeln!(
                std::io::stderr(),
                "krishiv convert: {}",
                printable(&e.to_string())
            );
            if matches!(e, ConvertError::Usage(_)) {
                2
            } else {
                1
            }
        }
    }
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
    // The work is done; a closed stdout does not undo that.
    let _ = if args.json {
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
    Ok(i32::from(args.check && !report.is_complete()))
}

/// Without control characters: the text comes from files that may not be ours, and may be shown on a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}
