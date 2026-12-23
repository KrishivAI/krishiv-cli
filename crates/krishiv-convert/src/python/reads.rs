// SPDX-License-Identifier: Apache-2.0
//! Whether a function reads a stream. Every name it uses is looked up in the file; one whose value the file does
//! not show may be a stream, and is never taken for a batch.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use super::{Api, File, Reads, Use};
use crate::{py_lex::Kind, sql};

/// Names that hold no stream: Python's words and built-in functions, and what Databricks and Spark define.
const PLAIN: [&str; 78] = [
    "False",
    "None",
    "True",
    "and",
    "as",
    "assert",
    "async",
    "await",
    "break",
    "class",
    "continue",
    "def",
    "del",
    "elif",
    "else",
    "except",
    "finally",
    "for",
    "from",
    "global",
    "if",
    "import",
    "in",
    "is",
    "lambda",
    "nonlocal",
    "not",
    "or",
    "pass",
    "raise",
    "return",
    "try",
    "while",
    "with",
    "yield",
    "abs",
    "all",
    "any",
    "bool",
    "bytes",
    "dict",
    "enumerate",
    "filter",
    "float",
    "format",
    "frozenset",
    "getattr",
    "hasattr",
    "int",
    "isinstance",
    "len",
    "list",
    "map",
    "max",
    "min",
    "next",
    "open",
    "print",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "sorted",
    "str",
    "sum",
    "tuple",
    "type",
    "zip",
    "Exception",
    "KeyError",
    "ValueError",
    "__file__",
    "__name__",
    "spark",
    "sc",
    "dbutils",
    "display",
];

/// Modules that give no stream by themselves. Their streams are read through `readStream` or `read_stream`.
const MODULES: [&str; 23] = [
    "__future__",
    "collections",
    "dataclasses",
    "datetime",
    "decimal",
    "delta",
    "dlt",
    "enum",
    "functools",
    "hashlib",
    "itertools",
    "json",
    "logging",
    "math",
    "operator",
    "os",
    "pathlib",
    "pyspark",
    "re",
    "string",
    "time",
    "typing",
    "uuid",
];

/// Methods that take names, paths, options and columns, never a table: their arguments say nothing on what is read.
const NO_TABLES: [&str; 27] = [
    "agg",
    "alias",
    "cast",
    "col",
    "createDataFrame",
    "csv",
    "drop",
    "filter",
    "format",
    "groupBy",
    "json",
    "load",
    "option",
    "options",
    "orc",
    "parquet",
    "range",
    "read",
    "read_stream",
    "schema",
    "select",
    "table",
    "text",
    "where",
    "withColumn",
    "withColumnRenamed",
    "withWatermark",
];

/// What the names of the file stand for.
#[derive(Default)]
pub(super) struct Names {
    /// The bodies of the functions. A name may be defined more than once.
    bodies: BTreeMap<String, Vec<Range<usize>>>,
    /// The values given to variables outside functions.
    values: BTreeMap<String, Vec<Range<usize>>>,
    /// Variables outside functions that something may change in place.
    changed: BTreeSet<String>,
    /// Imported names, and whether they come from one of [`MODULES`].
    imported: BTreeMap<String, bool>,
    /// Whether a name that is not found comes from one of [`MODULES`], imported with `*`.
    star: bool,
}

