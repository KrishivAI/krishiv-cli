// SPDX-License-Identifier: Apache-2.0
//! Texts that a file puts together: `"a" "b"`, `"a" + b`, `f"a {b}"`, `"a {}".format(b)` and `"a %s" % b`. What the
//! file puts into a query may be a stream, so it is looked up as well.

use std::ops::Range;

use super::{
    File, Reads, Use,
    reads::{KEYWORDS, Local, Names},
};
use crate::{
    edit::Edits,
    py_lex::{Kind, lex},
    report::Notes,
    sql,
};

/// How many values are followed for one text. Past it the reader gives up.
const DEEPEST: usize = 8;

/// A part of a text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Text(String),
    /// The source of a value that is put into the text.
    Code(String),
}

/// A text with all its parts.
struct Joined {
    pieces: Vec<Piece>,
    /// The tokens of its literals.
    literals: Vec<usize>,
    /// The token after it.
    end: usize,
}

/// Where a value stands in a query.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// `STREAM(a)` or a query may stand there.
    Source,
    /// The word `STREAM` may be made of the value and the text beside it.
    Word,
    Other,
}

/// Whether a text is a query.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Query {
    /// `spark.sql("a")`.
    Yes,
    /// `a = "b"` and `return "b"`: what the text is used for is not known here.
    Maybe,
    No,
}

