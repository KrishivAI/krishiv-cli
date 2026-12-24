// SPDX-License-Identifier: Apache-2.0
//! Databricks pipeline SQL to the pipeline SQL of open Spark 4.3.
//!
//! The target grammar is `SqlBaseParser.g4` of Spark 4.3.0, and the statements a pipeline file may hold are
//! those of its `SqlGraphRegistrationContext`. A clause that would change rows or access and has no equal there
//! stays in the text: Spark then refuses the file.

use std::{collections::BTreeSet, ops::Range};

use crate::{
    Check, Converted,
    edit::Edits,
    properties::property,
    report::{Notes, Outcome},
    sql_lex::{Kind, Token, tokens},
};

pub(crate) const HISTORY_NOTE: &str = "left as written: Spark 4.3 has this syntax, but Krishiv does not run history tables (SCD type 2) yet. Use type 1, or keep this flow where it is";
pub(crate) const WARN_NOTE: &str = "moved to a check file. The check runs after the write; as before, the rows stay and the failures are counted";
pub(crate) const AUTO_LOADER_NOTE: &str = "left as written: Auto Loader has no equal. Read the folder as a file stream (`spark.readStream.format(...).schema(...).load(...)`), with the schema written out";
pub(crate) const VIEW_CHECK_NOTE: &str =
    "left as written: a check needs a stored table. Move it to the table that reads this view";

pub(crate) const PRIVATE_NOTE: &str = "left as written: a pipeline here has no private tables, so everyone who may read the schema would see this one. If they may, take this out";
pub(crate) const LIVE_NOTE: &str =
    "left as written: if this names a table of the pipeline, remove `LIVE.`";

/// What to say of an expectation that drops rows or fails the update.
pub(crate) fn hard_check_note(action: &str) -> String {
    format!(
        "left as written: checks only warn in this version, and a warning in place of `{action}` would let bad rows through. Filter the rows in the query, or accept a warning"
    )
}

/// Converts one `.sql` file.
pub(crate) fn convert(file: &str, source: &str) -> Converted {
    let mut notes = Notes::new(file);
    let tokens = match tokens(source) {
        Ok(tokens) => tokens,
        Err(line) => {
            notes.add(
                line,
                "the rest of the file",
                Outcome::NotRecognised,
                "a quote or comment opens here and does not close; the whole file is left as it was",
            );
            return Converted::unchanged(source, notes);
        }
    };
    let mut edits = Edits::default();
    let mut checks = Vec::new();
    let mut flows = Flows::of(source, &tokens);
    for statement in tokens.split(|t| t.kind == Kind::Symbol(b';')) {
        if statement.is_empty() {
            continue;
        }
        Statement {
            source,
            tokens: statement,
            edits: &mut edits,
            notes: &mut notes,
            checks: &mut checks,
            flows: &mut flows,
        }
        .convert();
    }
    Converted {
        text: edits.apply(source),
        entries: notes.finish(),
        checks,
    }
}

/// A query in a string, without the `LIVE.` prefix of its tables.
pub(crate) struct WithoutLive {
    /// The new text; `None` when nothing changes.
    pub text: Option<String>,
    /// Whether a `LIVE.` is left that may or may not name a table.
    pub unsure: bool,
}

pub(crate) fn without_live(sql: &str) -> WithoutLive {
    let Ok(tokens) = tokens(sql) else {
        return WithoutLive {
            text: None,
            unsure: sql.to_ascii_lowercase().contains("live."),
        };
    };
    let live = live_prefixes(sql, &tokens);
    let mut edits = Edits::default();
    for range in &live.prefixes {
        edits.delete(range.clone());
    }
    WithoutLive {
        text: (!live.prefixes.is_empty()).then(|| edits.apply(sql)),
        unsure: !live.unsure.is_empty(),
    }
}

/// Whether a column of this list has a mask: `name TYPE MASK function`. A column or field may be called `mask`.
pub(crate) fn has_mask(columns: &str) -> bool {
    tokens(columns).map_or_else(
        |_| columns.to_ascii_lowercase().contains("mask"),
        |tokens| (0..tokens.len()).any(|i| is_mask(columns, &tokens, i)),
    )
}

fn is_mask(source: &str, tokens: &[Token], at: usize) -> bool {
    tokens.get(at).is_some_and(|t| word(source, t, "MASK"))
        && at
            .checked_sub(1)
            .and_then(|i| tokens.get(i))
            .is_some_and(|t| !matches!(t.kind, Kind::Symbol(b'(' | b',' | b'<')))
}

