// SPDX-License-Identifier: Apache-2.0
//! Databricks pipeline Python to `pyspark.pipelines` of open Spark 4.3.
//!
//! The target is `pyspark/pipelines/api.py` of Spark 4.3.0. Nothing is run or imported: the file is read as
//! tokens. A call or argument that would change rows or access and has no equal stays in the text, so Python
//! refuses it when the pipeline starts.

use std::{collections::BTreeMap, ops::Range};

use crate::{
    Check, Converted,
    edit::Edits,
    properties::property,
    py_lex::{Kind, Line, Token, lex},
    report::{Notes, Outcome},
    sql,
};

const MODULE: &str = "from pyspark import pipelines as";
const COMPUTED: &str = "left as written: the value is computed, and no code is run to find it. Compare it with the table in the guide by hand";

/// The parameters of `apply_changes` in order. After the fourth, Spark's order is another.
const CDC_ORDER: [&str; 20] = [
    "target",
    "source",
    "keys",
    "sequence_by",
    "system_sequence_by",
    "ignore_null_updates",
    "ignore_null_updates_column_list",
    "ignore_null_updates_except_column_list",
    "columns_to_update",
    "apply_as_deletes",
    "apply_as_truncates",
    "column_list",
    "except_column_list",
    "stored_as_scd_type",
    "track_history_column_list",
    "track_history_except_column_list",
    "name",
    "once",
    "depends_on",
    "spark_conf",
];

/// What a name of the pipelines module is.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Api {
    Table,
    MaterializedView,
    View,
    StreamingTable,
    Append,
    Sink,
    Cdc,
    /// An expectation: whether it takes a dictionary, and what it does with a failing row.
    Expect {
        all: bool,
        action: Option<&'static str>,
    },
    Read {
        stream: bool,
    },
    /// Known, with no equal: what to do.
    Refused(&'static str),
    Unknown,
}

impl Api {
    fn of(name: &str) -> Self {
        let expect = |all, action| Self::Expect { all, action };
        match name {
            "table" => Self::Table,
            "materialized_view" => Self::MaterializedView,
            "view" | "temporary_view" => Self::View,
            "create_streaming_table" | "create_streaming_live_table" | "create_target_table" => {
                Self::StreamingTable
            }
            "append_flow" => Self::Append,
            "create_sink" => Self::Sink,
            "apply_changes" | "create_auto_cdc_flow" => Self::Cdc,
            "expect" => expect(false, None),
            "expect_or_drop" => expect(false, Some("drop the row")),
            "expect_or_fail" => expect(false, Some("fail the update")),
            "expect_all" => expect(true, None),
            "expect_all_or_drop" => expect(true, Some("drop the row")),
            "expect_all_or_fail" => expect(true, Some("fail the update")),
            "read" => Self::Read { stream: false },
            "read_stream" => Self::Read { stream: true },
            "apply_changes_from_snapshot" | "create_auto_cdc_from_snapshot_flow" => Self::Refused(
                "left as written: changes cannot be worked out from snapshots. Read a change feed of the source, or rebuild the table as a materialized view",
            ),
            "foreach_batch_sink" | "foreach_sink" => Self::Refused(
                "left as written: a pipeline cannot call your code for each batch. Write to a table or a sink format, and run the code as a job after it",
            ),
            "on_event_hook" => Self::Refused(
                "left as written: a pipeline does not call your code on its events. Use an alert on the pipeline's runs",
            ),
            "create_auto_router" | "merge_flow" | "replace_flow" | "update_flow"
            | "create_table" => Self::Refused(
                "left as written: only append and `create_auto_cdc_flow` flows have an equal",
            ),
            _ => Self::Unknown,
        }
    }

    /// Its name in `pyspark.pipelines`. A `dlt.table` that does not read a stream is a materialized view.
    fn new_name(self, old: &str, streams: bool) -> &str {
        match self {
            Self::Table if !streams => "materialized_view",
            Self::View => "temporary_view",
            Self::StreamingTable => "create_streaming_table",
            Self::Cdc => "create_auto_cdc_flow",
            _ => old,
        }
    }
}

/// What code reads. Of several reads the greatest counts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reads {
    Nothing,
    Batch,
    /// A function that is defined more than once, with different reads.
    Unsure,
    Stream,
}

/// The bodies of the file's functions. A name may be defined more than once.
type Bodies = BTreeMap<String, Vec<Range<usize>>>;

/// How the file names the module.
#[derive(Default)]
struct Imports {
    /// Module names: the old one, and the new one.
    modules: BTreeMap<String, String>,
    /// Functions imported by name: the local name, and the module's.
    functions: BTreeMap<String, String>,
    /// The module name to write for `functions`.
    module: String,
    /// The tokens of the import lines, which hold no references.
    lines: Vec<Range<usize>>,
    /// Whether the file uses the older `dlt` module, where a batch table is also a `table`.
    old: bool,
}