impl File<'_> {
    /// What the text that starts at `at` reads as a query. Its literals are added to `literals`.
    pub(super) fn text_reads(
        &self,
        at: usize,
        body: &Range<usize>,
        names: &Names,
        uses: &[Use],
        seen: &mut Vec<String>,
        literals: &mut Vec<usize>,
    ) -> Reads {
        let joined = self.joined(at);
        literals.extend(&joined.literals);
        let pieces = &joined.pieces;
        // `"STREAM" + a`. Elsewhere the bare word is no SQL.
        let bare = matches!(pieces.first(), Some(Piece::Text(t)) if t.trim().eq_ignore_ascii_case("STREAM"));
        if bare && (pieces.len() > 1 || self.follows_plus(at)) {
            return Reads::Unsure;
        }
        let mut found = match sql::reads_stream(&filled(pieces, None)) {
            Some(true) => return Reads::Stream,
            Some(false) => Reads::Nothing,
            None => Reads::Unsure,
        };
        let query = self.query(at, names);
        for (i, piece) in pieces.iter().enumerate() {
            let Piece::Code(code) = piece else { continue };
            let shown = match place(pieces, i, query) {
                Place::Source => self.is_harmless(code, body, names, &mut Vec::new(), 0),
                Place::Word => false,
                Place::Other => true,
            };
            let here = if shown {
                self.code_reads(code, body, names, uses, seen)
            } else {
                Reads::Unsure
            };
            found = found.max(here);
        }
        found
    }

    /// Whether the text at `at` is a query, by the calls around it.
    fn query(&self, at: usize, names: &Names) -> Query {
        let line = self.lines.partition_point(|l| l.tokens.end <= at);
        let tokens = self.lines.get(line).map_or(at..at, |l| l.tokens.clone());
        let start = tokens.start;
        let kept = self.word(start) == "return" || !self.targets(&tokens).0.is_empty();
        let mut found = if kept { Query::Maybe } else { Query::No };
        // The brackets that are closed again before the text.
        let mut closed = 0_usize;
        for i in (start..at).rev() {
            match self.tokens.get(i).map(|t| &t.kind) {
                Some(Kind::Symbol(b')' | b']' | b'}')) => closed += 1,
                Some(Kind::Symbol(b'(' | b'[' | b'{')) if closed > 0 => closed -= 1,
                Some(Kind::Symbol(b'(' | b'[')) if i > start && self.is_name(i - 1) => {
                    let called = self.word(i - 1);
                    let method = self.after_dot(i - 1);
                    if called == "sql" && method && self.symbol(i, b'(') {
                        return Query::Yes;
                    }
                    // These give the text on, or are functions of the file that may read it.
                    let passed = matches!(called, "dedent" | "str")
                        || KEYWORDS.contains(&called)
                        || names.may_be_called(called, method);
                    if !passed {
                        found = Query::No;
                    }
                }
                // A list or a dictionary is no query.
                Some(Kind::Symbol(b'[' | b'{')) => found = Query::No,
                _ => {}
            }
        }
        found
    }

    fn follows_plus(&self, at: usize) -> bool {
        at.checked_sub(1).is_some_and(|i| self.symbol(i, b'+'))
    }

    /// What the values of the file that are used in this code read. Only a stream, or what may be one, counts.
    fn code_reads(
        &self,
        code: &str,
        body: &Range<usize>,
        names: &Names,
        uses: &[Use],
        seen: &mut Vec<String>,
    ) -> Reads {
        let Some(code) = part(code) else {
            return Reads::Nothing;
        };
        let used = (0..code.tokens.len()).filter(|&i| code.is_name(i) && !code.after_dot(i));
        let mut found = Reads::Nothing;
        for name in used.map(|i| code.word(i)) {
            if names.is_defined(name)
                && self.local(body, name) == Local::No
                && self.file_reads(name, body, names, uses, seen) > Reads::Batch
            {
                found = Reads::Unsure;
            }
        }
        found
    }

    /// Whether the file shows that the value of this code is no stream and no query of one.
    fn is_harmless(
        &self,
        code: &str,
        body: &Range<usize>,
        names: &Names,
        followed: &mut Vec<String>,
        depth: usize,
    ) -> bool {
        const WORDS: [&str; 9] = [
            "None", "True", "False", "if", "else", "and", "or", "not", "in",
        ];
        if depth > DEEPEST {
            return false;
        }
        let Some(code) = part(code) else {
            return false;
        };
        let mut i = 0;
        while let Some(token) = code.tokens.get(i) {
            let fine = match token.kind {
                Kind::Number => true,
                Kind::Symbol(symbol) => b"()[]{},:+=".contains(&symbol),
                Kind::Compound => false,
                Kind::Name => {
                    let name = code.word(i);
                    !code.symbol(i + 1, b'(')
                        && (WORDS.contains(&name)
                            || self.is_constant(name, body, names, followed, depth))
                }
                Kind::Text { .. } => {
                    let joined = code.joined(i);
                    i = joined.end - 1;
                    let text = filled(&joined.pieces, None);
                    sql::reads_stream(&format!("SELECT * FROM {text}")) == Some(false)
                        && sql::reads_stream(&text) == Some(false)
                        && !text.trim().eq_ignore_ascii_case("STREAM")
                        && joined.pieces.iter().all(|piece| match piece {
                            Piece::Text(_) => true,
                            Piece::Code(c) => self.is_harmless(c, body, names, followed, depth + 1),
                        })
                }
            };
            if !fine {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Whether every value of the variable `name` is harmless, for code with this body.
    fn is_constant(
        &self,
        name: &str,
        body: &Range<usize>,
        names: &Names,
        followed: &mut Vec<String>,
        depth: usize,
    ) -> bool {
        if followed.iter().any(|f| f == name) {
            return true;
        }
        followed.push(name.to_owned());
        let hidden = self
            .around(body, names)
            .any(|outer| self.local(outer, name) != Local::No);
        if hidden || !names.is_plain_variable(name) {
            return false;
        }
        let (values, body) = match self.local(body, name) {
            Local::No => (names.values_of(name).to_vec(), &(0..0)),
            Local::Part => return false,
            Local::Whole => match self.local_values(body, name) {
                Some(values) => (values, body),
                None => return false,
            },
        };
        !values.is_empty()
            && values
                .iter()
                .all(|v| self.is_harmless(self.text(v), body, names, followed, depth + 1))
    }

    /// The values that the function with this body gives its variable `name`, unless some are not shown.
    fn local_values(&self, body: &Range<usize>, name: &str) -> Option<Vec<Range<usize>>> {
        if self.parameter_names(body).iter().any(|p| p == name) {
            return None;
        }
        let mut values = Vec::new();
        let lines = self.lines.iter().map(|l| &l.tokens);
        for line in lines.filter(|l| l.start >= body.start && l.end <= body.end) {
            if self.also_set(line).iter().any(|s| s == name) {
                return None;
            }
            let (targets, value) = self.targets(line);
            if targets.contains(&name) {
                values.push(value);
            }
        }
        Some(values)
    }

    /// The text that starts at `at`, with all that is added to it.
    fn joined(&self, at: usize) -> Joined {
        let mut pieces = Vec::new();
        let mut literals = Vec::new();
        // The bracket before it: `("a" "b").format(c)`.
        let mut open = at;
        let mut i = at;
        loop {
            // Where the literals start that a `%` or `.format` after them fills.
            let mut from = pieces.len();
            while let Some(Kind::Text { prefix, body }) = self.tokens.get(i).map(|t| &t.kind) {
                let text = self.source.get(body.clone()).unwrap_or_default();
                if prefix.contains(['f', 't']) {
                    pieces.extend(formatted(text, prefix.contains('r')));
                } else {
                    pieces.extend(plain(text, prefix.contains('r')));
                }
                literals.push(i);
                i += 1;
            }
            let closes = self.symbol(i, b')') && self.is_group(open);
            if closes {
                open -= 1;
                i += 1;
                from = 0;
            }
            if self.symbol(i, b'.') && self.word(i + 1) == "format" && self.symbol(i + 2, b'(') {
                let arguments = self.arguments(i + 2);
                let values = arguments
                    .iter()
                    .map(|a| (a.name.clone(), self.text(&a.value).to_owned()))
                    .collect::<Vec<_>>();
                let filled = pieces.split_off(from);
                pieces.extend(fill(filled, |text| format_fields(text, &values)));
                i = self.after_bracket(i + 2);
            } else if self.symbol(i, b'%') {
                let end = self.operand(i + 1);
                let values = self.percent_values(&(i + 1..end));
                let mut next = 0;
                let filled = pieces.split_off(from);
                pieces.extend(fill(filled, |text| {
                    percent_fields(text, &values, &mut next)
                }));
                i = end;
            }
            if closes && self.symbol(i, b')') {
                continue;
            }
            // Values that are added, up to the next literal.
            while self.symbol(i, b'+')
                && !matches!(
                    self.tokens.get(i + 1).map(|t| &t.kind),
                    Some(Kind::Text { .. })
                )
            {
                let end = self.operand(i + 1);
                pieces.push(Piece::Code(self.text(&(i + 1..end)).to_owned()));
                i = end;
            }
            if self.symbol(i, b'+') {
                i += 1;
            } else if !(self.symbol(i, b')') && self.is_group(open)) {
                break;
            }
        }
        Joined {
            pieces,
            literals,
            end: i.max(at + 1),
        }
    }

    /// Whether there is a `(` before `at` that calls nothing.
    fn is_group(&self, at: usize) -> bool {
        let Some(open) = at.checked_sub(1).filter(|&i| self.symbol(i, b'(')) else {
            return false;
        };
        !open.checked_sub(1).is_some_and(|f| {
            (self.is_name(f) && !KEYWORDS.contains(&self.word(f)))
                || self.symbol(f, b')')
                || self.symbol(f, b']')
        })
    }

    /// The end of the value that starts at `from` and is added to a text.
    fn operand(&self, from: usize) -> usize {
        let line = self.lines.partition_point(|l| l.tokens.end <= from);
        let end = self.lines.get(line).map_or(from, |l| l.tokens.end);
        let mut i = from;
        while i < end {
            match self.tokens.get(i).map(|t| &t.kind) {
                Some(Kind::Symbol(b'(' | b'[' | b'{')) => i = self.after_bracket(i).max(i + 1),
                Some(Kind::Symbol(b')' | b']' | b'}' | b',' | b':' | b';' | b'+' | b'=')) => break,
                Some(Kind::Name)
                    if matches!(self.word(i), "if" | "else" | "for" | "and" | "or" | "in") =>
                {
                    break;
                }
                _ => i += 1,
            }
        }
        i
    }

    /// The values after a `%`: each of a tuple, or the only one.
    fn percent_values(&self, value: &Range<usize>) -> Vec<String> {
        let tuple = self.symbol(value.start, b'(') && self.after_bracket(value.start) == value.end;
        if tuple {
            let items = self.items(value.start);
            items.iter().map(|v| self.text(v).to_owned()).collect()
        } else {
            vec![self.text(value).to_owned()]
        }
    }
}

/// A piece of code as a file of its own. `None` when it cannot be read.
fn part(code: &str) -> Option<File<'_>> {
    let (tokens, lines) = lex(code).ok()?;
    Some(File {
        source: code,
        tokens,
        lines,
        edits: Edits::default(),
        notes: Notes::new(""),
        checks: Vec::new(),
    })
}

/// The whole text, with `x` for each value, or with `other` for one of them.
fn filled(pieces: &[Piece], other: Option<(usize, &str)>) -> String {
    let texts = pieces.iter().enumerate().map(|(i, piece)| match piece {
        Piece::Text(text) => text.as_str(),
        Piece::Code(_) => match other {
            Some((at, text)) if at == i => text,
            _ => "x",
        },
    });
    texts.collect()
}

/// Whether a stream may stand where the value `at` is put into the text.
fn place(pieces: &[Piece], at: usize, query: Query) -> Place {
    let before = filled(pieces.get(..at).unwrap_or_default(), None);
    let after = filled(pieces.get(at + 1..).unwrap_or_default(), None);
    let goes_on = after.starts_with(|c: char| c == '.' || c == '_' || c.is_alphanumeric());
    if before.trim().is_empty() {
        // The value may be a whole query: `spark.sql(f"{a} LIMIT 5")`.
        let ends = after.is_empty() || after.starts_with(|c: char| c == ';' || c.is_whitespace());
        return if (query == Query::Yes && !goes_on) || (query == Query::Maybe && ends) {
            Place::Source
        } else {
            Place::Other
        };
    }
    let word = before
        .rsplit(|c: char| !(c == '_' || c.is_alphanumeric()))
        .next()
        .unwrap_or_default();
    let is_stream = |sql: &str| sql::reads_stream(&filled(pieces, Some((at, sql)))) == Some(true);
    let begins = "STREAM"
        .get(..word.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(word));
    if goes_on {
        // `FROM {a}EAM(b)`.
        let made = begins
            && (word.len() + 1.."STREAM".len())
                .any(|end| "STREAM".get(word.len()..end).is_some_and(is_stream));
        return if made { Place::Word } else { Place::Other };
    }
    if begins && "STREAM(x)".get(word.len()..).is_some_and(is_stream) {
        // `FROM STR{a}` may go on with `EAM(b)`.
        return if word.is_empty() {
            Place::Source
        } else {
            Place::Word
        };
    }
    // `WITH a AS ({b})`: the value may be a whole query.
    let whole = before.trim_end().strip_suffix('(').is_some_and(|b| {
        let last = b.split_whitespace().next_back().unwrap_or_default();
        ["AS", "FROM", "JOIN"]
            .iter()
            .any(|w| last.eq_ignore_ascii_case(w))
    });
    if whole && after.trim_start().starts_with(')') && is_stream("SELECT * FROM STREAM(x)") {
        return Place::Source;
    }
    Place::Other
}

/// The parts of a text that is no f-string. The character of a `\N{...}` is not looked up, so nothing explains it.
fn plain(text: &str, raw: bool) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut from = 0;
    let mut i = 0;
    while let Some(at) = text.get(i..).and_then(|t| t.find('\\')).map(|at| i + at) {
        let escape = text.get(at + 1..).unwrap_or_default();
        let end = escape.starts_with("N{").then(|| escape.find('}')).flatten();
        i = if let Some(end) = end.filter(|_| !raw) {
            pieces.push(Piece::Text(decoded(
                text.get(from..at).unwrap_or_default(),
                raw,
            )));
            pieces.push(Piece::Code(UNKNOWN.to_owned()));
            from = at + end + 2;
            from
        } else {
            at + 1 + escape.chars().next().map_or(0, char::len_utf8)
        };
    }
    pieces.push(Piece::Text(decoded(
        text.get(from..).unwrap_or_default(),
        raw,
    )));
    pieces
}