/// Whether the query reads a stream: `STREAM(t)` or `STREAM t` where a table stands, also after a comma. `None`
/// when that cannot be told: the text ends with `STREAM` (a table of that name, or a name that is added later), it goes
/// on in the same word (`stream{n}`), it is no complete SQL, it starts with `STREAM` or within a list, or it
/// is prose.
pub(crate) fn reads_stream(sql: &str) -> Option<bool> {
    let Ok(tokens) = tokens(sql) else {
        // An open quote or comment. Only the words are left to look at.
        let words: Vec<_> = sql.split_whitespace().collect();
        let may = words.windows(2).any(|pair| {
            let [before, after] = pair else { return false };
            let before = before.to_ascii_lowercase();
            after.to_ascii_lowercase().starts_with("stream")
                && (before.ends_with("from") || before.ends_with("join") || before.ends_with(','))
        });
        return if may { None } else { Some(false) };
    };
    // The rest of a text that starts before this one: `"SELECT * FROM " "STREAM(t)"`. The caller looks at the bare word.
    if sql.len() > "STREAM".len() && tokens.first().is_some_and(|t| word(sql, t, "STREAM")) {
        return None;
    }
    let live = live_prefixes(sql, &tokens);
    // `Rows from stream sources` is a comment.
    let query = tokens.first().is_some_and(|t| {
        t.kind == Kind::Symbol(b'(') || QUERY_STARTS.iter().any(|w| word(sql, t, w))
    });
    // `"SELECT * FROM a" ", STREAM(b)"`: the list of tables starts in another text.
    let listed = tokens.windows(2).any(|pair| {
        matches!(pair, [comma, t] if comma.kind == Kind::Symbol(b',') && word(sql, t, "STREAM"))
    });
    if !query && listed {
        return None;
    }
    if live.stream {
        query.then_some(true)
    } else if live.cut {
        None
    } else {
        Some(false)
    }
}

/// The words that a query, a part of one or a statement with one starts with.
const QUERY_STARTS: [&str; 9] = [
    "CREATE", "EXPLAIN", "FROM", "INSERT", "JOIN", "MERGE", "SELECT", "TABLE", "WITH",
];

/// Whether the word `STREAM` before the token at `at` is the name of a table: `stream.events`, or `FROM stream WHERE`.
/// `None` when it may be either.
fn names_table(source: &str, tokens: &[Token], at: usize) -> Option<bool> {
    const CLAUSES: [&str; 36] = [
        "ANTI",
        "AS",
        "CLUSTER",
        "CROSS",
        "DISTRIBUTE",
        "EXCEPT",
        "FETCH",
        "FOR",
        "FULL",
        "GROUP",
        "HAVING",
        "INNER",
        "INTERSECT",
        "JOIN",
        "LATERAL",
        "LEFT",
        "LIMIT",
        "MATCH_RECOGNIZE",
        "MINUS",
        "NATURAL",
        "OFFSET",
        "ON",
        "ORDER",
        "PIVOT",
        "QUALIFY",
        "RIGHT",
        "SELECT",
        "SEMI",
        "SORT",
        "TABLESAMPLE",
        "UNION",
        "UNPIVOT",
        "USING",
        "WHERE",
        "WINDOW",
        "WITH",
    ];
    let next = tokens.get(at)?;
    let joined = at
        .checked_sub(1)
        .and_then(|i| tokens.get(i))
        .is_some_and(|t| t.range.end == next.range.start);
    match next.kind {
        Kind::Symbol(b'.' | b',' | b')' | b';' | b'|') => Some(true),
        // `stream{n}` or `stream%s` is a longer name.
        Kind::Symbol(symbol) if joined && symbol != b'(' => None,
        Kind::Symbol(_) | Kind::Quoted | Kind::Text => Some(false),
        // `STREAM left.events` reads a table of the schema `left`.
        Kind::Word => {
            let after = tokens.get(at + 1);
            let clause = CLAUSES.iter().any(|w| word(source, next, w));
            let version = word(source, next, "VERSION") || word(source, next, "TIMESTAMP");
            match after.map(|t| &t.kind) {
                Some(Kind::Symbol(b'.')) => Some(false),
                // A clause does not end here: `STREAM window` may read a table of that name.
                None | Some(Kind::Symbol(b',' | b')' | b';' | b'|')) if clause => None,
                // `stream VERSION AS OF 3`, or a table `version` with an alias.
                Some(Kind::Word) if version && after.is_some_and(|t| word(source, t, "AS")) => None,
                _ => Some(clause),
            }
        }
    }
}

fn word(source: &str, token: &Token, expected: &str) -> bool {
    token.kind == Kind::Word
        && source
            .get(token.range.clone())
            .is_some_and(|w| w.eq_ignore_ascii_case(expected))
}

/// The `LIVE.` prefixes of a statement.
#[derive(Default)]
struct Live {
    /// Prefixes of table names, up to the name.
    prefixes: Vec<Range<usize>>,
    /// The tokens of the others, where nothing they see is called `live`.
    unsure: Vec<usize>,
    /// Whether a table is read with `STREAM`.
    stream: bool,
    /// Whether `STREAM` stands where a table does and may be its name or the keyword.
    cut: bool,
}

/// One level of brackets, while looking for table names.
#[derive(Default, Clone, Copy)]
struct Level {
    /// In a list of tables, where a comma starts the next one.
    tables: bool,
    /// A `SELECT` stands at this level.
    select: bool,
    /// The level is a query of its own, not a bracket within one.
    query: bool,
    /// The scope that all parts of the query see, as those of a `UNION` see its common table expressions.
    base: usize,
    /// The scope here.
    scope: usize,
}

