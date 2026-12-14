// SPDX-License-Identifier: Apache-2.0
//! Splits a SQL file into its statements, as Spark's grammar reads strings, comments and quoted names.
//!
//! Two rare texts are read differently. A `r` after a letter outside ASCII starts a raw string here, where Spark sees
//! the end of a name. And `--` in a name with a scheme (`scheme://a--b`) starts a comment here.

/// The statements of a script, without the `;` between them. A part with only comments is not one. A script that
/// starts with `BEGIN` is one compound statement up to the end of the file. Spark takes no label before that `BEGIN`; a
/// script with one is kept whole too, so that Spark's error is about the label.
///
/// # Errors
///
/// What is not closed at the end of the file.
pub(crate) fn split(script: &str) -> Result<Vec<String>, &'static str> {
    let script = script.trim_start_matches('\u{feff}');
    let bytes = script.as_bytes();
    let at = |i: usize| bytes.get(i).copied();
    let mut statements = Vec::new();
    let (mut start, mut i, mut has_code) = (0, 0, false);
    let mut push = |part: &str, has_code: bool| {
        if has_code {
            statements.push(part.trim().to_owned());
        }
    };
    while let Some(byte) = at(i) {
        match byte {
            b';' => {
                push(script.get(start..i).unwrap_or_default(), has_code);
                (start, has_code) = (i + 1, false);
                i += 1;
                continue;
            }
            b'-' if at(i + 1) == Some(b'-') => {
                i = line_comment(bytes, i + 2);
                continue;
            }
            b'/' if at(i + 1) == Some(b'*') => {
                i = block_comment(bytes, i + 2).ok_or("a `/*` comment is not closed")?;
                continue;
            }
            _ if byte.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            b'\'' | b'"' => {
                i = string(bytes, i + 1, byte, is_raw(bytes, i)).ok_or("a string is not closed")?;
            }
            b'`' => {
                i = find(bytes, i + 1, b"`").ok_or("a name in backticks is not closed")?;
            }
            b'$' => {
                i = match dollar_tag(bytes, i) {
                    Some(tag) => {
                        find(bytes, i + tag.len(), tag).ok_or("a `$$` string is not closed")?
                    }
                    None => i + 1,
                };
            }
            _ if !has_code && is_compound(script.get(i..).unwrap_or_default()) => {
                push(script.get(start..).unwrap_or_default(), true);
                return Ok(statements);
            }
            _ => i += 1,
        }
        has_code = true;
    }
    push(script.get(start..).unwrap_or_default(), has_code);
    Ok(statements)
}

/// The end of a `--` comment: the end of the line, or of a later one when `\` comes right before the line break.
fn line_comment(bytes: &[u8], mut i: usize) -> usize {
    while let Some(byte) = bytes.get(i) {
        i += 1;
        match byte {
            b'\\' if bytes.get(i) == Some(&b'\n') => i += 1,
            b'\n' | b'\r' => break,
            _ => {}
        }
    }
    i
}

/// The end of a `/* */` comment, which may hold others.
fn block_comment(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 1_usize;
    while depth > 0 {
        match (bytes.get(i)?, bytes.get(i + 1)) {
            (b'*', Some(b'/')) => {
                depth -= 1;
                i += 2;
            }
            (b'/', Some(b'*')) => {
                depth += 1;
                i += 2;
            }
            _ => i += 1,
        }
    }
    Some(i)
}

/// The end of a string. A doubled quote ends one string and starts the next, which comes to the same.
fn string(bytes: &[u8], mut i: usize, quote: u8, raw: bool) -> Option<usize> {
    loop {
        match *bytes.get(i)? {
            b'\\' if !raw => i += 2,
            byte if byte == quote => return Some(i + 1),
            _ => i += 1,
        }
    }
}

/// Whether the quote at `i` starts a raw string, `r'...'`, in which `\` is a plain character.
fn is_raw(bytes: &[u8], i: usize) -> bool {
    let before = |n: usize| i.checked_sub(n).and_then(|at| bytes.get(at));
    matches!(before(1), Some(b'r' | b'R'))
        && !before(2).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// The `$$` or `$word$` that starts at `i`.
fn dollar_tag(bytes: &[u8], i: usize) -> Option<&[u8]> {
    let rest = bytes.get(i + 1..)?;
    let letters = rest.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    (rest.get(letters) == Some(&b'$')).then(|| bytes.get(i..i + letters + 2))?
}

/// The place after the next `needle`.
fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let found = bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)?;
    Some(from + found + needle.len())
}

/// Whether a statement that starts here is `BEGIN ...` or `label: BEGIN ...`.
fn is_compound(rest: &str) -> bool {
    let word = |text: &str| {
        let end = text.find(|c: char| !c.is_alphanumeric() && c != '_');
        end.unwrap_or(text.len())
    };
    let begins = |text: &str| {
        text.get(..word(text))
            .is_some_and(|w| w.eq_ignore_ascii_case("begin"))
    };
    let labelled = rest
        .get(word(rest)..)
        .and_then(|after| after.trim_start().strip_prefix(':'))
        .is_some_and(|after| begins(after.trim_start()));
    begins(rest) || labelled
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn statements_end_at_a_semicolon_that_is_code() {
        for (script, statements) in [
            ("SELECT 1", &["SELECT 1"][..]),
            ("SELECT 1;\nSELECT 2;\n", &["SELECT 1", "SELECT 2"]),
            (";; \n-- nothing\n;/* none */", &[]),
            ("SELECT ';', \";\", `a;b`", &["SELECT ';', \";\", `a;b`"]),
            ("SELECT 'a''b;', 1; x", &["SELECT 'a''b;', 1", "x"]),
            (r"SELECT 'it\';s'; x", &[r"SELECT 'it\';s'", "x"]),
            (r"SELECT r'\'; x", &[r"SELECT r'\'", "x"]),
            // `r` ends a name here, so the string is not raw.
            (r"SELECT bar'\';'; x", &[r"SELECT bar'\';'", "x"]),
            ("a -- b;c\n d; e", &["a -- b;c\n d", "e"]),
            ("a -- b \\\n; c\n; d", &["a -- b \\\n; c", "d"]),
            ("a /* ; /* ; */ ; */ b; c", &["a /* ; /* ; */ ; */ b", "c"]),
            ("a $$ ; $$; $x$ ; $$ $x$", &["a $$ ; $$", "$x$ ; $$ $x$"]),
            ("a $ b; c", &["a $ b", "c"]),
            ("\u{feff}SELECT 'å;'; ö", &["SELECT 'å;'", "ö"]),
        ] {
            assert_eq!(
                split(script).as_deref(),
                Ok(statements
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect::<Vec<_>>())
                .as_deref(),
                "{script}"
            );
        }
    }

    #[test]
    fn a_compound_statement_is_one() {
        for script in ["BEGIN a; b; END;", "lbl : begin\n a; END lbl"] {
            assert_eq!(split(script), Ok(vec![script.to_owned()]));
        }
        let mixed = split("SET x = 1; BEGIN a; b; END");
        assert_eq!(
            mixed,
            Ok(vec!["SET x = 1".into(), "BEGIN a; b; END".into()])
        );
        assert_eq!(split("beginning; x").map(|s| s.len()), Ok(2));
    }

    #[test]
    fn what_is_not_closed_is_refused() {
        for script in [
            "SELECT 'a;",
            "SELECT \"a",
            "SELECT `a",
            "/* /* */",
            "$$ a",
            "'\\",
        ] {
            assert!(split(script).is_err(), "{script}");
        }
    }
}