/// A use of the module: `dlt.name`, or a function imported from it.
struct Use {
    /// Its first and last token.
    tokens: Range<usize>,
    name: String,
    api: Api,
    decorator: bool,
}

/// An argument of a call.
struct Argument {
    tokens: Range<usize>,
    /// Its keyword; empty for a positional one.
    name: String,
    value: Range<usize>,
}

/// A decorated function: a dataset, a view or a flow.
struct Function {
    /// The tokens of its decorators.
    decorators: Range<usize>,
    /// The dataset's name, when it is written out.
    dataset: Option<String>,
    reads: Reads,
    view: bool,
}

struct File<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    lines: Vec<Line>,
    edits: Edits,
    notes: Notes<'a>,
    checks: Vec<Check>,
}

/// Converts one `.py` file.
pub(crate) fn convert(file: &str, source: &str) -> Converted {
    let mut notes = Notes::new(file);
    let (tokens, lines) = match lex(source) {
        Ok(read) => read,
        Err(line) => {
            notes.add(
                line,
                "the rest of the file",
                Outcome::NotRecognised,
                "a string or bracket opens here and does not close; the whole file is left as it was",
            );
            return Converted::unchanged(source, notes);
        }
    };
    let mut file = File {
        source,
        tokens,
        lines,
        edits: Edits::default(),
        notes,
        checks: Vec::new(),
    };
    file.convert();
    Converted {
        text: file.edits.apply(source),
        entries: file.notes.finish(),
        checks: file.checks,
    }
}

