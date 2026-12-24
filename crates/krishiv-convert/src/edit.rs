// SPDX-License-Identifier: Apache-2.0
//! Changes to a source text, collected by byte range and applied at once, so that everything a rule does not
//! touch (comments, layout, the user's own code) stays as it was.

use std::{cmp::Reverse, ops::Range};

#[derive(Debug, Default)]
pub(crate) struct Edits(Vec<(Range<usize>, String)>);

impl Edits {
    pub(crate) fn replace(&mut self, range: Range<usize>, with: impl Into<String>) {
        self.0.push((range, with.into()));
    }

    pub(crate) fn delete(&mut self, range: Range<usize>) {
        self.replace(range, "");
    }

    pub(crate) fn insert(&mut self, at: usize, text: impl Into<String>) {
        self.replace(at..at, text);
    }

    /// How many edits there are, for [`Edits::truncate`].
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// Drops the edits made since there were `len` of them.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }

    /// Applies the edits in source order. An edit inside a range that another edit already replaced is dropped:
    /// the text it was for is gone.
    pub(crate) fn apply(mut self, source: &str) -> String {
        // At one place: insertions, then the longest edit.
        self.0
            .sort_by_key(|(range, _)| (range.start, !range.is_empty(), Reverse(range.end)));
        let mut out = String::with_capacity(source.len());
        let mut at = 0;
        for (range, with) in self.0 {
            if range.start < at {
                continue;
            }
            out.push_str(source.get(at..range.start).unwrap_or_default());
            out.push_str(&with);
            at = range.end;
        }
        out.push_str(source.get(at..).unwrap_or_default());
        out
    }

    /// Deletes the item at `index` of a comma-separated list, with one of its commas. `gone` lists every index
    /// that is being deleted, so that a list that loses its last items does not keep a comma before the bracket.
    pub(crate) fn delete_item(&mut self, items: &[Range<usize>], index: usize, gone: &[usize]) {
        let Some(item) = items.get(index) else { return };
        let kept_after = (index + 1..items.len()).any(|i| !gone.contains(&i));
        let next = items.get(index + 1);
        match (next, kept_after) {
            // `a, b` -> `b`: up to where the next item starts.
            (Some(next), true) => self.delete(item.start..next.start),
            // Nothing is kept after it: from the end of the item before, so its comma goes too.
            _ => match index.checked_sub(1).and_then(|i| items.get(i)) {
                Some(before) => self.delete(before.end..item.end),
                None => self.delete(item.clone()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Edits;

    fn without(gone: &[usize]) -> String {
        let text = "f(a, b, c)";
        let items = [2..3, 5..6, 8..9];
        let mut edits = Edits::default();
        for &i in gone {
            edits.delete_item(&items, i, gone);
        }
        edits.apply(text)
    }

    #[test]
    fn a_list_keeps_its_commas_right_whatever_is_deleted() {
        for (gone, left) in [
            (&[0][..], "f(b, c)"),
            (&[1], "f(a, c)"),
            (&[2], "f(a, b)"),
            (&[0, 1], "f(c)"),
            (&[0, 2], "f(b)"),
            (&[1, 2], "f(a)"),
            (&[0, 1, 2], "f()"),
        ] {
            assert_eq!(without(gone), left, "{gone:?}");
        }
    }

    #[test]
    fn edits_apply_in_source_order_and_an_edit_in_deleted_text_is_dropped() {
        let mut edits = Edits::default();
        edits.replace(6..11, "there");
        edits.insert(0, "> ");
        edits.delete(6..7);
        edits.replace(7..8, "x");
        assert_eq!(edits.apply("hello world"), "> hello there");
    }
}