/// The value of a literal without a `\N{...}`. An escape that Python does not know stays as it is.
fn decoded(text: &str, raw: bool) -> String {
    if raw {
        return text.to_owned();
    }
    let mut all = String::new();
    let mut rest = text;
    while let Some((before, escape)) = rest.split_once('\\') {
        all.push_str(before);
        let mut after = escape.chars();
        let known = match after.next() {
            Some('n') => Some('\n'),
            Some('t') => Some('\t'),
            Some('r') => Some('\r'),
            Some('a') => Some('\u{7}'),
            Some('b') => Some('\u{8}'),
            Some('f') => Some('\u{c}'),
            Some('v') => Some('\u{b}'),
            Some(quote @ ('\'' | '"' | '\\')) => Some(quote),
            // A backslash at the end of a line joins the lines.
            Some('\n') => {
                rest = after.as_str();
                continue;
            }
            Some('\r') => {
                rest = after.as_str();
                rest = rest.strip_prefix('\n').unwrap_or(rest);
                continue;
            }
            _ => None,
        };
        if let Some(c) = known {
            all.push(c);
            rest = after.as_str();
        } else if let Some((c, length)) = coded(escape) {
            all.push(c);
            rest = escape.get(length..).unwrap_or_default();
        } else {
            all.push('\\');
            rest = escape;
        }
    }
    all.push_str(rest);
    all
}