/// Where the names of a statement can be seen. Scope 0 is the whole statement.
struct Scopes {
    /// The scope around each one.
    around: Vec<Option<usize>>,
    /// The scopes in which something is called `live`.
    declared: BTreeSet<usize>,
}

impl Scopes {
    fn within(&mut self, scope: usize) -> usize {
        self.around.push(Some(scope));
        self.around.len() - 1
    }

    /// Whether something that `scope` sees is called `live`.
    fn sees_live(&self, scope: usize) -> bool {
        let mut at = Some(scope);
        while let Some(scope) = at {
            if self.declared.contains(&scope) {
                return true;
            }
            at = self.around.get(scope).copied().flatten();
        }
        false
    }
}

/// Finds `LIVE.` where a table's name stands. Elsewhere `live` can be an alias, a common table expression or a
/// column, and its text is the user's.
fn live_prefixes(source: &str, tokens: &[Token]) -> Live {
    const TABLE_NEXT: [&str; 7] = [
        "JOIN",
        "INTO",
        "STREAM",
        "TABLE",
        "VIEW",
        "FLOW",
        "REFERENCES",
    ];
    const SET_OPERATORS: [&str; 4] = ["UNION", "EXCEPT", "INTERSECT", "MINUS"];
    const LIST_ENDS: [&str; 21] = [
        "WHERE",
        "GROUP",
        "HAVING",
        "ORDER",
        "SORT",
        "CLUSTER",
        "DISTRIBUTE",
        "WINDOW",
        "LIMIT",
        "OFFSET",
        "QUALIFY",
        "VALUES",
        "SET",
        "KEYS",
        "SEQUENCE",
        "COLUMNS",
        "APPLY",
        "STORED",
        "TRACK",
        "IGNORE",
        "TBLPROPERTIES",
    ];
    let is = |at: Option<usize>, expected: &str| {
        at.and_then(|i| tokens.get(i))
            .is_some_and(|t| word(source, t, expected))
    };
    let symbol = |at: Option<usize>, symbol: u8| {
        at.and_then(|i| tokens.get(i))
            .is_some_and(|t| t.kind == Kind::Symbol(symbol))
    };
    let mut live = Live::default();
    let mut others = Vec::new();
    let mut names = Vec::new();
    let mut scopes = Scopes {
        around: vec![None],
        declared: BTreeSet::new(),
    };
    let mut outer = Vec::new();
    let mut level = Level::default();
    // Whether the next token stands where a table's name does.
    let mut table = false;
    for (i, token) in tokens.iter().enumerate() {
        let here = std::mem::take(&mut table);
        let before = i.checked_sub(1);
        match token.kind {
            Kind::Symbol(b'(') => {
                table = here || is(before, "STREAM") || is(before, "TABLE");
                outer.push(level);
                level = Level {
                    tables: table,
                    select: false,
                    query: false,
                    ..level
                };
            }
            Kind::Symbol(b')') => level = outer.pop().unwrap_or_default(),
            Kind::Symbol(b',') => table = level.tables,
            // `|>` starts the next step of a query.
            Kind::Symbol(b'|') => level.tables = false,
            Kind::Word if symbol(before, b'.') => {}
            Kind::Word if word(source, token, "LIVE") => {
                if !symbol(Some(i + 1), b'.') {
                    if !is(Some(i + 1), "TABLE") && !is(Some(i + 1), "VIEW") {
                        scopes.declared.insert(level.scope);
                    }
                } else if let Some(name) = tokens.get(i + 2) {
                    let prefix = token.range.start..name.range.start;
                    let name = source.get(name.range.clone()).unwrap_or_default();
                    if here {
                        live.prefixes.push(prefix);
                        names.push(name);
                    } else {
                        others.push((i, prefix, name, level.scope));
                    }
                }
            }
            Kind::Word if word(source, token, "SELECT") => {
                if !level.query {
                    level.base = scopes.within(level.scope);
                    level.query = true;
                }
                level.scope = scopes.within(level.base);
                level.tables = false;
                level.select = true;
            }
            Kind::Word if word(source, token, "WITH") && symbol(before, b'(') => {
                level.base = scopes.within(level.scope);
                level.scope = level.base;
                level.query = true;
            }
            Kind::Word if SET_OPERATORS.iter().any(|w| word(source, token, w)) => {
                level.tables = false;
                if level.query {
                    level.scope = level.base;
                }
            }
            Kind::Word if word(source, token, "FROM") => {
                // Not `a IS DISTINCT FROM b`, `extract(YEAR FROM a)` or `trim(BOTH FROM a)`.
                let query = outer.is_empty() || level.select || symbol(before, b'(');
                if query && !is(before, "DISTINCT") {
                    table = true;
                    level.tables = true;
                }
            }
            Kind::Word if TABLE_NEXT.iter().any(|w| word(source, token, w)) => {
                if here && level.tables && word(source, token, "STREAM") {
                    match names_table(source, tokens, i + 1) {
                        Some(table) => live.stream |= !table,
                        None => live.cut = true,
                    }
                }
                table = true;
                level.tables |= word(source, token, "JOIN");
            }
            // `IF NOT EXISTS name`
            Kind::Word if word(source, token, "EXISTS") => {
                table = is(before, "NOT") && is(i.checked_sub(2), "IF");
            }
            Kind::Word if LIST_ENDS.iter().any(|w| word(source, token, w)) => {
                level.tables = false;
            }
            _ => {}
        }
    }
    for (at, prefix, name, scope) in others {
        if scopes.sees_live(scope) {
            continue;
        }
        // `SELECT LIVE.t.a FROM LIVE.t`
        if names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            live.prefixes.push(prefix);
        } else {
            live.unsure.push(at);
        }
    }
    live
}

