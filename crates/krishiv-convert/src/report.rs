// SPDX-License-Identifier: Apache-2.0
//! The migration report: one line per construct, and the counts.

use std::fmt::Write as _;

use serde_json::{Value, json};

/// The oldest engine that reads the converted files (Spark 4.3's pipeline grammar and Python API).
pub const ENGINE_VERSION: &str = "0.4";

/// What became of one construct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    /// The converted file means the same.
    Translated,
    /// It runs, and the note says what is not the same.
    Different,
    /// Left in the file as it was, so that the pipeline does not start and quietly give other rows or access.
    NotTranslated,
    /// Not a construct this version knows. Left as it was.
    NotRecognised,
}

impl Outcome {
    /// Every outcome, in the order of the report's counts.
    pub const ALL: [Self; 4] = [
        Self::Translated,
        Self::Different,
        Self::NotTranslated,
        Self::NotRecognised,
    ];

    /// The words of the Markdown report.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Translated => "translated",
            Self::Different => "translated with a difference",
            Self::NotTranslated => "not translated",
            Self::NotRecognised => "not recognised",
        }
    }

    /// The name in the JSON report.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Translated => "translated",
            Self::Different => "translated_with_difference",
            Self::NotTranslated => "not_translated",
            Self::NotRecognised => "not_recognised",
        }
    }
}

/// One construct of a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The source file, as the report names it.
    pub file: String,
    /// The line in the source file, from 1.
    pub line: usize,
    /// What was found, in the source's own words.
    pub construct: String,
    /// What became of it.
    pub outcome: Outcome,
    /// What differs, or why it was not translated and what to do. Empty when there is nothing to say.
    pub note: String,
}

/// The report of one conversion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// One entry per construct, by file and line.
    pub entries: Vec<Entry>,
}

impl Report {
    /// How many constructs had this outcome.
    #[must_use]
    pub fn count(&self, outcome: Outcome) -> usize {
        self.entries.iter().filter(|e| e.outcome == outcome).count()
    }

    /// Whether every construct was translated, with or without a difference.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.count(Outcome::NotTranslated) + self.count(Outcome::NotRecognised) == 0
    }

    /// `migration-report.md`.
    #[must_use]
    pub fn to_markdown(&self) -> String {
        let mut out = String::from("# Migration report\n");
        let mut file = None;
        for entry in &self.entries {
            if file != Some(&entry.file) {
                file = Some(&entry.file);
                let _ = write!(
                    out,
                    "\n## {}\n\n| Line | Construct | Result | Note |\n|---|---|---|---|\n",
                    cell(&entry.file)
                );
            }
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} |",
                entry.line,
                code(&entry.construct),
                entry.outcome.label(),
                cell(&entry.note)
            );
        }
        out.push_str("\n## Counts\n\n| Result | Constructs |\n|---|---|\n");
        for outcome in Outcome::ALL {
            let _ = writeln!(out, "| {} | {} |", outcome.label(), self.count(outcome));
        }
        let _ = writeln!(
            out,
            "\nThe converted project needs Krishiv {ENGINE_VERSION} or newer."
        );
        out
    }

    /// `migration-report.json`: the same for a program, for example a pull request check.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let entries: Vec<Value> = self
            .entries
            .iter()
            .map(|e| {
                json!({
                    "file": e.file,
                    "line": e.line,
                    "construct": e.construct,
                    "result": e.outcome.key(),
                    "note": e.note,
                })
            })
            .collect();
        let counts: serde_json::Map<String, Value> = Outcome::ALL
            .iter()
            .map(|&o| (o.key().to_owned(), json!(self.count(o))))
            .collect();
        json!({ "format": 1, "engine": ENGINE_VERSION, "entries": entries, "counts": counts })
    }
}

/// Text in a table cell: one line, no column breaks, and no HTML from a source file.
fn cell(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('<', "&lt;")
}

/// Source text as code. A `|` needs its escape in a table even inside code.
fn code(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.replace('|', "\\|");
    if line.contains('`') {
        format!("`` {line} ``")
    } else {
        format!("`{line}`")
    }
}

/// The notes of one file while it is converted.
#[derive(Debug)]
pub(crate) struct Notes<'a> {
    file: &'a str,
    pub entries: Vec<Entry>,
}

impl<'a> Notes<'a> {
    pub(crate) fn new(file: &'a str) -> Self {
        Self {
            file,
            entries: Vec::new(),
        }
    }

    pub(crate) fn add(
        &mut self,
        line: usize,
        construct: impl Into<String>,
        outcome: Outcome,
        note: impl Into<String>,
    ) {
        self.entries.push(Entry {
            file: self.file.to_owned(),
            line,
            construct: construct.into(),
            outcome,
            note: note.into(),
        });
    }

    /// The entries by line; entries of one line keep the order they were found in.
    pub(crate) fn finish(mut self) -> Vec<Entry> {
        self.entries.sort_by_key(|e| e.line);
        self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Outcome, Report};

    fn report() -> Report {
        let entry = |file: &str, line, construct: &str, outcome, note: &str| Entry {
            file: file.into(),
            line,
            construct: construct.into(),
            outcome,
            note: note.into(),
        };
        Report {
            entries: vec![
                entry("a.py", 1, "import dlt", Outcome::Translated, ""),
                entry("a.py", 4, "a | `b`", Outcome::Different, "x | <b>\ny"),
                entry("b.sql", 2, "SELECT 1", Outcome::NotTranslated, "why"),
            ],
        }
    }

    #[test]
    fn markdown_has_a_table_per_file_and_ends_with_counts_and_the_engine() {
        let text = report().to_markdown();
        assert_eq!(text.matches("| Line | Construct |").count(), 2);
        assert!(text.contains("| 1 | `import dlt` | translated |  |"));
        assert!(
            text.contains(
                "| 4 | `` a \\| `b` `` | translated with a difference | x \\| &lt;b> y |"
            )
        );
        assert!(text.contains("| not translated | 1 |\n| not recognised | 0 |"));
        assert!(text.ends_with("needs Krishiv 0.4 or newer.\n"));
    }

    #[test]
    fn json_carries_the_same_entries_and_counts() {
        let json = report().to_json();
        assert_eq!(json["entries"][2]["result"], "not_translated");
        assert_eq!(json["entries"][2]["line"], 2);
        assert_eq!(json["counts"]["translated"], 1);
        assert_eq!(json["counts"]["not_recognised"], 0);
        assert!(!report().is_complete());
        assert!(Report::default().is_complete());
    }
}