/// The character that `x45`, `u0045`, `U00000045` or `105` after a backslash stands for, and the length of that code.
fn coded(escape: &str) -> Option<(char, usize)> {
    let (skipped, length, radix) = match escape.as_bytes().first()? {
        b'x' => (1, 2, 16),
        b'u' => (1, 4, 16),
        b'U' => (1, 8, 16),
        _ => (
            0,
            escape
                .bytes()
                .take(3)
                .take_while(|b| (b'0'..=b'7').contains(b))
                .count(),
            8,
        ),
    };
    let digits = escape.get(skipped..skipped + length)?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let code = u32::from_str_radix(digits, radix).ok()?;
    Some((char::from_u32(code)?, skipped + length))
}

/// The parts of the text of an f-string.
fn formatted(text: &str, raw: bool) -> Vec<Piece> {
    let mut pieces = Vec::new();
    for piece in fields(text) {
        let named = match (&piece, pieces.last_mut()) {
            // `\N{...}` is a character, not a value.
            (Piece::Code(_), Some(Piece::Text(before))) if !raw && names_character(before) => {
                before.truncate(before.len() - 2);
                true
            }
            _ => false,
        };
        pieces.push(match piece {
            Piece::Code(_) if named => Piece::Code(UNKNOWN.to_owned()),
            Piece::Code(code) => Piece::Code(expression(&code).to_owned()),
            text @ Piece::Text(_) => text,
        });
    }
    let decode = |piece| match piece {
        Piece::Text(text) => Piece::Text(decoded(&text, raw)),
        code @ Piece::Code(_) => code,
    };
    pieces.into_iter().map(decode).collect()
}

