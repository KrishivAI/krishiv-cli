// SPDX-License-Identifier: Apache-2.0
//! The documents of saved queries, dashboards and alerts between YAML and the platform's JSON.
//!
//! A project only carries them, so nothing here knows their fields: an unquoted number, `true`, `false` or `null`
//! is that value, everything else is text. [`write`] quotes a text that would read as anything else.

use serde_json::{Map, Value};

use crate::ProjectError;
use crate::yaml::{self, Node};

/// The keys written first, so an object starts with what it is; the others follow in the order of the alphabet.
const FIRST: [&str; 6] = ["version", "id", "name", "type", "title", "description"];

/// The JSON of `node`, every text passed through `fill`. An unquoted text is read after it is filled in, so
/// `limit: ${limit}` can be a number.
pub(crate) fn value(
    node: &Node,
    fill: &dyn Fn(&str) -> Result<String, ProjectError>,
) -> Result<Value, ProjectError> {
    Ok(match &node.value {
        yaml::Value::Null => Value::Null,
        yaml::Value::Plain(text) => scalar(fill(text)?),
        yaml::Value::Quoted(text) => Value::String(fill(text)?),
        yaml::Value::List(items) => items
            .iter()
            .map(|item| value(item, fill))
            .collect::<Result<_, _>>()?,
        yaml::Value::Map(entries) => entries
            .iter()
            .map(|entry| Ok((fill(&entry.key)?, value(&entry.value, fill)?)))
            .collect::<Result<Map<_, _>, ProjectError>>()?
            .into(),
    })
}

/// What an unquoted text is: a number as JSON writes it, `true`, `false`, or text.
fn scalar(text: String) -> Value {
    match text.as_str() {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => match serde_json::from_str(&text) {
            Ok(number @ Value::Number(_)) => number,
            _ => Value::String(text),
        },
    }
}

/// `key: doc` as lines of YAML that read back as the same document. The error says what a project cannot hold.
pub(crate) fn write(key: &str, doc: &Value) -> Result<Vec<String>, String> {
    if let Some(text) = placeholder(doc) {
        return Err(format!(
            "`{}` holds `${{`, which a project reads as a parameter and cannot hold as text",
            krishiv_client::session::printable(text)
        ));
    }
    let mut lines = Vec::new();
    entry(key, doc, &mut lines);
    // The reader decides what the text means, so it is asked: the nesting it takes has a limit.
    let same = yaml::parse(&lines.join("\n"))
        .ok()
        .and_then(|node| value(&node, &|text| Ok(text.to_owned())).ok())
        .is_some_and(|read| read.as_object().is_some_and(|o| o.get(key) == Some(doc)));
    if same {
        Ok(lines)
    } else {
        Err("it cannot be written as YAML that reads back the same".to_owned())
    }
}

/// The first text in `doc` that a project would read as holding a parameter.
fn placeholder(doc: &Value) -> Option<&str> {
    match doc {
        Value::String(text) => text.contains("${").then_some(text),
        Value::Array(items) => items.iter().find_map(placeholder),
        Value::Object(fields) => fields.iter().find_map(|(key, value)| {
            key.contains("${")
                .then_some(key.as_str())
                .or_else(|| placeholder(value))
        }),
        _ => None,
    }
}

/// Adds `key: value`.
fn entry(key: &str, value: &Value, lines: &mut Vec<String>) {
    let (head, body) = block(value);
    let key = plain_or_quoted(key);
    lines.push(if head.is_empty() {
        format!("{key}:")
    } else {
        format!("{key}: {head}")
    });
    lines.extend(body.into_iter().map(|line| indent(&line)));
}

fn indent(line: &str) -> String {
    if line.is_empty() {
        String::new()
    } else {
        format!("  {line}")
    }
}

/// What follows `key:` or `-` on its line, and the lines under it.
fn block(value: &Value) -> (String, Vec<String>) {
    let mut lines = Vec::new();
    match value {
        Value::Null => return ("null".to_owned(), lines),
        Value::Bool(_) | Value::Number(_) => return (value.to_string(), lines),
        Value::String(text) => {
            return literal(text).unwrap_or_else(|| (plain_or_quoted(text), Vec::new()));
        }
        Value::Array(items) if items.is_empty() => return ("[]".to_owned(), lines),
        Value::Object(fields) if fields.is_empty() => return ("{}".to_owned(), lines),
        Value::Array(items) => {
            for item in items {
                let (head, body) = block(item);
                let mut body = body.into_iter();
                // The first field of an object stands behind the dash.
                let head = if head.is_empty() {
                    body.next().unwrap_or_default()
                } else {
                    head
                };
                lines.push(format!("- {head}"));
                lines.extend(body.map(|line| indent(&line)));
            }
        }
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.iter().collect();
            let place = |key: &str| FIRST.iter().position(|k| *k == key).unwrap_or(FIRST.len());
            fields.sort_by(|(a, _), (b, _)| (place(a), a).cmp(&(place(b), b)));
            for (key, value) in fields {
                entry(key, value, &mut lines);
            }
        }
    }
    (String::new(), lines)
}

