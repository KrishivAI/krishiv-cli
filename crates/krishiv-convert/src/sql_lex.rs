// SPDX-License-Identifier: Apache-2.0
//! Spark SQL text as tokens: enough to find clauses, never enough to change a query's meaning.

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A word: a keyword, a name or a number.
    Word,
    /// `` `name` ``.
    Quoted,
    /// `'text'` or `"text"`.
    Text,
    /// One character of punctuation.
    Symbol(u8),
}

#[derive(Debug, Clone)]
pub(crate) struct Token {
    pub kind: Kind,
    pub range: Range<usize>,
    pub line: usize,
}

/// Splits `sql` into tokens; comments and white space are left out. An unclosed quote or comment is an error,
/// with its line.
pub(crate) fn tokens(sql: &str) -> Result<Vec<Token>, usize> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let (mut at, mut line) = (0, 1);
    while let Some(&byte) = bytes.get(at) {
        let start = at;
        let kind = match byte {
            b'\n' => {
                line += 1;
                at += 1;
                continue;
            }
            _ if byte.is_ascii_whitespace() => {
                at += 1;
                continue;
            }
            b'-' if bytes.get(at + 1) == Some(&b'-') => {
                at += until(bytes, at, b'\n');
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at = comment_end(bytes, at).ok_or(line)?;
                line += lines(bytes, start..at);
                continue;
            }
            b'\'' | b'"' | b'`' => {
                at = quote_end(bytes, at, byte).ok_or(line)?;
                if byte == b'`' {
                    Kind::Quoted
                } else {
                    Kind::Text
                }
            }
            _ if is_word(byte) => {
                while bytes.get(at).is_some_and(|&b| is_word(b)) {
                    at += 1;
                }
                Kind::Word
            }
            _ => {
                at += 1;
                Kind::Symbol(byte)
            }
        };
        out.push(Token {
            kind,
            range: start..at,
            line,
        });
        line += lines(bytes, start..at);
    }
    Ok(out)
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

fn until(bytes: &[u8], from: usize, end: u8) -> usize {
    let rest = bytes.get(from..).unwrap_or_default();
    rest.iter().position(|&b| b == end).unwrap_or(rest.len())
}

fn lines(bytes: &[u8], range: Range<usize>) -> usize {
    let text = bytes.get(range).unwrap_or_default();
    text.iter().fold(0, |n, &b| n + usize::from(b == b'\n'))
}

/// Spark's bracketed comments nest.
fn comment_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    let mut depth = 0;
    loop {
        match (bytes.get(at)?, bytes.get(at + 1)?) {
            (b'/', b'*') => depth += 1,
            (b'*', b'/') => depth -= 1,
            _ => {
                at += 1;
                continue;
            }
        }
        at += 2;
        if depth == 0 {
            return Some(at);
        }
    }
}

/// The end of a quoted run. `''` reads as two runs side by side, which is the same text for our purpose. In a name,
/// two backticks are one that belongs to it.
fn quote_end(bytes: &[u8], start: usize, quote: u8) -> Option<usize> {
    let mut at = start + 1;
    loop {
        match *bytes.get(at)? {
            b'\\' if quote != b'`' => at += 2,
            b'`' if quote == b'`' && bytes.get(at + 1) == Some(&b'`') => at += 2,
            b if b == quote => return Some(at + 1),
            _ => at += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, tokens};

    fn words(sql: &str) -> Vec<(&str, usize)> {
        let found = tokens(sql).unwrap_or_else(|line| unreachable!("line {line}"));
        found.into_iter().map(|t| (&sql[t.range], t.line)).collect()
    }

    #[test]
    fn comments_and_quotes_hide_what_is_in_them() {
        let sql = "a -- x;\n/* b /* c */\n ; */ 'd;''e\\'' `f;`\n\"g\nh\" é1;";
        assert_eq!(
            words(sql),
            [
                ("a", 1),
                ("'d;'", 3),
                ("'e\\''", 3),
                ("`f;`", 3),
                ("\"g\nh\"", 4),
                ("é1", 5),
                (";", 5)
            ]
        );
    }

    #[test]
    fn an_open_quote_or_comment_names_its_line() {
        assert_eq!(tokens("a\n'b").err(), Some(2));
        assert_eq!(tokens("/* /* */").err(), Some(1));
        assert_eq!(tokens("a\n'b\\").err(), Some(2));
        assert!(matches!(
            tokens("=").as_deref(),
            Ok([t]) if t.kind == Kind::Symbol(b'=')
        ));
    }
}
