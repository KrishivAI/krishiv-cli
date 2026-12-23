// SPDX-License-Identifier: Apache-2.0
//! Whether a function reads a stream. Every name it uses is looked up in the file; one whose value the file does
//! not show may be a stream, and is never taken for a batch.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use super::{Api, File, Reads, Use};
use crate::{py_lex::Kind, sql};

/// Python's own words. None can be a variable.
const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// What Databricks defines in every file. A file that sets one of them again means the same thing.
const SESSION: [&str; 4] = ["spark", "sc", "dbutils", "display"];

/// Python's built-in names, unless the file gives one another value.
const PLAIN: [&str; 47] = [
    "abs",
    "all",
    "any",
    "bool",
    "bytes",
    "classmethod",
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
    "iter",
    "len",
    "list",
    "map",
    "max",
    "min",
    "next",
    "object",
    "open",
    "print",
    "property",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "sorted",
    "staticmethod",
    "str",
    "sum",
    "super",
    "tuple",
    "type",
    "zip",
    "Exception",
    "KeyError",
    "NotImplementedError",
    "RuntimeError",
    "ValueError",
    "__file__",
    "__name__",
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

/// Methods that change a list, a set or a dictionary in place.
const MUTATORS: [&str; 6] = ["add", "append", "extend", "insert", "setdefault", "update"];

/// Methods of a logger. They change nothing.
const LOGS: [&str; 6] = ["critical", "debug", "error", "exception", "info", "warning"];

/// How many names are followed for one function. Past it the reader gives up.
const MAX_NAMES: usize = 200;

/// What the names of the file stand for.
#[derive(Default)]
pub(super) struct Names {
    /// The bodies of the functions. A name may be defined more than once.
    bodies: BTreeMap<String, Vec<Range<usize>>>,
    /// The decorators of those functions, which may give the name another value.
    decorators: BTreeMap<String, Vec<Range<usize>>>,
    /// The values given to variables outside functions.
    values: BTreeMap<String, Vec<Range<usize>>>,
    /// Names that may be changed in place.
    changed: BTreeSet<String>,
    /// Names that may have a value that no other field shows: classes, `async` functions, and variables that a
    /// function sets or that are set in the middle of a line.
    rebound: BTreeSet<String>,
    /// Imported names, and whether they come from one of [`MODULES`].
    imported: BTreeMap<String, bool>,
    /// Whether a name that is not found comes from one of [`MODULES`], imported with `*`.
    star: bool,
}

/// In how much of a function a name is its own variable.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Local {
    No,
    /// In a comprehension, a `lambda` or a function within it.
    Part,
    Whole,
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
                let above = self.lines.iter().take(at).rev();
                let decorators = above.take_while(|l| self.symbol(l.tokens.start, b'@'));
                let list = names.decorators.entry(name.clone()).or_default();
                list.extend(decorators.map(|l| l.tokens.clone()));
                names.bodies.entry(name).or_default().push(self.body(at));
            }
            if matches!(first, "class" | "async") {
                names.rebound.extend(self.words(&(start + 1..start + 3)));
            }
            if matches!(first, "import" | "from") {
                let words: Vec<_> = line.tokens.clone().map(|i| self.word(i)).collect();
                match imported(&words, &mut names.imported) {
                    Some(true) => known_star = true,
                    Some(false) => unknown_star = true,
                    None => {}
                }
                // `import a as b` is no other value; `import a; b = ...` may be.
                if !line.tokens.clone().any(|i| self.symbol(i, b';')) {
                    continue;
                }
            }
            if self.is_name(start)
                && (self.symbol(start + 1, b'[')
                    || self.symbol(start + 1, b'.') && !LOGS.contains(&self.word(start + 2)))
            {
                names.changed.insert(first.to_owned());
            }
            let mutated = line.tokens.clone().filter(|&i| {
                self.is_name(i) && self.symbol(i + 1, b'.') && MUTATORS.contains(&self.word(i + 2))
            });
            names
                .changed
                .extend(mutated.map(|i| self.word(i).to_owned()));
            if matches!(first, "global" | "nonlocal") {
                names.rebound.extend(self.words(&line.tokens));
            }
            if start < inside {
                continue;
            }
            if matches!(first, "def" | "class" | "async") {
                inside = self.body(at).end;
                continue;
            }
            names.rebound.extend(self.also_set(&line.tokens));
            let (targets, value) = self.targets(&line.tokens);
            for target in targets {
                let values = names.values.entry(target.to_owned()).or_default();
                values.push(value.clone());
            }
        }
        names.star = known_star && !unknown_star;
        names
    }

    fn words(&self, tokens: &Range<usize>) -> impl Iterator<Item = String> {
        let names = tokens.clone().filter(|&i| self.is_name(i));
        names.map(|i| self.word(i).to_owned())
    }

    /// Names that a line may set and [`File::targets`] does not see: `if a: b = ...`, `a = b = ...`, `a = 1; b = ...`,
    /// `a.b, c = ...`, `[a, b] = ...`, `with a as b` and `(a := ...)`. It may name too many.
    fn also_set(&self, line: &Range<usize>) -> Vec<String> {
        let mut equals = Vec::new();
        let mut set = Vec::new();
        let mut i = line.start;
        while i < line.end {
            if self.symbol(i, b'=') {
                equals.push(i);
            }
            i = match self.tokens.get(i).map(|t| &t.kind) {
                Some(Kind::Symbol(b'(' | b'[' | b'{')) => self.after_bracket(i).max(i + 1),
                _ => i + 1,
            };
        }
        for i in line.clone() {
            if self.word(i) == "as" {
                set.extend(self.words(&(i + 1..line.end)));
            } else if self.word(i + 1) == ":=" {
                set.push(self.word(i).to_owned());
            }
        }
        let several = |end| {
            self.targets(line).0.is_empty()
                && (self.symbol(line.start, b'[')
                    || (line.start..end).any(|i| self.symbol(i, b',')))
        };
        let first = if KEYWORDS.contains(&self.word(line.start))
            || equals.first().is_some_and(|&end| several(end))
        {
            Some(line.start)
        } else {
            equals.first().copied()
        };
        if let (Some(first), Some(&last)) = (first, equals.last()) {
            set.extend(self.words(&(first..last)));
        }
        set
    }

    /// The names that a line gives a value, and that value: `a = ...`, `a, b = ...`, `a += ...` or `for a in ...`.
    fn targets(&self, line: &Range<usize>) -> (Vec<&str>, Range<usize>) {
        let first = self.word(line.start);
        let looped = first == "for";
        if !looped && KEYWORDS.contains(&first) {
            return (Vec::new(), 0..0);
        }
        let mut names = Vec::new();
        for i in line.start + usize::from(looped)..line.end {
            match self.tokens.get(i).map(|t| &t.kind) {
                Some(Kind::Name) if looped && self.word(i) == "in" => {
                    return (names, i + 1..line.end);
                }
                Some(Kind::Name) => names.push(self.word(i)),
                // `a(b, c=...)` is a call.
                Some(Kind::Symbol(b'(')) if self.is_name(i.saturating_sub(1)) && i > line.start => {
                    break;
                }
                Some(Kind::Symbol(b',' | b'(' | b')' | b'*')) => {}
                // `a: DataFrame = ...` has its type in the value, which reads nothing.
                Some(Kind::Symbol(b'=' | b':')) if !looped => {
                    return (names, i + 1..line.end);
                }
                // `a += ...` and the like, but no comparison.
                Some(Kind::Compound)
                    if !looped
                        && !matches!(self.word(i), "==" | "!=" | "<=" | ">=" | "->" | ":=") =>
                {
                    return (names, i + 1..line.end);
                }
                _ => break,
            }
        }
        (Vec::new(), 0..0)
    }

    /// Where `name` is a parameter or variable of the function with this body.
    fn local(&self, body: &Range<usize>, name: &str) -> Local {
        // The lines are in the order of the file.
        let before = self.lines.partition_point(|l| l.tokens.end <= body.start);
        let lines = self.lines.iter().enumerate().skip(before);
        let lines = lines.take_while(|(_, l)| l.tokens.start < body.end);
        let mut found = Local::No;
        // The end of a function within this one.
        let mut inside = 0;
        for (at, line) in lines {
            let start = line.tokens.start;
            let first = self.word(start);
            if matches!(first, "global" | "nonlocal")
                && line.tokens.clone().any(|i| self.word(i) == name)
            {
                return Local::No;
            }
            let own = start < body.start;
            if !own && start >= inside && matches!(first, "def" | "class" | "async") {
                inside = self.body(at).end;
            }
            let set = if first == "def" {
                self.arguments(start + 2).iter().any(|a| {
                    (a.tokens.start..a.tokens.end)
                        .find(|&i| self.is_name(i))
                        .is_some_and(|i| self.word(i) == name)
                })
            } else {
                self.targets(&line.tokens).0.contains(&name)
                    || line.tokens.clone().any(|i| {
                        (self.word(i) == "as" && self.word(i + 1) == name)
                            || (self.word(i) == name
                                && !self.after_dot(i)
                                && self.word(i + 1) == ":=")
                    })
            };
            if set {
                found = found.max(if own || start >= inside {
                    Local::Whole
                } else {
                    Local::Part
                });
            }
        }
        // `for a in` and `lambda a:` within a line.
        let part = body.clone().any(|i| {
            let end = match self.word(i) {
                "for" => "in",
                "lambda" => ":",
                _ => return false,
            };
            (i + 1..body.end)
                .take_while(|&j| self.word(j) != end)
                // `lambda a=b:` names `a` only.
                .any(|j| self.word(j) == name && !self.symbol(j - 1, b'='))
        });
        found.max(if part { Local::Part } else { Local::No })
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
            || KEYWORDS.contains(&name)
            || (!method && SESSION.contains(&name))
        {
            return Reads::Nothing;
        }
        let local = if method || names.bodies.contains_key(name) {
            Local::No
        } else {
            self.local(body, name)
        };
        let outside = names.values.contains_key(name) || names.imported.get(name) == Some(&false);
        match local {
            Local::No => self.file_reads(at, body, names, uses, seen),
            // Elsewhere in the body the name stands for the file's variable.
            Local::Part
                if outside && self.file_reads(at, body, names, uses, seen) > Reads::Batch =>
            {
                Reads::Unsure
            }
            Local::Part | Local::Whole => Reads::Nothing,
        }
    }

    /// What the function, variable or import of the file with the name at `at` reads.
    fn file_reads(
        &self,
        at: usize,
        body: &Range<usize>,
        names: &Names,
        uses: &[Use],
        seen: &mut Vec<String>,
    ) -> Reads {
        let name = self.word(at);
        let method = self.after_dot(at);
        let rebound = names.rebound.contains(name);
        let value = names.values.get(name);
        let import = names.imported.get(name);
        let found = match names.bodies.get(name) {
            // One of two values: `except ImportError:` before the `def`, or `load = wrap(load)` after it.
            Some(_) if !method && (rebound || value.is_some() || import.is_some()) => {
                return Reads::Unsure;
            }
            Some(bodies) => bodies,
            None if method => return Reads::Nothing,
            None if PLAIN.contains(&name) && !rebound && value.is_none() && import.is_none() => {
                return Reads::Nothing;
            }
            // A variable of a function around this one: its value comes from the caller.
            None if self
                .around(body, names)
                .any(|outer| self.local(outer, name) != Local::No) =>
            {
                return Reads::Unsure;
            }
            None if rebound => return Reads::Unsure,
            None => match (value, import) {
                (Some(values), None) if !names.changed.contains(name) => values,
                (None, Some(true)) => return Reads::Nothing,
                (None, None) if names.star && !names.changed.contains(name) => {
                    return Reads::Nothing;
                }
                _ => return Reads::Unsure,
            },
        };
        if seen.iter().any(|s| s == name) {
            return Reads::Nothing;
        }
        if seen.len() >= MAX_NAMES {
            return Reads::Unsure;
        }
        seen.push(name.to_owned());
        let decorators = names.decorators.get(name).into_iter().flatten();
        for decorator in decorators {
            if self.reads(decorator, names, uses, seen) > Reads::Batch {
                return Reads::Unsure;
            }
        }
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