/// A name without its quotes. A backtick that is part of the name is written twice between them.
fn plain_name(name: &str) -> String {
    let mut plain = String::new();
    for token in tokens(name).unwrap_or_default() {
        let text = name.get(token.range).unwrap_or_default();
        if token.kind == Kind::Quoted {
            plain.push_str(&unquoted(text).replace("``", "`"));
        } else {
            plain.push_str(text);
        }
    }
    plain
}

/// The names of the flows of a file.
#[derive(Default)]
struct Flows {
    /// Flows that the file names, and those named so far, in lower case.
    taken: BTreeSet<String>,
    /// Tables and views, in lower case. One with a query has a flow of its name.
    datasets: BTreeSet<String>,
}

impl Flows {
    fn of(source: &str, tokens: &[Token]) -> Self {
        let mut flows = Self::default();
        for statement in tokens.split(|t| t.kind == Kind::Symbol(b';')) {
            let is = |at: usize, w: &str| statement.get(at).is_some_and(|t| word(source, t, w));
            if !is(0, "CREATE") {
                continue;
            }
            let kinds = ["FLOW", "TABLE", "VIEW"];
            let Some(kind) = (1..statement.len().min(7)).find(|&i| kinds.iter().any(|w| is(i, w)))
            else {
                continue;
            };
            let exists = is(kind + 1, "IF") && is(kind + 2, "NOT") && is(kind + 3, "EXISTS");
            let mut at = kind + 1 + if exists { 3 } else { 0 };
            if is(at, "LIVE") {
                at += 2;
            }
            let Some(first) = statement.get(at) else {
                continue;
            };
            // Up to a space, a bracket or the end. A name with a space around its dots is cut short.
            let mut end = first.range.end;
            for next in statement.iter().skip(at + 1) {
                if next.range.start != end || next.kind == Kind::Symbol(b'(') {
                    break;
                }
                end = next.range.end;
            }
            let name = source.get(first.range.start..end).unwrap_or_default();
            let name = plain_name(name).to_lowercase();
            if is(kind, "FLOW") {
                flows.taken.insert(name);
            } else {
                flows.datasets.insert(name);
            }
        }
        flows
    }

    /// A name that no other flow of the file has, as near to `wanted` as can be, for a flow into `target`.
    fn name(&mut self, wanted: &str, target: &str) -> String {
        let target = target.to_lowercase();
        let mut name = wanted.to_owned();
        let mut number = 1;
        loop {
            let key = name.to_lowercase();
            let other = key != target && self.datasets.contains(&key);
            if !other && self.taken.insert(key) {
                return name;
            }
            number += 1;
            name = format!("{wanted}_{number}");
        }
    }
}

/// The text of a `'...'` or `"..."` token.
fn unquoted(text: &str) -> &str {
    text.get(1..text.len().saturating_sub(1))
        .unwrap_or_default()
}

/// What a `CREATE` statement makes.
#[derive(Clone, Copy, PartialEq)]
enum Dataset {
    Streaming,
    Materialized,
    View,
}

struct Statement<'a, 'n> {
    source: &'a str,
    tokens: &'a [Token],
    edits: &'a mut Edits,
    notes: &'a mut Notes<'n>,
    checks: &'a mut Vec<Check>,
    flows: &'a mut Flows,
}

