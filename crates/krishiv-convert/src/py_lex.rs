// SPDX-License-Identifier: Apache-2.0
//! A tokenizer for Python source: just enough to find calls, decorators and strings, never code in a comment.

use std::ops::Range;

/// What a token is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    Name,
    Number,
    /// A string literal: its prefix in lower case, and where the text between the quotes is.
    Text {
        prefix: String,
        body: Range<usize>,
    },
    Symbol(u8),
    /// An operator of two characters that has `=` or `>` in it (`==`, `:=`, `->`), so `=` alone names an argument.
    Compound,
}

/// A token, where it is, and its line (from 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub kind: Kind,
    pub range: Range<usize>,
    pub line: usize,
}

/// A logical line: brackets, open strings and backslashes continue it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    /// Its tokens.
    pub tokens: Range<usize>,
    /// How far its first token is from the margin, in bytes.
    pub indent: usize,
}

/// The tokens and logical lines of a file, or the line at which a string or bracket does not close.
pub(crate) fn lex(source: &str) -> Result<(Vec<Token>, Vec<Line>), usize> {
    let bytes = source.as_bytes();
    let byte = |at: usize| bytes.get(at).copied().unwrap_or(0);
    let mut tokens: Vec<Token> = Vec::new();
    let mut lines = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let (mut at, mut line, mut first, mut margin) = (0, 1, 0, 0);
    while at < bytes.len() {
        let start = at;
        let kind = match byte(at) {
            b'\n' => {
                at += 1;
                line += 1;
                if open.is_empty() {
                    if first < tokens.len() {
                        lines.push(end_line(&tokens, first, margin));
                        first = tokens.len();
                    }
                    margin = at;
                }
                continue;
            }
            b'\\' if byte(at + 1) == b'\n' || (byte(at + 1) == b'\r' && byte(at + 2) == b'\n') => {
                at += if byte(at + 1) == b'\n' { 2 } else { 3 };
                line += 1;
                continue;
            }
            b if b.is_ascii_whitespace() || b == b'\\' => {
                at += 1;
                continue;
            }
            b'#' => {
                while at < bytes.len() && byte(at) != b'\n' {
                    at += 1;
                }
                continue;
            }
            b'"' | b'\'' => text(bytes, at, at, 0, &mut at).ok_or(line)?,
            b if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 => {
                while byte(at).is_ascii_alphanumeric() || byte(at) == b'_' || byte(at) >= 0x80 {
                    at += 1;
                }
                let is_prefix = at - start <= 2
                    && bytes
                        .get(start..at)
                        .unwrap_or_default()
                        .iter()
                        .all(|b| b"rRbBuUfFtT".contains(b));
                if is_prefix && matches!(byte(at), b'"' | b'\'') {
                    text(bytes, start, at, 0, &mut at).ok_or(line)?
                } else {
                    Kind::Name
                }
            }
            b if b.is_ascii_digit() => {
                while byte(at).is_ascii_alphanumeric() || matches!(byte(at), b'_' | b'.') {
                    at += 1;
                }
                Kind::Number
            }
            b => {
                at += 1;
                match b {
                    b'(' | b'[' | b'{' => open.push(line),
                    b')' | b']' | b'}' => {
                        open.pop().ok_or(line)?;
                    }
                    _ => {}
                }
                let two = matches!((b, byte(at)), (b'-', b'>'))
                    || (byte(at) == b'=' && b"=!<>:+-*/%&|^@".contains(&b));
                if two {
                    at += 1;
                    Kind::Compound
                } else {
                    Kind::Symbol(b)
                }
            }
        };
        let here = line;
        line += bytes
            .get(start..at)
            .unwrap_or_default()
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        tokens.push(Token {
            kind,
            range: start..at,
            line: here,
        });
    }
    if let Some(line) = open.first() {
        return Err(*line);
    }
    if first < tokens.len() {
        lines.push(end_line(&tokens, first, margin));
    }
    Ok((tokens, lines))
}

fn end_line(tokens: &[Token], first: usize, margin: usize) -> Line {
    let start = tokens.get(first).map_or(margin, |t| t.range.start);
    Line {
        tokens: first..tokens.len(),
        indent: start.saturating_sub(margin),
    }
}

/// How deep strings may stand in the braces of other strings. No one writes more, and the reader calls itself.
const DEEPEST: usize = 50;

/// The string whose prefix starts at `start` and whose quote is at `quote`; `at` moves behind it. It stands
/// inside as many other strings as `inside` says.
fn text(bytes: &[u8], start: usize, quote: usize, inside: usize, at: &mut usize) -> Option<Kind> {
    if inside > DEEPEST {
        return None;
    }
    let prefix = String::from_utf8_lossy(bytes.get(start..quote)?).to_lowercase();
    let mark = *bytes.get(quote)?;
    let long = bytes.get(quote..quote + 3) == Some(&[mark; 3]);
    let width = if long { 3 } else { 1 };
    let formatted = prefix.contains(['f', 't']);
    let body = quote + width;
    let mut i = body;
    let mut depth = 0_usize;
    loop {
        let b = *bytes.get(i)?;
        if depth > 0 {
            // Code inside the braces of an f-string, which may hold strings of its own.
            match b {
                b'\'' | b'"' => {
                    text(bytes, i, i, inside + 1, &mut i)?;
                    continue;
                }
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            i += 1;
        } else if b == b'\\' {
            i += 2;
        } else if b == mark && (!long || bytes.get(i..i + 3) == Some(&[mark; 3])) {
            *at = i + width;
            return Some(Kind::Text {
                prefix,
                body: body..i,
            });
        } else if b == b'\n' && !long {
            return None;
        } else if formatted && b == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                i += 1;
            } else {
                depth = 1;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(source: &str) -> Vec<&str> {
        lex(source)
            .unwrap()
            .0
            .iter()
            .map(|t| &source[t.range.clone()])
            .collect()
    }

    #[test]
    fn strings_and_comments_hide_what_is_in_them() {
        assert_eq!(
            words("a = 'dlt.x # no' # dlt.y\nb = r\"\"\"x\n'\"\"\""),
            ["a", "=", "'dlt.x # no'", "b", "=", "r\"\"\"x\n'\"\"\""]
        );
        assert_eq!(
            words(r#"f"{d["a"]} {{x" + f'{a:{w}}'"#),
            [r#"f"{d["a"]} {{x""#, "+", "f'{a:{w}}'"]
        );
        assert_eq!(
            words("a == b != c -> d"),
            ["a", "==", "b", "!=", "c", "->", "d"]
        );
        assert_eq!(words(r"'a\'b' c"), [r"'a\'b'", "c"]);
    }

    #[test]
    fn brackets_and_backslashes_continue_a_line() {
        let source = "f(\n  1,\n)\nif x \\\n  and y:\n    z\n";
        let (tokens, lines) = lex(source).unwrap();
        let first: Vec<_> = lines
            .iter()
            .map(|l| (&source[tokens[l.tokens.start].range.clone()], l.indent))
            .collect();
        assert_eq!(first, [("f", 0), ("if", 0), ("z", 4)]);
        assert_eq!(tokens.last().unwrap().line, 6);
    }

    #[test]
    fn what_does_not_close_names_its_line() {
        assert_eq!(lex("a\n'b"), Err(2));
        assert_eq!(lex("a\nf(\n1"), Err(2));
        assert_eq!(lex(")"), Err(1));
        assert_eq!(lex(&"f'{".repeat(100_000)), Err(1));
    }
}