impl File<'_> {
    fn word(&self, at: usize) -> &str {
        self.tokens
            .get(at)
            .and_then(|t| self.source.get(t.range.clone()))
            .unwrap_or_default()
    }

    fn is_name(&self, at: usize) -> bool {
        self.tokens.get(at).is_some_and(|t| t.kind == Kind::Name)
    }

    fn symbol(&self, at: usize, symbol: u8) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|t| t.kind == Kind::Symbol(symbol))
    }

    fn after_dot(&self, at: usize) -> bool {
        at.checked_sub(1).is_some_and(|i| self.symbol(i, b'.'))
    }

    /// The source range of some tokens.
    fn range(&self, tokens: &Range<usize>) -> Range<usize> {
        let start = self
            .tokens
            .get(tokens.start)
            .map_or(self.source.len(), |t| t.range.start);
        let end = tokens
            .end
            .checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .map_or(start, |t| t.range.end);
        start..end.max(start)
    }

    fn text(&self, tokens: &Range<usize>) -> &str {
        self.source.get(self.range(tokens)).unwrap_or_default()
    }

    fn note(&mut self, tokens: &Range<usize>, outcome: Outcome, note: &str) {
        let line = self.tokens.get(tokens.start).map_or(1, |t| t.line);
        let construct = sql::shorten(self.text(tokens));
        self.notes.add(line, construct, outcome, note);
    }

    /// The token after the bracket that closes the one at `open`.
    fn after_bracket(&self, open: usize) -> usize {
        let mut depth = 0;
        for (i, token) in self.tokens.iter().enumerate().skip(open) {
            match token.kind {
                Kind::Symbol(b'(' | b'[' | b'{') => depth += 1,
                Kind::Symbol(b')' | b']' | b'}') => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
        self.tokens.len()
    }

    /// The items between the bracket at `open` and its end.
    fn items(&self, open: usize) -> Vec<Range<usize>> {
        let close = self.after_bracket(open).saturating_sub(1);
        let mut items = Vec::new();
        let (mut start, mut at) = (open + 1, open + 1);
        while at < close {
            match self.tokens.get(at).map(|t| &t.kind) {
                Some(Kind::Symbol(b'(' | b'[' | b'{')) => at = self.after_bracket(at),
                Some(Kind::Symbol(b',')) => {
                    items.push(start..at);
                    at += 1;
                    start = at;
                }
                _ => at += 1,
            }
        }
        if start < close {
            items.push(start..close);
        }
        items
    }

    /// The arguments of the call whose bracket is at `open`.
    fn arguments(&self, open: usize) -> Vec<Argument> {
        self.items(open)
            .into_iter()
            .map(|tokens| {
                let named = self.is_name(tokens.start) && self.symbol(tokens.start + 1, b'=');
                Argument {
                    name: if named {
                        self.word(tokens.start).to_owned()
                    } else {
                        String::new()
                    },
                    value: tokens.start + if named { 2 } else { 0 }..tokens.end,
                    tokens,
                }
            })
            .collect()
    }

    /// The text of a string that is written out: no f-string, no bytes, no escapes.
    fn literal(&self, tokens: &Range<usize>) -> Option<String> {
        let mut all = String::new();
        let mut tokens = tokens.clone();
        while tokens.len() > 2
            && self.symbol(tokens.start, b'(')
            && self.after_bracket(tokens.start) == tokens.end
        {
            tokens = tokens.start + 1..tokens.end - 1;
        }
        for token in self.tokens.get(tokens.clone())? {
            let Kind::Text { prefix, body } = &token.kind else {
                return None;
            };
            let body = self.source.get(body.clone())?;
            if prefix.contains(['f', 'b', 't']) || (body.contains('\\') && !prefix.contains('r')) {
                return None;
            }
            all.push_str(body);
        }
        (!tokens.is_empty()).then_some(all)
    }

    /// The pairs of a dictionary written as `{...}`, in place or in a constant assigned once at the top level.
    fn dictionary(&self, value: &Range<usize>) -> Option<Vec<(Range<usize>, Range<usize>)>> {
        let open = if value.len() == 1 && self.is_name(value.start) {
            self.constant(self.word(value.start))?
        } else {
            value.start
        };
        if !self.symbol(open, b'{')
            || (open == value.start && self.after_bracket(open) != value.end)
        {
            return None;
        }
        self.items(open)
            .into_iter()
            .map(|item| {
                let mut at = item.start;
                while at < item.end && !self.symbol(at, b':') {
                    let bracket = matches!(
                        self.tokens.get(at).map(|t| &t.kind),
                        Some(Kind::Symbol(b'(' | b'[' | b'{'))
                    );
                    at = if bracket {
                        self.after_bracket(at)
                    } else {
                        at + 1
                    };
                }
                (at < item.end).then_some((item.start..at, at + 1..item.end))
            })
            .collect()
    }

    /// Where the value of a constant starts. `None` when anything may change it.
    fn constant(&self, name: &str) -> Option<usize> {
        let mut value = None;
        for (i, _) in self.tokens.iter().enumerate() {
            if !self.is_name(i) || self.word(i) != name || self.after_dot(i) {
                continue;
            }
            let line = self.lines.iter().find(|l| l.tokens.contains(&i))?;
            let assigned = i == line.tokens.start && self.symbol(i + 1, b'=');
            if assigned && line.indent == 0 && value.is_none() {
                let whole = self.after_bracket(i + 2) == line.tokens.end;
                value = Some(whole.then_some(i + 2)?);
            } else if assigned
                || i == line.tokens.start
                || self.symbol(i + 1, b'[')
                || self.symbol(i + 1, b'.')
            {
                return None;
            }
        }
        value
    }

    fn convert(&mut self) {
        let imports = self.imports();
        let uses = self.uses(&imports);
        let functions = self.functions(&uses);
        for used in &uses {
            self.convert_use(used, &imports, &functions);
        }
        self.strings(&uses);
        self.databricks_only();
    }

    /// Reads and rewrites the imports of the pipelines module.
    fn imports(&mut self) -> Imports {
        let mut imports = Imports::default();
        let taken = (0..self.tokens.len())
            .any(|i| self.is_name(i) && self.word(i) == "dp" && !self.after_dot(i));
        imports.module = if taken { "dlt" } else { "dp" }.to_owned();
        for line in self.lines.clone() {
            let words: Vec<&str> = line.tokens.clone().map(|i| self.word(i)).collect();
            let import = match words.as_slice() {
                ["import", "dlt"] => Some(("dlt".to_owned(), imports.module.clone())),
                ["import", "dlt", "as", name] => Some(((*name).to_owned(), (*name).to_owned())),
                ["import", rest @ ..] if rest.contains(&"dlt") => {
                    imports.modules.insert("dlt".to_owned(), "dlt".to_owned());
                    self.note(
                        &line.tokens,
                        Outcome::NotTranslated,
                        "left as written: give `import dlt` a line of its own and convert again",
                    );
                    imports.old = true;
                    None
                }
                ["from", "dlt", "import", "*"] => {
                    self.note(
                        &line.tokens,
                        Outcome::NotTranslated,
                        "left as written: import the names that are used, or the module, and convert again",
                    );
                    None
                }
                ["from", "dlt", "import", names @ ..] => {
                    let names: Vec<&str> = names
                        .iter()
                        .copied()
                        .filter(|w| !matches!(*w, "(" | ")"))
                        .collect();
                    for name in names.split(|w| *w == ",") {
                        if let [name] | [name, "as", _] = name {
                            let local = name_of(name, names.as_slice());
                            imports.functions.insert(local, (*name).to_owned());
                        }
                    }
                    let range = self.range(&line.tokens);
                    let with = format!("{MODULE} {}", imports.module);
                    self.edits.replace(range, with);
                    self.note(&line.tokens, Outcome::Translated, "");
                    imports.old = true;
                    imports.lines.push(line.tokens.clone());
                    None
                }
                ["from", "pyspark", "import", "pipelines", "as", name]
                | ["import", "pyspark", ".", "pipelines", "as", name] => {
                    imports
                        .modules
                        .insert((*name).to_owned(), (*name).to_owned());
                    None
                }
                ["from", "pyspark", "import", "pipelines"] => {
                    imports
                        .modules
                        .insert("pipelines".to_owned(), "pipelines".to_owned());
                    None
                }
                _ => None,
            };
            if let Some((old, new)) = import {
                let range = self.range(&line.tokens);
                self.edits.replace(range, format!("{MODULE} {new}"));
                self.note(&line.tokens, Outcome::Translated, "");
                imports.modules.insert(old, new);
                imports.old = true;
                imports.lines.push(line.tokens.clone());
            }
        }
        imports
    }

    /// Every use of the module.
    fn uses(&self, imports: &Imports) -> Vec<Use> {
        let mut uses = Vec::new();
        for i in 0..self.tokens.len() {
            if !self.is_name(i) || self.after_dot(i) || imports.lines.iter().any(|l| l.contains(&i))
            {
                continue;
            }
            let word = self.word(i);
            let decorator = i > 0
                && self.symbol(i - 1, b'@')
                && self.lines.iter().any(|l| l.tokens.start == i - 1);
            let (name, end) = if imports.modules.contains_key(word) && self.symbol(i + 1, b'.') {
                (self.word(i + 2).to_owned(), i + 3)
            } else if let Some(name) = imports.functions.get(word)
                && (decorator || self.symbol(i + 1, b'('))
            {
                (name.clone(), i + 1)
            } else {
                continue;
            };
            uses.push(Use {
                api: Api::of(&name),
                tokens: i..end,
                name,
                decorator,
            });
        }
        uses
    }

    /// The decorated functions that define a dataset or a flow.
    fn functions(&self, uses: &[Use]) -> Vec<Function> {
        let bodies = self.bodies();
        let mut functions = Vec::new();
        let mut at = 0;
        while let Some(line) = self.lines.get(at) {
            if !self.symbol(line.tokens.start, b'@') {
                at += 1;
                continue;
            }
            let from = line.tokens.start;
            while self
                .lines
                .get(at)
                .is_some_and(|l| self.symbol(l.tokens.start, b'@'))
            {
                at += 1;
            }
            let Some(def) = self.lines.get(at) else { break };
            let decorators = from..def.tokens.start;
            let Some(used) = uses.iter().find(|u| {
                u.decorator
                    && decorators.contains(&u.tokens.start)
                    && matches!(
                        u.api,
                        Api::Table | Api::MaterializedView | Api::View | Api::Append
                    )
            }) else {
                continue;
            };
            let own = def
                .tokens
                .clone()
                .find(|&i| self.word(i) == "def")
                .map(|i| self.word(i + 1).to_owned())
                .unwrap_or_default();
            let dataset = if self.symbol(used.tokens.end, b'(') {
                self.dataset(used.api, &self.arguments(used.tokens.end), Some(own))
            } else {
                Some(own)
            };
            let body = self.body(at);
            functions.push(Function {
                decorators,
                dataset,
                reads: self.reads(&body, &bodies, uses, &mut Vec::new()),
                view: used.api == Api::View,
            });
        }
        functions
    }

    /// The name of the dataset that a call defines; `own` when it names none. `None` when the name is computed.
    fn dataset(&self, api: Api, arguments: &[Argument], own: Option<String>) -> Option<String> {
        if let Some(argument) = arguments.iter().find(|a| a.name == "name") {
            return self.literal(&argument.value);
        }
        match arguments.first().filter(|a| a.name.is_empty()) {
            // The first argument of an append flow is its target, and the flow's name is no dataset.
            Some(first) if api != Api::Append => self.literal(&first.value),
            _ => own,
        }
    }

    /// The tokens of the body of the `def` at line `at`.
    fn body(&self, at: usize) -> Range<usize> {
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

    /// The bodies of the functions of the file, by name.
    fn bodies(&self) -> Bodies {
        let mut bodies = Bodies::new();
        for (at, line) in self.lines.iter().enumerate() {
            if self.word(line.tokens.start) == "def" {
                bodies
                    .entry(self.word(line.tokens.start + 1).to_owned())
                    .or_default()
                    .push(self.body(at));
            }
        }
        bodies
    }

    /// What code reads, in itself or in the file's functions it calls.
    fn reads<'b>(
        &self,
        body: &Range<usize>,
        bodies: &'b Bodies,
        uses: &[Use],
        seen: &mut Vec<&'b str>,
    ) -> Reads {
        let mut found = Reads::Nothing;
        for i in body.clone() {
            // A read of the module may have been imported under any name.
            let used = uses.iter().find(|u| u.tokens.start == i).map(|u| u.api);
            let here = match (used, self.tokens.get(i).map(|t| &t.kind)) {
                (Some(Api::Read { stream: true }), _) => Reads::Stream,
                (Some(Api::Read { stream: false }), _) => Reads::Batch,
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
                    name => match bodies.get_key_value(name) {
                        Some((name, inner))
                            if self.symbol(i + 1, b'(') && !seen.contains(&name.as_str()) =>
                        {
                            seen.push(name);
                            let mut each: Vec<_> = inner
                                .iter()
                                .map(|body| self.reads(body, bodies, uses, seen))
                                .collect();
                            each.dedup();
                            match each.as_slice() {
                                [one] => *one,
                                _ => Reads::Unsure,
                            }
                        }
                        _ => Reads::Nothing,
                    },
                },
                _ => Reads::Nothing,
            };
            found = found.max(here);
        }
        found
    }

    fn convert_use(&mut self, used: &Use, imports: &Imports, functions: &[Function]) {
        let function = functions
            .iter()
            .find(|f| f.decorators.contains(&used.tokens.start));
        let call = self
            .symbol(used.tokens.end, b'(')
            .then_some(used.tokens.end);
        let whole =
            used.tokens.start..call.map_or(used.tokens.end, |open| self.after_bracket(open));
        if let Api::Read { stream } = used.api {
            return self.read(used, call, stream);
        }
        // A batch table of the older module has another name; in the newer one `table` already means a stream.
        let reads = function.map_or(Reads::Unsure, |f| f.reads);
        if imports.old
            && matches!(used.api, Api::Table)
            && matches!(reads, Reads::Nothing | Reads::Unsure)
        {
            // Nothing refuses a stream that is read as a batch, so a wrong guess would give other data. The import of
            // `dlt` is gone, so this name stops the file, also when it was imported under another one.
            self.edits
                .replace(self.range(&used.tokens), "dlt.table".to_owned());
            return self.note(
                &whole,
                Outcome::NotRecognised,
                "left as `dlt.table`, which does not run: what the function reads was not found. Write `table` when it reads a stream and `materialized_view` when it does not, and check the arguments",
            );
        }
        let streams = !imports.old || reads == Reads::Stream;
        let name = used.api.new_name(&used.name, streams).to_owned();
        let module = imports
            .modules
            .get(self.word(used.tokens.start))
            .unwrap_or(&imports.module);
        let new = format!("{module}.{name}");
        let range = self.range(&used.tokens);
        if self.source.get(range.clone()) != Some(new.as_str()) {
            self.edits.replace(range, new);
        }
        match used.api {
            Api::Refused(note) => return self.note(&whole, Outcome::NotTranslated, note),
            Api::Unknown => {
                return self.note(
                    &whole,
                    Outcome::NotRecognised,
                    "left as written: this name of the pipelines module is not known here",
                );
            }
            Api::Expect { all, action } => {
                return self.expectation(&whole, call, all, action, function);
            }
            _ if call.is_none() && !used.decorator => {
                return self.note(
                    &whole,
                    Outcome::NotRecognised,
                    "used as a value, not called: check its arguments by hand",
                );
            }
            _ => self.note(&whole, Outcome::Translated, ""),
        }
        if let Some(open) = call {
            self.parameters(used.api, open);
        }
    }

    /// `dlt.read("t")` and `dlt.read_stream("t")` are plain Spark reads.
    fn read(&mut self, used: &Use, call: Option<usize>, stream: bool) {
        let new = if stream {
            "spark.readStream.table"
        } else {
            "spark.read.table"
        };
        let range = self.range(&used.tokens);
        self.edits.replace(range, new);
        let end = call.map_or(used.tokens.end, |open| self.after_bracket(open));
        self.note(&(used.tokens.start..end), Outcome::Translated, "");
        let first = call.and_then(|open| self.arguments(open).into_iter().next());
        if let Some(argument) = first.filter(|a| !a.name.is_empty()) {
            let start = self.range(&argument.tokens).start;
            self.edits.delete(start..self.range(&argument.value).start);
        }
    }

    /// An expectation decorator.
    fn expectation(
        &mut self,
        whole: &Range<usize>,
        call: Option<usize>,
        all: bool,
        action: Option<&str>,
        function: Option<&Function>,
    ) {
        if let Some(action) = action {
            return self.note(whole, Outcome::NotTranslated, &sql::hard_check_note(action));
        }
        if function.is_some_and(|f| f.view) {
            return self.note(whole, Outcome::NotTranslated, sql::VIEW_CHECK_NOTE);
        }
        let arguments = call.map(|open| self.arguments(open)).unwrap_or_default();
        let conditions = if all {
            arguments.first().and_then(|a| self.conditions(&a.value))
        } else if let [name, condition] = arguments.as_slice() {
            self.literal(&name.value)
                .zip(self.literal(&condition.value))
                .map(|pair| vec![pair])
        } else {
            None
        };
        let dataset = function.and_then(|f| f.dataset.clone());
        let (Some(conditions), Some(dataset)) = (conditions, dataset) else {
            return self.note(whole, Outcome::NotTranslated, COMPUTED);
        };
        self.note(whole, Outcome::Different, sql::WARN_NOTE);
        self.add_checks(&dataset, conditions);
        // The decorator goes with its `@`, and its whole line when nothing else is on it.
        let mut range = self.range(&(whole.start - 1..whole.end));
        let before = self.source.get(..range.start).unwrap_or_default();
        let after = self.source.get(range.end..).unwrap_or_default();
        let line = after.find('\n').map_or(after.len(), |i| i + 1);
        let rest = after.get(..line).unwrap_or_default();
        if rest.trim().is_empty() {
            range.start = before.rfind('\n').map_or(0, |i| i + 1);
            range.end += line;
        } else {
            range.end += rest.len() - rest.trim_start().len();
        }
        self.edits.delete(range);
    }

    /// The names and conditions of an `expect_all` dictionary.
    fn conditions(&self, value: &Range<usize>) -> Option<Vec<(String, String)>> {
        self.dictionary(value)?
            .iter()
            .map(|(name, condition)| self.literal(name).zip(self.literal(condition)))
            .collect()
    }

    fn add_checks(&mut self, dataset: &str, conditions: Vec<(String, String)>) {
        self.checks
            .extend(conditions.into_iter().map(|(name, expr)| Check {
                dataset: dataset.to_owned(),
                name,
                expr,
            }));
    }

    /// The arguments of a dataset, flow or sink.
    fn parameters(&mut self, api: Api, open: usize) {
        let arguments = self.arguments(open);
        let dataset = self.dataset(api, &arguments, None);
        let mut gone = Vec::new();
        for (index, argument) in arguments.iter().enumerate() {
            let mut name = argument.name.clone();
            let mut named = false;
            if name.is_empty() {
                let order: &[&str] = match api {
                    Api::Cdc => &CDC_ORDER,
                    Api::Append => &["target", "name"],
                    Api::StreamingTable | Api::Sink => &["name", "format", "options"],
                    // Spark's first parameter is the function, so a name has to be named.
                    Api::Table | Api::MaterializedView | Api::View
                        if self.literal(&argument.value).is_some() =>
                    {
                        &["name"]
                    }
                    _ => &[],
                };
                let Some(expected) = order
                    .get(index)
                    .filter(|_| !self.symbol(argument.tokens.start, b'*'))
                else {
                    self.note(&argument.tokens, Outcome::NotRecognised, COMPUTED);
                    continue;
                };
                name = (*expected).to_owned();
                named = !matches!(api, Api::StreamingTable | Api::Sink);
            }
            if self.parameter(api, &name, argument, dataset.as_deref()) {
                gone.push(index);
            } else if named {
                let start = self.range(&argument.tokens).start;
                self.edits.insert(start, format!("{name}="));
            }
        }
        let ranges: Vec<_> = arguments.iter().map(|a| self.range(&a.tokens)).collect();
        for &index in &gone {
            self.edits.delete_item(&ranges, index, &gone);
        }
    }

    /// Handles one argument. True when it must go.
    fn parameter(
        &mut self,
        api: Api,
        name: &str,
        argument: &Argument,
        dataset: Option<&str>,
    ) -> bool {
        let refused = |file: &mut Self, note: &str| {
            file.note(&argument.tokens, Outcome::NotTranslated, note);
            false
        };
        let removed = |file: &mut Self, note: &str| {
            file.note(&argument.tokens, Outcome::Different, note);
            true
        };
        let off = matches!(self.text(&argument.value), "False" | "None");
        let extra = matches!(
            name,
            "path"
                | "cluster_by_auto"
                | "refresh_policy"
                | "private"
                | "temporary"
                | "row_filter"
                | "replace_using"
                | "override_schema"
                | "once"
                | "depends_on"
                | "import_checkpoint"
                | "system_sequence_by"
                | "ignore_null_updates"
                | "ignore_null_updates_column_list"
                | "ignore_null_updates_except_column_list"
                | "columns_to_update"
                | "apply_as_truncates"
                | "expect_all"
                | "expect_all_or_drop"
                | "expect_all_or_fail"
        ) || (name == "sequence_by" && api != Api::Cdc);
        if extra && off {
            // It says what is already so.
            self.note(&argument.tokens, Outcome::Translated, "");
            return true;
        }
        match name {
            "path" => removed(self, "removed: the catalog decides where a table is stored"),
            "cluster_by_auto" => removed(
                self,
                "removed: name the columns to cluster by, if queries need it",
            ),
            "refresh_policy" => removed(
                self,
                "removed: the engine chooses between an incremental and a full refresh",
            ),
            "private" | "temporary" => refused(self, sql::PRIVATE_NOTE),
            "comment" if api == Api::Append => removed(self, "removed: a flow has no comment"),
            "row_filter" => refused(
                self,
                "left as written: a row filter cannot be declared in a pipeline file. Set it on the table in the catalog before anyone reads the table, then remove the argument",
            ),
            "schema" if self.masked(&argument.value) => refused(
                self,
                "left as written: a column mask cannot be declared in a pipeline file. Set it on the table in the catalog before anyone reads the table, then remove it from the schema",
            ),
            "once" => refused(
                self,
                "left as written: a flow that runs once has no equal. Load the old data in a separate job",
            ),
            "depends_on" => refused(
                self,
                "left as written: flows run in the order their tables depend on each other, and no other order can be asked for",
            ),
            "stored_as_scd_type"
                if self
                    .literal(&argument.value)
                    .as_deref()
                    .unwrap_or(self.text(&argument.value))
                    == "2" =>
            {
                refused(self, sql::HISTORY_NOTE)
            }
            "expect_all" if api == Api::StreamingTable => {
                let Some((conditions, dataset)) = self.conditions(&argument.value).zip(dataset)
                else {
                    return refused(self, COMPUTED);
                };
                self.add_checks(dataset, conditions);
                removed(self, sql::WARN_NOTE)
            }
            "expect_all_or_drop" => refused(self, &sql::hard_check_note("drop the row")),
            "expect_all_or_fail" => refused(self, &sql::hard_check_note("fail the update")),
            _ if extra => refused(
                self,
                "left as written: this argument has no equal, and the rows would differ without it",
            ),
            "table_properties" => {
                self.table_properties(argument);
                false
            }
            _ if known(api, name) => false,
            _ => {
                self.note(
                    &argument.tokens,
                    Outcome::NotRecognised,
                    "left as written: this argument is not known here",
                );
                false
            }
        }
    }

    /// Whether a schema has a column mask.
    fn masked(&self, schema: &Range<usize>) -> bool {
        self.literal(schema).map_or_else(
            || self.text(schema).to_uppercase().contains(" MASK "),
            |columns| sql::has_mask(&columns),
        )
    }

    fn table_properties(&mut self, argument: &Argument) {
        let in_place = self.symbol(argument.value.start, b'{');
        let pairs = self.dictionary(&argument.value).filter(|_| in_place);
        let Some(pairs) = pairs else {
            return self.note(&argument.tokens, Outcome::NotRecognised, COMPUTED);
        };
        let mut gone = Vec::new();
        for (index, (key, value)) in pairs.iter().enumerate() {
            let item = key.start..value.end;
            let Some(key) = self.literal(key) else {
                self.note(&item, Outcome::NotRecognised, COMPUTED);
                continue;
            };
            let rule = property(&key);
            self.note(&item, rule.outcome, rule.note);
            if !rule.keep {
                gone.push(index);
            }
        }
        let ranges: Vec<_> = pairs
            .iter()
            .map(|(key, value)| self.range(&(key.start..value.end)))
            .collect();
        for &index in &gone {
            self.edits.delete_item(&ranges, index, &gone);
        }
    }

    /// Table names in strings: `LIVE.` goes, and a name with a catalog is reported.
    fn strings(&mut self, uses: &[Use]) {
        // The source and target of change flows and the target of append flows are table names too.
        let mut names = Vec::new();
        for used in uses {
            if matches!(used.api, Api::Cdc | Api::Append) && self.symbol(used.tokens.end, b'(') {
                for (index, argument) in self.arguments(used.tokens.end).iter().enumerate() {
                    if matches!(argument.name.as_str(), "source" | "target")
                        || (argument.name.is_empty() && index < 2)
                    {
                        names.push(argument.value.start);
                    }
                }
            }
        }
        for i in 0..self.tokens.len() {
            let Some(Token {
                kind: Kind::Text { prefix, body },
                ..
            }) = self.tokens.get(i)
            else {
                continue;
            };
            let (body, formatted) = (body.clone(), prefix.contains('f'));
            let text = self.source.get(body.clone()).unwrap_or_default().to_owned();
            // `f("...")` or `f(name="...")`.
            let open = if i > 2 && self.symbol(i - 1, b'=') {
                i - 3
            } else {
                i.saturating_sub(1)
            };
            let called = if self.symbol(open, b'(') && open > 0 {
                self.word(open - 1)
            } else {
                ""
            };
            let table = names.contains(&i) || matches!(called, "table" | "read" | "read_stream");
            if table || called == "sql" {
                // A table's name alone, or a query.
                let live = if table {
                    let prefixed = text
                        .get(..5)
                        .is_some_and(|p| p.eq_ignore_ascii_case("live."));
                    sql::WithoutLive {
                        text: text.get(5..).filter(|_| prefixed).map(str::to_owned),
                        unsure: false,
                    }
                } else {
                    sql::without_live(&text)
                };
                let changed = live.text.is_some();
                if let Some(new) = live.text {
                    self.edits.replace(body, new);
                    self.note(&(i..i + 1), Outcome::Translated, "");
                }
                if live.unsure {
                    self.note(&(i..i + 1), Outcome::NotRecognised, sql::LIVE_NOTE);
                } else if !changed && table && !formatted && text.matches('.').count() == 2 {
                    self.note(
                        &(i..i + 1),
                        Outcome::Different,
                        "left as written: a table outside the pipeline. A catalog of this name must exist in the workspace",
                    );
                }
            } else if text.contains("LIVE.") {
                self.note(&(i..i + 1), Outcome::NotRecognised, sql::LIVE_NOTE);
            } else if called == "format" && text == "cloudFiles" {
                self.note(
                    &(open - 1..i + 2),
                    Outcome::NotTranslated,
                    sql::AUTO_LOADER_NOTE,
                );
            }
        }
    }

    /// Notebook commands and `dbutils`.
    fn databricks_only(&mut self) {
        for i in 0..self.tokens.len() {
            if self.is_name(i) && self.word(i) == "dbutils" && !self.after_dot(i) {
                let mut end = i + 1;
                while self.symbol(end, b'.') {
                    end += 2;
                }
                self.note(
                    &(i..end),
                    Outcome::NotTranslated,
                    "left as written: `dbutils` does not exist outside a notebook. Take values from the pipeline's `configuration` with `spark.conf.get`",
                );
            }
        }
        let strings: Vec<Range<usize>> = self
            .tokens
            .iter()
            .filter(|t| matches!(t.kind, Kind::Text { .. }))
            .map(|t| t.range.clone())
            .collect();
        let (mut start, mut before) = (0, false);
        for (index, line) in self.source.split_inclusive('\n').enumerate() {
            let magic = line.starts_with("# MAGIC") && !strings.iter().any(|s| s.contains(&start));
            if magic && !before {
                self.notes.add(
                    index + 1,
                    line.trim_end(),
                    Outcome::NotTranslated,
                    "left as a comment: notebook commands do not run in a pipeline. Move SQL cells to a `.sql` file, and list packages in the pipeline's environment",
                );
            }
            before = magic;
            start += line.len();
        }
    }
}