impl Statement<'_, '_> {
    fn is(&self, at: usize, expected: &str) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|t| word(self.source, t, expected))
    }

    /// Whether these words stand at `at`.
    fn are(&self, at: usize, expected: &str) -> bool {
        expected
            .split(' ')
            .enumerate()
            .all(|(i, w)| self.is(at + i, w))
    }

    fn symbol(&self, at: usize, symbol: u8) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|t| t.kind == Kind::Symbol(symbol))
    }

    /// The source range of the tokens `from..to`.
    fn range(&self, from: usize, to: usize) -> Range<usize> {
        let start = self
            .tokens
            .get(from)
            .map_or(self.source.len(), |t| t.range.start);
        let end = to
            .checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .map_or(start, |t| t.range.end);
        start..end.max(start)
    }

    fn text(&self, from: usize, to: usize) -> &str {
        self.source.get(self.range(from, to)).unwrap_or_default()
    }

    /// Adds a line on the tokens `from..to`.
    fn note(&mut self, from: usize, to: usize, outcome: Outcome, note: &str) {
        let line = self.tokens.get(from).map_or(1, |t| t.line);
        let construct = shorten(self.text(from, to));
        self.notes.add(line, construct, outcome, note);
    }

    /// Deletes the tokens `from..to` and the space up to the next token.
    fn cut(&mut self, from: usize, to: usize) {
        let mut range = self.range(from, to);
        if let Some(next) = self.tokens.get(to) {
            range.end = next.range.start;
        }
        self.edits.delete(range);
    }

    /// The token after the bracket that closes the one at `open`.
    fn after_bracket(&self, open: usize) -> usize {
        let mut depth = 0;
        for (i, token) in self.tokens.iter().enumerate().skip(open) {
            match token.kind {
                Kind::Symbol(b'(') => depth += 1,
                Kind::Symbol(b')') => {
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

    /// The items between the bracket at `open` and its end, as token ranges.
    fn items(&self, open: usize) -> Vec<Range<usize>> {
        let close = self.after_bracket(open).saturating_sub(1);
        let mut items = Vec::new();
        let (mut start, mut at) = (open + 1, open + 1);
        while at < close {
            if self.symbol(at, b'(') {
                at = self.after_bracket(at);
            } else if self.symbol(at, b',') {
                items.push(start..at);
                at += 1;
                start = at;
            } else {
                at += 1;
            }
        }
        if start < close {
            items.push(start..close);
        }
        items
    }

    /// The token after a name such as `a.b.c` at `at`. A part may be, or have in it, a parameter: `${env}_sales.a`.
    fn after_name(&self, at: usize) -> usize {
        let mut at = self.after_part(at);
        while self.symbol(at, b'.') {
            at = self.after_part(at + 1);
        }
        at.min(self.tokens.len())
    }

    /// The token after one part of a name.
    fn after_part(&self, from: usize) -> usize {
        let mut at = from;
        loop {
            at = self.after_parameter(at).unwrap_or(at + 1);
            let joined = at
                .checked_sub(1)
                .and_then(|i| self.tokens.get(i))
                .zip(self.tokens.get(at))
                .is_some_and(|(before, next)| {
                    before.range.end == next.range.start
                        && (matches!(next.kind, Kind::Word | Kind::Quoted)
                            || self.after_parameter(at).is_some())
                });
            if !joined {
                return at;
            }
        }
    }

    /// The token after the parameter `${name}` at `at`. `None` when there is none.
    fn after_parameter(&self, at: usize) -> Option<usize> {
        if !(self.symbol(at, b'$') && self.symbol(at + 1, b'{')) {
            return None;
        }
        (at + 2..self.tokens.len())
            .find(|&i| self.symbol(i, b'}'))
            .map(|close| close + 1)
    }

    /// The name at `from..to` without `LIVE.`.
    fn name(&self, from: usize, to: usize) -> String {
        let from = if self.is(from, "LIVE") && self.symbol(from + 1, b'.') {
            from + 2
        } else {
            from
        };
        self.text(from, to).to_owned()
    }

    fn convert(&mut self) {
        let live = live_prefixes(self.source, self.tokens);
        let before = self.edits.len();
        for range in live.prefixes {
            self.edits.delete(range);
        }
        if self.is(0, "CREATE") {
            if !self.create() {
                self.edits.truncate(before);
                self.unsupported();
            }
        } else if self.are(0, "APPLY CHANGES INTO") {
            self.apply_changes();
        } else if self.is(0, "SET") || self.is(0, "USE") {
            self.note(0, self.tokens.len(), Outcome::Translated, "");
        } else {
            self.edits.truncate(before);
            self.unsupported();
        }
        self.sources();
        for at in live.unsure {
            let end = self.after_name(at);
            self.note(at, end, Outcome::NotRecognised, LIVE_NOTE);
        }
    }

    fn unsupported(&mut self) {
        self.note(
            0,
            self.tokens.len(),
            Outcome::NotTranslated,
            "left as written: a pipeline's SQL file takes only `SET`, `USE` and `CREATE` of a streaming table, a materialized view, a view or a flow. Run this statement outside the pipeline",
        );
    }

    /// Reports functions that read files the Databricks way.
    fn sources(&mut self) {
        for i in 0..self.tokens.len() {
            if ["cloud_files", "read_files"].iter().any(|f| self.is(i, f))
                && self.symbol(i + 1, b'(')
            {
                let end = self.after_bracket(i + 1);
                self.note(i, end, Outcome::NotTranslated, AUTO_LOADER_NOTE);
            }
        }
    }

    /// False when a pipeline's file does not take the statement. The caller then drops its edits.
    fn create(&mut self) -> bool {
        let mut at = 1;
        if self.are(at, "OR REFRESH") {
            self.cut(at, at + 2);
            at += 2;
        }
        let private = at;
        if self.is(at, "PRIVATE") || self.is(at, "TEMPORARY") {
            at += 1;
        }
        // The older spellings: `STREAMING LIVE TABLE`, `LIVE TABLE`, `LIVE VIEW`.
        let (dataset, words, now) = if self.are(at, "STREAMING LIVE TABLE") {
            (Dataset::Streaming, 3, Some("STREAMING TABLE"))
        } else if self.are(at, "LIVE TABLE") {
            (Dataset::Materialized, 2, Some("MATERIALIZED VIEW"))
        } else if self.are(at, "LIVE VIEW") {
            (Dataset::View, 2, Some("TEMPORARY VIEW"))
        } else if self.are(at, "STREAMING TABLE") {
            (Dataset::Streaming, 2, None)
        } else if self.are(at, "MATERIALIZED VIEW") {
            (Dataset::Materialized, 2, None)
        } else if self.is(at, "VIEW") {
            (Dataset::View, 1, None)
        } else if at == private && self.is(at, "FLOW") {
            self.flow();
            return true;
        } else {
            return false;
        };
        let kind = at;
        at += words;
        if self.are(at, "IF NOT EXISTS") {
            at += 3;
        }
        let after = self.after_name(at);
        let name = self.name(at, after);
        self.note(0, after, Outcome::Translated, "");
        if let Some(now) = now {
            let range = self.range(kind, kind + words);
            self.edits.replace(range, now);
        }
        if private < kind {
            if dataset == Dataset::View && now.is_some() {
                // The old spelling becomes `TEMPORARY VIEW`, which only the pipeline sees, private or not.
                self.cut(private, kind);
            } else if dataset != Dataset::View || self.is(private, "PRIVATE") {
                self.note(private, kind, Outcome::NotTranslated, PRIVATE_NOTE);
            }
        }
        at = after;
        if self.symbol(at, b'(') {
            self.columns(at, &name, dataset);
            at = self.after_bracket(at);
        }
        self.clauses(at);
        true
    }

    /// The column list: columns, constraints and expectations.
    fn columns(&mut self, open: usize, dataset_name: &str, dataset: Dataset) {
        let items = self.items(open);
        let mut gone = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let expects = self.is(item.start, "CONSTRAINT") && self.is(item.start + 2, "EXPECT");
            if expects {
                if self.expectation(item, dataset_name, dataset) {
                    gone.push(index);
                }
                continue;
            }
            if item.clone().any(|i| is_mask(self.source, self.tokens, i)) {
                self.note(
                    item.start,
                    item.end,
                    Outcome::NotTranslated,
                    "left as written: a column mask cannot be declared in a pipeline file. Set it on the table in the catalog before anyone reads the table, then remove the clause",
                );
            }
            let untyped = item.len() == 1 || self.is(item.start + 1, "COMMENT");
            if untyped && dataset != Dataset::View {
                self.note(
                    item.start,
                    item.end,
                    Outcome::NotTranslated,
                    "left as written: a column of this list needs its type (`name TYPE COMMENT '...'`)",
                );
            }
        }
        if gone.len() == items.len() && !items.is_empty() {
            let end = self.after_bracket(open);
            self.cut(open, end);
            return;
        }
        let ranges: Vec<_> = items.iter().map(|i| self.range(i.start, i.end)).collect();
        for &index in &gone {
            self.edits.delete_item(&ranges, index, &gone);
        }
    }

    /// `CONSTRAINT name EXPECT (condition) [ON VIOLATION ...]`. True when it moved to a check file.
    fn expectation(&mut self, item: &Range<usize>, dataset_name: &str, dataset: Dataset) -> bool {
        let open = item.start + 3;
        let after = self.after_bracket(open).min(item.end);
        if !self.symbol(open, b'(') {
            self.note(
                item.start,
                item.end,
                Outcome::NotRecognised,
                "left as written",
            );
            return false;
        }
        if after < item.end {
            let action = if self.are(after, "ON VIOLATION DROP ROW") {
                "drop the row"
            } else if self.are(after, "ON VIOLATION FAIL UPDATE") {
                "fail the update"
            } else {
                self.note(
                    item.start,
                    item.end,
                    Outcome::NotRecognised,
                    "left as written: only `DROP ROW` and `FAIL UPDATE` are known after `ON VIOLATION`",
                );
                return false;
            };
            let note = hard_check_note(action);
            self.note(item.start, item.end, Outcome::NotTranslated, &note);
            return false;
        }
        if dataset == Dataset::View {
            self.note(
                item.start,
                item.end,
                Outcome::NotTranslated,
                VIEW_CHECK_NOTE,
            );
            return false;
        }
        self.note(item.start, item.end, Outcome::Different, WARN_NOTE);
        let check = Check {
            dataset: plain_name(dataset_name),
            name: plain_name(self.text(item.start + 1, item.start + 2)),
            expr: self.text(open + 1, after.saturating_sub(1)).to_owned(),
        };
        self.checks.push(check);
        true
    }

    /// The clauses between the columns and the query, and the start of the query.
    fn clauses(&mut self, mut at: usize) {
        while at < self.tokens.len() {
            if self.is(at, "AS") {
                return;
            }
            at = if self.is(at, "FLOW") {
                return self.inline_flow(at);
            } else if self.is(at, "TBLPROPERTIES") && self.symbol(at + 1, b'(') {
                self.table_properties(at);
                self.after_bracket(at + 1)
            } else if self.are(at, "CLUSTER BY AUTO") {
                self.drop_clause(
                    at,
                    at + 3,
                    "removed: name the columns to cluster by, if queries need it",
                )
            } else if self.is(at, "LOCATION") {
                self.drop_clause(
                    at,
                    at + 2,
                    "removed: the catalog decides where a table is stored",
                )
            } else if self.are(at, "REFRESH POLICY") {
                let end = at + 3 + usize::from(self.is(at + 3, "STRICT"));
                self.drop_clause(
                    at,
                    end,
                    "removed: the engine chooses between an incremental and a full refresh",
                )
            } else if self.are(at, "WITH ROW FILTER") {
                let end = (at + 3..self.tokens.len())
                    .find(|&i| self.is(i, "AS") || self.is(i, "FLOW"))
                    .unwrap_or(self.tokens.len());
                self.note(
                    at,
                    end,
                    Outcome::NotTranslated,
                    "left as written: a row filter cannot be declared in a pipeline file. Set it on the table in the catalog before anyone reads the table, then remove the clause",
                );
                end
            } else if self.is(at, "SCHEDULE") || self.are(at, "TRIGGER ON") {
                self.note(
                    at,
                    at + 2,
                    Outcome::NotTranslated,
                    "left as written: a schedule belongs to the pipeline, not to one table",
                );
                at + 2
            } else if self.symbol(at, b'(') {
                self.after_bracket(at)
            } else {
                at + 1
            };
        }
    }

    fn drop_clause(&mut self, from: usize, to: usize, note: &str) -> usize {
        self.note(from, to, Outcome::Different, note);
        self.cut(from, to);
        to
    }

    fn table_properties(&mut self, at: usize) {
        let items = self.items(at + 1);
        let mut gone = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let key_end = (item.start..item.end)
                .find(|&i| self.symbol(i, b'='))
                .unwrap_or(item.start + 1);
            let key = self.text(item.start, key_end);
            let rule = property(if key.starts_with(['\'', '"']) {
                unquoted(key)
            } else {
                key
            });
            self.note(item.start, item.end, rule.outcome, rule.note);
            if !rule.keep {
                gone.push(index);
            }
        }
        if gone.len() == items.len() {
            let end = self.after_bracket(at + 1);
            self.cut(at, end);
            return;
        }
        let ranges: Vec<_> = items.iter().map(|i| self.range(i.start, i.end)).collect();
        for &index in &gone {
            self.edits.delete_item(&ranges, index, &gone);
        }
    }

    /// `FLOW ...` inside `CREATE STREAMING TABLE`.
    fn inline_flow(&mut self, at: usize) {
        if self.are(at + 1, "AUTO CDC") {
            self.change_flow(at + 3);
        } else if self.are(at + 1, "INSERT BY NAME") {
            let range = self.range(at, at + 4);
            self.edits.replace(range, "AS");
            self.note(at, at + 4, Outcome::Translated, "");
        } else {
            self.other_flow(at + 1);
        }
    }

    /// A flow that is neither a plain insert nor a change flow.
    fn other_flow(&mut self, at: usize) {
        let note = if self.are(at, "INSERT ONCE") {
            "left as written: a flow that runs once has no equal. Load the old data in a separate job, or let the flow run on every update"
        } else {
            "left as written: only inserts and `AUTO CDC` flows have an equal"
        };
        let end = (at + 3).min(self.tokens.len());
        self.note(at, end, Outcome::NotTranslated, note);
    }

    fn flow(&mut self) {
        let mut at = self.after_name(2);
        self.note(0, at, Outcome::Translated, "");
        while at < self.tokens.len() && !self.is(at, "AS") {
            if self.are(at, "DEPENDS ON") {
                let end = self.after_bracket(at + 2);
                self.note(
                    at,
                    end,
                    Outcome::NotTranslated,
                    "left as written: flows run in the order their tables depend on each other, and no other order can be asked for",
                );
                at = end;
            } else {
                at += 1;
            }
        }
        at += 1;
        if self.are(at, "INSERT INTO") {
            return;
        }
        let into = if self.are(at, "AUTO CDC") {
            at + 2
        } else if self.are(at, "APPLY CHANGES") {
            let range = self.range(at, at + 2);
            self.edits.replace(range, "AUTO CDC");
            at + 2
        } else {
            return self.other_flow(at);
        };
        self.change_flow(into);
    }

    /// The older `APPLY CHANGES INTO target FROM ...`: a flow named after its target.
    fn apply_changes(&mut self) {
        let after = self.after_name(3);
        let flow = self.flow_name(3, after);
        self.note(0, after, Outcome::Translated, "");
        let range = self.range(0, 3);
        self.edits
            .replace(range, format!("CREATE FLOW {flow} AS AUTO CDC INTO"));
        self.change_flow(after);
    }

    /// A name for the flow into the table named at `from..to`. It has every part of the table's name, and a number
    /// when another flow has that name: `a.b` and `a_b` get two flows.
    fn flow_name(&mut self, from: usize, to: usize) -> String {
        let target = self.name(from, to);
        let mut flow = String::new();
        let mut parameter = false;
        for token in tokens(&target).unwrap_or_default() {
            match token.kind {
                Kind::Symbol(b'{') => parameter = true,
                Kind::Symbol(b'}') => parameter = false,
                _ => {}
            }
            // A dot in `${a.b}` is part of the parameter's name.
            if token.kind == Kind::Symbol(b'.') && !parameter {
                flow.push('_');
            } else {
                flow.push_str(&plain_name(target.get(token.range).unwrap_or_default()));
            }
        }
        let flow = self.flows.name(&flow, &plain_name(&target));
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if flow.chars().all(plain) && !target.contains('`') {
            flow
        } else {
            format!("`{}`", flow.replace('`', "``"))
        }
    }

    /// The clauses of a change flow, from `at` on.
    fn change_flow(&mut self, at: usize) {
        let mut i = at;
        if self.is(i, "ONCE") {
            self.note(
                i,
                i + 1,
                Outcome::NotTranslated,
                "left as written: a flow that runs once has no equal. Load the old data in a separate job",
            );
            i += 1;
        }
        if self.is(i, "INTO") {
            i = self.after_name(i + 1);
        }
        i = self.next_clause(i);
        while i < self.tokens.len() {
            let end = self.next_clause(i + 1);
            let refused = if self.are(i, "IGNORE NULL UPDATES") {
                Some(
                    "left as written: without it, a null in a change would overwrite the stored value. Fill the nulls in the source query",
                )
            } else if self.are(i, "APPLY AS TRUNCATE") {
                Some(
                    "left as written: a change cannot empty the target. Refresh the table in full when the source is truncated",
                )
            } else if self.is(i, "SYSTEM") {
                Some("left as written: only `SEQUENCE BY` has an equal")
            } else if self.are(i, "COLUMNS TO UPDATE") {
                Some("left as written: each change must carry the whole row")
            } else if self.are(i, "STORED AS SCD TYPE 2") || self.are(i, "TRACK HISTORY") {
                Some(HISTORY_NOTE)
            } else if self.are(i, "STORED AS BITEMPORAL") {
                Some("left as written: there are no bitemporal tables")
            } else {
                None
            };
            if let Some(note) = refused {
                self.note(i, end, Outcome::NotTranslated, note);
            } else if self.is(i, "COLUMNS")
                && !self.symbol(i + 1, b'(')
                && !self.symbol(i + 1, b'*')
            {
                // Spark needs the brackets. The columns may be called like a clause.
                let mut after = self.after_name(i + 1);
                while self.symbol(after, b',') {
                    after = self.after_name(after + 1);
                }
                let list = self.range(i + 1, after);
                self.edits.insert(list.start, "(");
                self.edits.insert(list.end, ")");
                i = self.next_clause(after);
                continue;
            }
            i = end;
        }
    }

    /// Whether the word at `at` stands where a table or a value does, whatever it is called: `SEQUENCE BY columns`.
    fn is_operand(&self, at: usize) -> bool {
        const BEFORE: [&str; 10] = [
            "AND", "BY", "FROM", "INTO", "LIKE", "NOT", "ON", "OR", "STREAM", "WHEN",
        ];
        let Some(before) = at.checked_sub(1) else {
            return false;
        };
        BEFORE.iter().any(|w| self.is(before, w))
            || self.tokens.get(before).is_some_and(
                // `COLUMNS * STORED AS ...`: after a `*` a clause may start.
                |t| matches!(t.kind, Kind::Symbol(s) if !matches!(s, b')' | b']' | b'}' | b'*')),
            )
    }

    /// Where the next clause of a change flow starts, from `at` on. A bracketed condition or query, a parameter and
    /// a name with dots are skipped: their words are not clauses.
    fn next_clause(&self, mut at: usize) -> usize {
        const CLAUSES: [&str; 9] = [
            "APPLY", "SEQUENCE", "COLUMNS", "STORED", "TRACK", "IGNORE", "SYSTEM", "KEYS", "FROM",
        ];
        while at < self.tokens.len() {
            let name = self
                .tokens
                .get(at)
                .is_some_and(|t| matches!(t.kind, Kind::Word | Kind::Quoted));
            if self.symbol(at, b'(') {
                at = self.after_bracket(at);
            } else if self.symbol(at, b'.') {
                at = self.after_part(at + 1);
            } else if CLAUSES.iter().any(|w| self.is(at, w)) && !self.is_operand(at) {
                return at;
            } else if name || self.after_parameter(at).is_some() {
                at = self.after_part(at);
            } else {
                at += 1;
            }
        }
        self.tokens.len()
    }
}

/// The start of a construct, for the report: the whole of a long statement helps nobody.
pub(crate) fn shorten(text: &str) -> String {
    const MOST: usize = 100;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MOST) {
        Some((end, _)) => format!("{} ...", line.get(..end).unwrap_or_default()),
        None => line,
    }
}
