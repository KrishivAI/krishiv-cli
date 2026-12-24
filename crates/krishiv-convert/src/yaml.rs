// SPDX-License-Identifier: Apache-2.0
//! A small YAML tree with line numbers, for bundles and pipeline settings. JSON is read as YAML.
//!
//! Mappings with plain keys, lists and scalars are read. Anchors, aliases, tags, duplicate keys and a second
//! document are refused with their line: guessing at them could change a setting without a word.

use std::collections::BTreeMap;

use saphyr_parser::{Event, Parser, ScalarStyle};

/// Deeper nesting than any bundle needs; bounds the recursion on hostile input.
const MAX_DEPTH: usize = 32;

/// What is wrong, and the line it is on (from 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fault {
    pub line: usize,
    pub message: String,
}

impl Fault {
    pub(crate) fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

/// A value and the line it starts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Node {
    pub line: usize,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    /// `key:` with nothing after it, or `~` or `null`.
    Null,
    /// Unquoted text: may be a number or `true`/`false`, the reader of the field decides.
    Plain(String),
    /// Quoted or block text: always text.
    Quoted(String),
    List(Vec<Node>),
    Map(Vec<Entry>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub key: String,
    pub line: usize,
    pub value: Node,
}

/// Parses one YAML document.
pub(crate) fn parse(text: &str) -> Result<Node, Fault> {
    let mut events = Events {
        parser: Parser::new_from_str(text),
        line: 1,
    };
    let root = loop {
        match events.next()? {
            Event::StreamStart | Event::DocumentStart(_) | Event::Nothing => {}
            Event::StreamEnd => return Err(Fault::new(1, "the file is empty")),
            event => break events.node(event, 0)?,
        }
    };
    loop {
        match events.next()? {
            Event::StreamEnd => return Ok(root),
            Event::DocumentStart(_) => {
                return Err(Fault::new(
                    events.line,
                    "a second document (`---`) is not allowed",
                ));
            }
            _ => {}
        }
    }
}

struct Events<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
    line: usize,
}

impl<'a> Events<'a> {
    fn next(&mut self) -> Result<Event<'a>, Fault> {
        match self.parser.next_event() {
            Some(Ok((event, span))) => {
                self.line = span.start.line();
                Ok(event)
            }
            Some(Err(e)) => Err(Fault::new(e.marker().line(), e.info())),
            None => Ok(Event::StreamEnd),
        }
    }

    fn node(&mut self, event: Event<'a>, depth: usize) -> Result<Node, Fault> {
        let line = self.line;
        if depth > MAX_DEPTH {
            return Err(Fault::new(
                line,
                format!("nested deeper than {MAX_DEPTH} levels"),
            ));
        }
        let plain_only = |anchor: usize, tagged: bool| {
            if anchor != 0 {
                Err(Fault::new(line, "anchors (`&name`) are not allowed"))
            } else if tagged {
                Err(Fault::new(line, "tags (`!name`) are not allowed"))
            } else {
                Ok(())
            }
        };
        let value = match event {
            Event::Scalar(text, style, anchor, tag) => {
                plain_only(anchor, tag.is_some())?;
                match style {
                    ScalarStyle::Plain if matches!(&*text, "" | "~" | "null") => Value::Null,
                    ScalarStyle::Plain => Value::Plain(text.into_owned()),
                    _ => Value::Quoted(text.into_owned()),
                }
            }
            Event::SequenceStart(anchor, tag) => {
                plain_only(anchor, tag.is_some())?;
                let mut items = Vec::new();
                loop {
                    match self.next()? {
                        Event::SequenceEnd => break Value::List(items),
                        event => items.push(self.node(event, depth + 1)?),
                    }
                }
            }
            Event::MappingStart(anchor, tag) => {
                plain_only(anchor, tag.is_some())?;
                self.map(depth)?
            }
            Event::Alias(_) => return Err(Fault::new(line, "aliases (`*name`) are not allowed")),
            _ => return Err(Fault::new(line, "expected a value")),
        };
        Ok(Node { line, value })
    }

    fn map(&mut self, depth: usize) -> Result<Value, Fault> {
        let mut entries: Vec<Entry> = Vec::new();
        let mut lines: BTreeMap<String, usize> = BTreeMap::new();
        loop {
            let event = self.next()?;
            if event == Event::MappingEnd {
                return Ok(Value::Map(entries));
            }
            let key = self.node(event, depth + 1)?;
            let (Value::Plain(name) | Value::Quoted(name)) = key.value else {
                return Err(Fault::new(key.line, "a key must be text"));
            };
            if let Some(first) = lines.insert(name.clone(), key.line) {
                return Err(Fault::new(
                    key.line,
                    format!("`{name}` is already set on line {first}"),
                ));
            }
            let event = self.next()?;
            let value = self.node(event, depth + 1)?;
            entries.push(Entry {
                key: name,
                line: key.line,
                value,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Value, parse};

    #[test]
    fn values_keep_their_line_and_their_quoting() {
        let root =
            parse("# c\na: 1\nb: \"1\"\nc:\nd: [x, y]\n").unwrap_or_else(|e| unreachable!("{e:?}"));
        let Value::Map(m) = root.value else {
            unreachable!("a mapping")
        };
        let lines: Vec<_> = m.iter().map(|e| (e.key.as_str(), e.line)).collect();
        assert_eq!(lines, [("a", 2), ("b", 3), ("c", 4), ("d", 5)]);
        assert_eq!(m[0].value.value, Value::Plain("1".into()));
        assert_eq!(m[1].value.value, Value::Quoted("1".into()));
        assert_eq!(m[2].value.value, Value::Null);
        assert!(matches!(&m[3].value.value, Value::List(l) if l.len() == 2));
    }

    #[test]
    fn what_hides_meaning_is_refused_with_its_line() {
        let deep = "[".repeat(200);
        for (text, line, message) in [
            ("", 1, "empty"),
            ("a: 1\na: 2\n", 2, "already set on line 1"),
            ("a: &x 1\n", 1, "anchors"),
            ("a: &x 1\nb: *x\n", 1, "anchors"),
            ("a: !!str 1\n", 1, "tags"),
            ("a: 1\n---\nb: 2\n", 2, "second document"),
            ("[a]: 1\n", 1, "a key must be text"),
            (deep.as_str(), 1, "nested deeper"),
        ] {
            let e = parse(text).err().unwrap_or_else(|| unreachable!("{text}"));
            assert!(e.message.contains(message), "{text:.20}: {e:?}");
            assert_eq!(e.line, line, "{text:.20}: {e:?}");
        }
    }

    #[test]
    fn a_syntax_error_names_its_line() {
        let e = parse("a: 1\nb: \"open\n")
            .err()
            .unwrap_or_else(|| unreachable!());
        assert!(e.line >= 2, "{e:?}");
    }
}