/// A text of several lines as it is, under `|`; `None` when that would not keep it.
fn literal(text: &str) -> Option<(String, Vec<String>)> {
    let (head, body) = match text.strip_suffix('\n') {
        Some(body) => ("|", body),
        None => ("|-", text),
    };
    let safe = text.contains('\n')
        && !body.starts_with(char::is_whitespace)
        && !body.ends_with('\n')
        && !body.is_empty()
        && body
            .chars()
            .all(|c| matches!(c, '\n' | '\t') || !is_hidden(c))
        // White space alone on a line is easily lost in an editor.
        && body.lines().all(|l| l.is_empty() || !l.trim().is_empty());
    safe.then(|| {
        (
            head.to_owned(),
            body.split('\n').map(str::to_owned).collect(),
        )
    })
}

/// Characters that a terminal acts on or a reviewer cannot see.
fn is_hidden(c: char) -> bool {
    c == '\u{FEFF}' || krishiv_client::session::printable(c.encode_utf8(&mut [0; 4])).is_empty()
}

/// `text` as it is when no YAML reader takes it for something else, or else in double quotes.
fn plain_or_quoted(text: &str) -> String {
    let word = text.to_ascii_lowercase();
    let reserved = ["null", "true", "false", "yes", "no", "on", "off", "y", "n"];
    let plain = text.starts_with(|c: char| c.is_ascii_alphabetic())
        && !text.ends_with(' ')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _-./(),".contains(c))
        && !reserved.contains(&word.as_str());
    if plain {
        return text.to_owned();
    }
    // JSON's escapes are YAML's as well; JSON leaves some hidden characters as they are.
    let mut quoted = String::new();
    for c in Value::from(text).to_string().chars() {
        if is_hidden(c) {
            let code = u32::from(c);
            quoted.push_str(&if code > 0xFFFF {
                format!("\\U{code:08X}")
            } else {
                format!("\\u{code:04X}")
            });
        } else {
            quoted.push(c);
        }
    }
    quoted
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::write;

    #[test]
    fn a_document_is_written_for_people() {
        let doc = json!({
            "panels": [
                {"viz": {"type": "line"}, "id": "p1", "title": "Revenue: by day",
                 "source": {"type": "sql", "sql": "SELECT day\n\nFROM t"}},
                {"id": "p2", "title": "Orders", "source": {"type": "none"}},
            ],
            "title": "Sales", "version": 1, "variables": [], "refresh": "off",
        });
        let lines = write("dashboard/sales", &doc).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            lines.join("\n"),
            "\
dashboard/sales:
  version: 1
  title: Sales
  panels:
    - id: p1
      title: \"Revenue: by day\"
      source:
        type: sql
        sql: |-
          SELECT day

          FROM t
      viz:
        type: line
    - id: p2
      title: Orders
      source:
        type: none
  refresh: \"off\"
  variables: []"
        );
    }

    /// [`write`] itself compares what it wrote with what the reader reads.
    #[test]
    fn every_text_reads_back_as_itself() {
        for text in [
            "",
            " ",
            "~",
            "null",
            "Null",
            "true",
            "1",
            "1.50",
            "-3",
            "0x10",
            "1e3",
            "a: b",
            "a #b",
            "#",
            "- a",
            "'",
            "\"",
            "\\",
            "@x",
            "%d",
            "héllo 世界",
            "😀",
            "a\n",
            "a\nb",
            "a\nb\n",
            "a\nb\n\n",
            "\na\nb",
            " a\nb",
            "\ta\nb",
            "a\n  b\n c",
            "a\r\nb",
            "a\n \nb",
            "a ",
            "\n",
            "a\u{202E}b",
            "a\u{85}b",
            "\u{FEFF}a",
            "a\u{7}",
            "---\na",
            "a\n---\nb",
            "a\n...\nb",
            "a\n# b",
            "{a",
            "[",
            "|",
            ">",
            "?",
            "? a",
            "2026-12-19",
            "$x",
            "a\tb",
        ] {
            for doc in [
                json!(text),
                json!({"k": text, "list": [text, [text, text], {"k": text}]}),
                json!({text: {text: [[], {}, null, true, 1.5, -7, u64::MAX]}}),
            ] {
                let lines = write("alert/a", &doc);
                let lines = lines.unwrap_or_else(|e| unreachable!("{text:?}: {e}"));
                let hidden = |c| c != '\t' && super::is_hidden(c);
                assert!(!lines.concat().contains(hidden), "{lines:?}");
            }
        }
    }

    #[test]
    fn what_a_project_cannot_hold_is_refused() {
        let e = write("alert/a", &json!({"title": ["costs ${5}"]})).err();
        assert!(e.unwrap_or_default().contains("`costs ${5}` holds `${`"));
        let mut deep = json!(1);
        for _ in 0..40 {
            deep = json!([deep]);
        }
        let e = write("alert/a", &deep).err().unwrap_or_default();
        assert!(e.contains("reads back the same"), "{e}");
    }
}