/// Whether the text ends with the `\N` of a `\N{...}`, and its backslash is no escaped one.
fn names_character(text: &str) -> bool {
    text.strip_suffix('N')
        .is_some_and(|t| (t.len() - t.trim_end_matches('\\').len()) % 2 == 1)
}

/// Splits a text at its `{...}`. `{{` and `}}` stand for the brackets themselves.
fn fields(text: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        let (before, bracket) = rest.split_at(at);
        plain.push_str(before);
        if bracket.starts_with("{{") || bracket.starts_with("}}") {
            plain.push_str(bracket.get(..1).unwrap_or_default());
            rest = bracket.get(2..).unwrap_or_default();
        } else if let Some(end) = bracket
            .starts_with('{')
            .then(|| field_end(bracket))
            .flatten()
        {
            pieces.push(Piece::Text(std::mem::take(&mut plain)));
            let code = bracket.get(1..end).unwrap_or_default();
            pieces.push(Piece::Code(code.to_owned()));
            rest = bracket.get(end + 1..).unwrap_or_default();
        } else {
            plain.push_str(bracket.get(..1).unwrap_or_default());
            rest = bracket.get(1..).unwrap_or_default();
        }
    }
    plain.push_str(rest);
    pieces.push(Piece::Text(plain));
    pieces.retain(|p| *p != Piece::Text(String::new()));
    pieces
}