/// The local name of `name` in `from dlt import ...`.
fn name_of(name: &str, words: &[&str]) -> String {
    words
        .windows(3)
        .find_map(|w| match w {
            [n, "as", local] if *n == name => Some((*local).to_owned()),
            _ => None,
        })
        .unwrap_or_else(|| name.to_owned())
}

/// Whether Spark's function takes the argument.
fn known(api: Api, name: &str) -> bool {
    let names: &[&str] = match api {
        Api::Table | Api::MaterializedView => &[
            "name",
            "comment",
            "spark_conf",
            "table_properties",
            "partition_cols",
            "cluster_by",
            "schema",
            "format",
        ],
        Api::StreamingTable => &[
            "name",
            "comment",
            "table_properties",
            "partition_cols",
            "cluster_by",
            "schema",
            "format",
        ],
        Api::View => &["name", "comment", "spark_conf"],
        Api::Append => &["target", "name", "spark_conf"],
        Api::Sink => &["name", "format", "options"],
        Api::Cdc => &[
            "target",
            "source",
            "keys",
            "sequence_by",
            "apply_as_deletes",
            "column_list",
            "except_column_list",
            "stored_as_scd_type",
            "name",
            "track_history_column_list",
            "track_history_except_column_list",
            "spark_conf",
        ],
        _ => &[],
    };
    names.contains(&name)
}
