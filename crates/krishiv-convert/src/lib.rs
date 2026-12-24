// SPDX-License-Identifier: Apache-2.0
#![doc = include_str!("../README.md")]

#[cfg(feature = "commands")]
pub mod commands;
mod edit;
mod project;
mod properties;
mod py_lex;
mod python;
mod report;
mod settings;
mod sql;
mod sql_lex;
mod yaml;

pub use project::{ConvertError, Options, Project};
use report::Notes;
pub use report::{ENGINE_VERSION, Entry, Outcome, Report};

/// A data check that came from an expectation: it counts the rows for which `expr` is not true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The table, as the source names it.
    pub dataset: String,
    /// The name of the expectation.
    pub name: String,
    /// The condition, in Spark SQL.
    pub expr: String,
}

/// One converted source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// The new text of the file.
    pub text: String,
    /// The file's lines of the report.
    pub entries: Vec<Entry>,
    /// The checks its expectations became.
    pub checks: Vec<Check>,
}

impl Converted {
    fn unchanged(source: &str, notes: Notes<'_>) -> Self {
        Self {
            text: source.to_owned(),
            entries: notes.finish(),
            checks: Vec::new(),
        }
    }
}

/// Converts one `.sql` file of a pipeline. `file` is its name in the report.
#[must_use]
pub fn convert_sql(file: &str, source: &str) -> Converted {
    sql::convert(file, source)
}

/// Converts one `.py` file of a pipeline. `file` is its name in the report. The code is read, never run.
#[must_use]
pub fn convert_python(file: &str, source: &str) -> Converted {
    python::convert(file, source)
}