impl File<'_> {
    /// The tokens of the body of the `def` or `class` at line `at`.
    pub(super) fn body(&self, at: usize) -> Range<usize> {
        let Some(def) = self.lines.get(at) else {
            return 0..0;
        };
        let end = self
            .lines
            .iter()
            .skip(at + 1)
            .take_while(|l| l.indent > def.indent)
            .last()
            .unwrap_or(def);
        // The parameters are part of it, for a body on the same line.
        def.tokens.start + 2..end.tokens.end
    }

    pub(super) fn names(&self) -> Names {
        let mut names = Names::default();
        let mut unknown_star = self.source.contains("%run");
        let mut known_star = false;
        let mut inside = 0;
        for (at, line) in self.lines.iter().enumerate() {
            let start = line.tokens.start;
            let first = self.word(start);
            if first == "def" {
                let name = self.word(start + 1).to_owned();
                names.bodies.entry(name).or_default().push(self.body(at));
            }
            if matches!(first, "import" | "from") {
                let words: Vec<_> = line.tokens.clone().map(|i| self.word(i)).collect();
                match imported(&words, &mut names.imported) {
                    Some(true) => known_star = true,
                    Some(false) => unknown_star = true,
                    None => {}
                }
            }
            if self.is_name(start) && (self.symbol(start + 1, b'.') || self.symbol(start + 1, b'['))
            {
                names.changed.insert(first.to_owned());
            }
            if start < inside {
                continue;
            }
            if matches!(first, "def" | "class" | "async") {
                inside = self.body(at).end;
                continue;
            }
            let (targets, value) = self.targets(&line.tokens);
            for target in targets {
                let values = names.values.entry(target.to_owned()).or_default();
                values.push(value.clone());
            }
        }
        names.star = known_star && !unknown_star;
        names
    }

    /// The names that a line gives a value, and that value: `a = ...`, `a, b = ...`, `a += ...` or `for a in ...`.
    fn targets(&self, line: &Range<usize>) -> (Vec<&str>, Range<usize>) {
        let looped = self.word(line.start) == "for";
        let mut names = Vec::new();
        for i in line.start + usize::from(looped)..line.end {
            match self.tokens.get(i).map(|t| &t.kind) {
                Some(Kind::Name) if looped && self.word(i) == "in" => {
                    return (names, i + 1..line.end);
                }
                Some(Kind::Name) => names.push(self.word(i)),
                Some(Kind::Symbol(b',' | b'(' | b')' | b'*')) => {}
                // `a: DataFrame = ...` has its type in the value, which reads nothing.
                Some(Kind::Symbol(b'=' | b':') | Kind::Compound) if !looped => {
                    return (names, i + 1..line.end);
                }
                // `a += ...` and the like, whose operator may be two tokens.
                Some(Kind::Symbol(_)) if self.symbol(i + 1, b'=') => {
                    return (names, i + 2..line.end);
                }
                _ => break,
            }
        }
        (Vec::new(), 0..0)
    }

    /// Whether `name` is a parameter or variable of the function with this body.
    fn is_local(&self, body: &Range<usize>, name: &str) -> bool {
        let lines = self
            .lines
            .iter()
            .filter(|l| l.tokens.start < body.end && l.tokens.end > body.start);
        for line in lines {
            let start = line.tokens.start;
            let def = self.word(start) == "def";
            if def
                && self.arguments(start + 2).iter().any(|a| {
                    (a.tokens.start..a.tokens.end)
                        .find(|&i| self.is_name(i))
                        .is_some_and(|i| self.word(i) == name)
                })
            {
                return true;
            }
            if !def && self.targets(&line.tokens).0.contains(&name) {
                return true;
            }
        }
        // `for a in`, `as a`, `lambda a:` and `a := ...` within a line.
        body.clone().any(|i| match self.word(i) {
            "as" => self.word(i + 1) == name,
            word @ ("for" | "lambda") => {
                let end = if word == "for" { "in" } else { ":" };
                (i + 1..body.end)
                    .take_while(|&j| self.word(j) != end)
                    .any(|j| self.word(j) == name)
            }
            word => word == name && !self.after_dot(i) && self.word(i + 1) == ":=",
        })
    }

    /// What code reads, in itself or in the names of the file it uses.
    pub(super) fn reads(
        &self,
        body: &Range<usize>,
        names: &Names,
        uses: &[Use],
        seen: &mut Vec<String>,
    ) -> Reads {
        let mut found = Reads::Nothing;
        let mut i = body.start;
        while i < body.end {
            // A read of the module may have been imported under any name.
            let used = uses.iter().find(|u| u.tokens.start == i);
            let here = match (used.map(|u| u.api), self.tokens.get(i).map(|t| &t.kind)) {
                (Some(Api::Read { stream: true }), _) => Reads::Stream,
                (Some(Api::Read { stream: false }), _) => Reads::Batch,
                (Some(_), _) => Reads::Nothing,
                (_, Some(Kind::Text { body, .. }))
                    if sql::reads_stream(self.source.get(body.clone()).unwrap_or_default()) =>
                {
                    Reads::Stream
                }
                (_, Some(Kind::Name)) => match self.word(i) {
                    "readStream" | "read_stream" => Reads::Stream,
                    "read" | "table" | "sql" | "createDataFrame" | "range" if self.after_dot(i) => {
                        Reads::Batch
                    }
                    _ => self.name_reads(i, body, names, uses, seen),
                },
                _ => Reads::Nothing,
            };
            found = found.max(here);
            let skipped =
                self.after_dot(i) && self.symbol(i + 1, b'(') && NO_TABLES.contains(&self.word(i));
            i = if skipped {
                self.after_bracket(i + 1)
            } else {
                i + 1
            };
        }
        found
    }

    /// What the name at `at` reads, in code with this body.
    fn name_reads(
        &self,
        at: usize,
        body: &Range<usize>,
        names: &Names,
        uses: &[Use],
        seen: &mut Vec<String>,
    ) -> Reads {
        let name = self.word(at);
        let method = self.after_dot(at);
        // `name=` is a keyword or the start of an assignment.
        if (method && !self.symbol(at + 1, b'('))
            || self.symbol(at + 1, b'=')
            || (!method && self.is_local(body, name) && !names.bodies.contains_key(name))
        {
            return Reads::Nothing;
        }
        let found = match names.bodies.get(name) {
            Some(bodies) => bodies,
            None if method || PLAIN.contains(&name) => return Reads::Nothing,
            // A variable of a function around this one: its value comes from the caller.
            None if self
                .around(body, names)
                .any(|outer| self.is_local(outer, name)) =>
            {
                return Reads::Unsure;
            }
            None => match (names.values.get(name), names.imported.get(name)) {
                (Some(values), None) if !names.changed.contains(name) => values,
                (None, Some(true)) => return Reads::Nothing,
                (None, None) if names.star => return Reads::Nothing,
                _ => return Reads::Unsure,
            },
        };
        if seen.iter().any(|s| s == name) {
            return Reads::Nothing;
        }
        seen.push(name.to_owned());
        let mut each: Vec<_> = found
            .iter()
            .map(|body| self.reads(body, names, uses, seen))
            .collect();
        each.dedup();
        match each.as_slice() {
            [one] => *one,
            _ => Reads::Unsure,
        }
    }

    /// The bodies of the functions around `body`.
    fn around<'n>(
        &self,
        body: &Range<usize>,
        names: &'n Names,
    ) -> impl Iterator<Item = &'n Range<usize>> {
        let body = body.clone();
        names
            .bodies
            .values()
            .flatten()
            .filter(move |outer| outer.start < body.start && body.end <= outer.end)
    }
}

/// Adds the names of an import line. For `import *`: whether the module is one of [`MODULES`].
fn imported(words: &[&str], names: &mut BTreeMap<String, bool>) -> Option<bool> {
    let known = |root: Option<&&str>| root.is_some_and(|root| MODULES.contains(root));
    let mut add = |name: &str, known: bool| {
        let entry = names.entry(name.to_owned()).or_insert(known);
        *entry &= known;
    };
    match words {
        ["import", modules @ ..] => {
            for module in modules.split(|w| *w == ",") {
                let local = match module {
                    [.., "as", local] | [local, ..] => local,
                    [] => continue,
                };
                add(local, known(module.first()));
            }
        }
        ["from", rest @ ..] => {
            let known = known(rest.first());
            let at = rest.iter().position(|w| *w == "import")?;
            let list = rest.get(at + 1..).unwrap_or_default();
            if list == ["*"] {
                return Some(known);
            }
            for item in list.split(|w| matches!(*w, "," | "(" | ")")) {
                if let Some(local) = item.last() {
                    add(local, known);
                }
            }
        }
        _ => {}
    }
    None
}
