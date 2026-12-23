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
    /// Names that are set on an object, which may be a method of a table afterwards: `DataFrame.a = ...`.
    attached: BTreeSet<String>,
    /// Functions of a class and decorated functions, which may be methods of an object: `a.b()` may call them.
    methods: BTreeSet<String>,
    /// Whether `setattr` with a computed name, `vars(...)` or `__dict__` may do the same to any name.
    patched: bool,
    /// Whether `globals()` or `exec(...)` may give any variable of the file another value.
    computed: bool,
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
        let start = def.tokens.start + usize::from(self.is_async_def(def.tokens.start));
        start + 2..end.tokens.end
    }

    fn is_async_def(&self, at: usize) -> bool {
        self.word(at) == "async" && self.word(at + 1) == "def"
    }

    /// The `(` of the parameters of a function whose name ends before `at`: `def a[T](b)` has types first.
    fn parameters_open(&self, at: usize) -> usize {
        if self.symbol(at, b'[') {
            self.after_bracket(at)
        } else {
            at
        }
    }

    pub(super) fn names(&self) -> Names {
        let mut names = Names::default();
        let mut unknown_star = self.source.contains("%run");
        let mut known_star = false;
        let mut inside = 0;
        let mut in_class = 0;
        for i in 0..self.tokens.len() {
            match self.word(i) {
                "setattr" => match self.set_name(i) {
                    Some(name) => {
                        names.attached.insert(name.to_owned());
                    }
                    None => names.patched = true,
                },
                "__dict__" => names.patched = true,
                "vars" if self.symbol(i + 1, b'(') => names.patched = true,
                "globals" | "exec" if self.symbol(i + 1, b'(') && !self.after_dot(i) => {
                    names.computed = true;
                }
                _ => {}
            }
        }
        for (at, line) in self.lines.iter().enumerate() {
            let start = line.tokens.start;
            let first = self.word(start);
            if let Some(&last) = self.equals(&line.tokens).last() {
                // Also `a.b, c.d = ...` and `a.b: T = ...`.
                let set = (start..last).filter(|&i| {
                    self.after_dot(i) && !b".([".iter().any(|&s| self.symbol(i + 1, s))
                });
                names.attached.extend(set.map(|i| self.word(i).to_owned()));
            }
            if first == "class" {
                in_class = in_class.max(self.body(at).end);
            }
            if first == "def" {
                let name = self.word(start + 1).to_owned();
                let above = self.lines.iter().take(at).rev();
                let decorators = above.take_while(|l| self.symbol(l.tokens.start, b'@'));
                let list = names.decorators.entry(name.clone()).or_default();
                list.extend(decorators.map(|l| l.tokens.clone()));
                if start < in_class || !list.is_empty() {
                    names.methods.insert(name.clone());
                }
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

    /// The `=` of a line that are in no brackets.
    fn equals(&self, line: &Range<usize>) -> Vec<usize> {
        let mut equals = Vec::new();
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
        equals
    }

    /// The name that the `setattr` at `at` sets, when it is a plain text.
    fn set_name(&self, at: usize) -> Option<&str> {
        if !self.symbol(at + 1, b'(') {
            return None;
        }
        let arguments = self.arguments(at + 1);
        let name = &arguments.get(1)?.tokens;
        let token = self.tokens.get(name.start)?;
        let Kind::Text { body, .. } = &token.kind else {
            return None;
        };
        let plain = self
            .source
            .get(token.range.clone())
            .is_some_and(|t| t.starts_with(['"', '\'']));
        (name.len() == 1 && plain).then(|| self.source.get(body.clone()))?
    }

    /// Whether the word at `from` starts a statement as a keyword. `match` and `case` may also be variables.
    fn is_head(&self, from: usize) -> bool {
        let first = self.word(from);
        let variable =
            || self.updates(from + 1) || b"=.,:".iter().any(|&s| self.symbol(from + 1, s));
        KEYWORDS.contains(&first) || (matches!(first, "match" | "case") && !variable())
    }

    /// Whether the token is a `+=` or the like, but no comparison.
    fn updates(&self, at: usize) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|t| t.kind == Kind::Compound)
            && !matches!(self.word(at), "==" | "!=" | "<=" | ">=" | "->" | ":=")
    }

    /// Names that a line may set and [`File::targets`] does not see: `if a: b = ...`, `a = b = ...`, `a = 1; b = ...`,
    /// `a.b, c = ...`, `[a, b] = ...`, `with a as b`, `case a:` and `(a := ...)`. It may name too many.
    fn also_set(&self, line: &Range<usize>) -> Vec<String> {
        if self.word(line.start) == "case" && self.is_head(line.start) {
            return self.words(line).collect();
        }
        let equals = self.equals(line);
        let mut set = Vec::new();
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
        if !looped && self.is_head(line.start) {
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
                Some(Kind::Compound) if !looped && self.updates(i) => {
                    return (names, i + 1..line.end);
                }
                _ => break,
            }
        }
        (Vec::new(), 0..0)
    }

    /// Whether an assignment in the line makes `name` a variable, whatever else it sets: `[a, b] = ...`, `a = b = ...`,
    /// `a, b.c = ...`, `if x: a = ...` or `a = 1; b = ...`. In `a.b = ...` and `a[b] = ...` neither is one.
    fn assigns(&self, line: &Range<usize>, name: &str) -> bool {
        let mut from = line.start;
        // In the head of an `if`, a `for` or the like, up to its `:`.
        let mut head = self.is_head(from);
        // After the `:` of a type, or from a `lambda` on, no more variables follow.
        let mut past = false;
        let mut i = line.start;
        while i < line.end {
            match self.tokens.get(i).map(|t| &t.kind) {
                Some(Kind::Symbol(b'(' | b'[' | b'{')) => {
                    i = self.after_bracket(i).max(i + 1);
                    continue;
                }
                Some(Kind::Name) if self.word(i) == "lambda" => past = true,
                Some(Kind::Symbol(b';')) => {
                    from = i + 1;
                    head = self.is_head(from);
                    past = false;
                }
                Some(Kind::Symbol(b':')) if head => {
                    from = i + 1;
                    head = self.is_head(from);
                }
                Some(Kind::Symbol(b':' | b'=')) if !past => {
                    if self.is_target(&(from..i), name) {
                        return true;
                    }
                    past = self.symbol(i, b':');
                    from = i + 1;
                }
                Some(Kind::Compound)
                    if !past && self.updates(i) && self.is_target(&(from..i), name) =>
                {
                    return true;
                }
                _ => {}
            }
            i += 1;
        }
        false
    }

    /// Whether `name` is one of the variables of this side of a `=`.
    fn is_target(&self, side: &Range<usize>, name: &str) -> bool {
        let mut i = side.start;
        while i < side.end {
            let open = self.symbol(i, b'[') || self.symbol(i, b'(');
            let follows = i > side.start
                && (self.is_name(i - 1) || self.symbol(i - 1, b']') || self.symbol(i - 1, b')'));
            if open && follows {
                i = self.after_bracket(i).max(i + 1);
                continue;
            }
            let part = b".[(".iter().any(|&s| self.symbol(i + 1, s));
            if self.word(i) == name && !self.after_dot(i) && !part {
                return true;
            }
            i += 1;
        }
        false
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
            // `case a:` and `case B(a):` set `a`, but a name there may also be a part of the condition.
            if first == "case"
                && self.is_head(start)
                && line.tokens.clone().any(|i| self.word(i) == name)
            {
                found = found.max(Local::Part);
            }
            // `class A: b = 1` sets no variable of this function.
            let other = first == "class";
            let is_async = self.is_async_def(start);
            let set = if first == "def" || is_async {
                let open = self.parameters_open(start + 2 + usize::from(is_async));
                self.arguments(open).iter().any(|a| {
                    (a.tokens.start..a.tokens.end)
                        .find(|&i| self.is_name(i))
                        .is_some_and(|i| self.word(i) == name)
                })
            } else {
                self.targets(&line.tokens).0.contains(&name)
                    || (!other && self.assigns(&line.tokens, name))
                    || line.tokens.clone().any(|i| {
                        (self.word(i) == "as"
                            && ((self.word(i + 1) == name
                                // `with a as b.c` sets no variable.
                                && !b".[("
                                    .iter()
                                    .any(|&s| self.symbol(i + 2, s)))
                                || ((self.symbol(i + 1, b'(') || self.symbol(i + 1, b'['))
                                    && self.is_target(&(i + 1..self.after_bracket(i + 1)), name))))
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
                // A text on a line of its own describes the function.
                (_, Some(Kind::Text { .. })) if self.alone(i) => Reads::Nothing,
                (_, Some(Kind::Text { body, .. })) => {
                    let text = self.source.get(body.clone()).unwrap_or_default();
                    match sql::reads_stream(text) {
                        // `"SELECT * FROM " + "STREAM" + "(a)"`. Elsewhere the bare word is no SQL.
                        _ if text.eq_ignore_ascii_case("STREAM") && self.is_joined(i) => {
                            Reads::Unsure
                        }
                        Some(true) => Reads::Stream,
                        Some(false) => Reads::Nothing,
                        None => Reads::Unsure,
                    }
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

    /// Whether the text at `at` is one part of a longer one.
    fn is_joined(&self, at: usize) -> bool {
        [at.checked_sub(1), Some(at + 1)]
            .into_iter()
            .flatten()
            .filter_map(|i| self.tokens.get(i))
            .any(|t| matches!(t.kind, Kind::Text { .. } | Kind::Symbol(b'+')))
    }

    /// Whether the token is a line of its own.
    fn alone(&self, at: usize) -> bool {
        let line = self.lines.partition_point(|l| l.tokens.end <= at);
        self.lines
            .get(line)
            .is_some_and(|l| l.tokens == (at..at + 1))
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
        if method {
            // A method of the object before the dot, whose own name is looked up. A function of the file with this
            // name is another one, unless it is in a class or the file may set it on an object.
            return if names.patched || names.attached.contains(name) {
                Reads::Unsure
            } else if names.methods.contains(name) {
                match self.file_reads(at, body, names, uses, seen) {
                    Reads::Stream => Reads::Unsure,
                    found => found,
                }
            } else {
                Reads::Nothing
            };
        }
        // The type and the value of a parameter, as in `def a(b=b):`, are looked up outside the function.
        let head = body.start.checked_sub(2);
        let open = self.parameters_open(body.start);
        let signature = head.is_some_and(|i| self.word(i) == "def")
            && at < self.after_bracket(open)
            && !self
                .arguments(open)
                .iter()
                .any(|a| a.tokens.clone().find(|&i| self.is_name(i)) == Some(at));
        let local = if signature {
            Local::No
        } else {
            self.local(body, name)
        };
        let outside = names.values.contains_key(name)
            || names.bodies.contains_key(name)
            || names.imported.get(name) == Some(&false);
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
        let rebound = names.rebound.contains(name);
        let value = names.values.get(name);
        let import = names.imported.get(name);
        let found = match names.bodies.get(name) {
            // One of two values: `except ImportError:` before the `def`, or `load = wrap(load)` after it.
            Some(_) if rebound || value.is_some() || import.is_some() => return Reads::Unsure,
            // A variable of a function around this one: its value comes from the caller.
            _ if self
                .around(body, names)
                .any(|outer| self.local(outer, name) != Local::No) =>
            {
                return Reads::Unsure;
            }
            None if PLAIN.contains(&name) && !rebound && value.is_none() && import.is_none() => {
                return Reads::Nothing;
            }
            _ if names.computed && import != Some(&true) => return Reads::Unsure,
            Some(bodies) => bodies,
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