/// Where the `}` is that closes the `{` at the start of the text.
fn field_end(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut quote = None;
    for (at, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '{') => depth += 1,
            (None, '}') => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The expression of an f-string field, without its `!r`, `:format` and `=`.
fn expression(code: &str) -> &str {
    let mut depth = 0_usize;
    let mut quote = None;
    let mut end = code.len();
    for (at, c) in code.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth = depth.saturating_sub(1),
            (None, ':') if depth == 0 => {
                end = at;
                break;
            }
            (None, '!')
                if depth == 0 && !code.get(at + 1..).is_some_and(|c| c.starts_with('=')) =>
            {
                end = at;
                break;
            }
            _ => {}
        }
    }
    let code = code.get(..end).unwrap_or_default().trim();
    code.strip_suffix('=').unwrap_or(code).trim()
}

/// The pieces, with the fields of their texts filled by `with`.
fn fill(pieces: Vec<Piece>, mut with: impl FnMut(&str) -> Vec<Piece>) -> Vec<Piece> {
    let filled = pieces.into_iter().flat_map(|piece| match piece {
        Piece::Text(text) => with(&text),
        code @ Piece::Code(_) => vec![code],
    });
    filled.collect()
}

/// The parts of `text.format(...)`.
fn format_fields(text: &str, values: &[(String, String)]) -> Vec<Piece> {
    let pieces = fields(text).into_iter().map(|piece| match piece {
        Piece::Code(field) => {
            let name = expression(&field);
            // `{}` and `{0}` are not told apart: a value of any place may stand there.
            let placed = name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit());
            let of = |wanted: &str| {
                let found = values.iter().filter(|(n, _)| n == wanted);
                found.map(|(_, value)| value.as_str()).collect::<Vec<_>>()
            };
            let mut found = of(if placed { "" } else { name });
            if found.is_empty() {
                // `{a}` with `**b`, or `{a.b}`: it may be a part of any value.
                found.push(UNKNOWN);
                found.extend(values.iter().map(|(_, value)| value.as_str()));
            }
            Piece::Code(found.join(", "))
        }
        text @ Piece::Text(_) => text,
    });
    pieces.collect()
}

/// Code whose value nothing explains.
const UNKNOWN: &str = "...";

/// The parts of `text % values`. `next` is the place of the next value.
fn percent_fields(text: &str, values: &[String], next: &mut usize) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some((before, field)) = rest.split_once('%') {
        plain.push_str(before);
        if let Some(after) = field.strip_prefix('%') {
            plain.push('%');
            rest = after;
            continue;
        }
        let named = field.starts_with('(');
        let skipped = if named {
            field.find(')').map_or(0, |i| i + 1)
        } else {
            0
        };
        let kind = field
            .get(skipped..)
            .and_then(|f| f.find(|c: char| c.is_ascii_alphabetic()));
        let Some(kind) = kind else {
            plain.push('%');
            rest = field;
            continue;
        };
        let value = if named {
            values.first()
        } else {
            *next += 1;
            values.get(*next - 1)
        };
        pieces.push(Piece::Text(std::mem::take(&mut plain)));
        let value = value.map_or(UNKNOWN, String::as_str);
        pieces.push(Piece::Code(value.to_owned()));
        rest = field.get(skipped + kind + 1..).unwrap_or_default();
    }
    plain.push_str(rest);
    pieces.push(Piece::Text(plain));
    pieces.retain(|p| *p != Piece::Text(String::new()));
    pieces
}
