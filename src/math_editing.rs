use std::{collections::VecDeque, ops::Range};

use gpui_kit::component::input::{InputEdit, Rope, RopeExt};

use crate::note_edit::{LineMove, TextEdit};
use crate::note_math::{ResultSpan, has_math, math_results};

const MAX_HISTORY: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryDirection {
    Undo,
    Redo,
}

struct Correction {
    uncorrected: Rope,
    corrected: Rope,
    selection_after: Range<usize>,
}

enum PendingEdit {
    Submission(usize),
    LineMove(Vec<usize>),
}

pub(crate) struct MathEditing {
    text: Rope,
    spans: Vec<ResultSpan>,
    corrections: VecDeque<Correction>,
    history_markers: VecDeque<(Rope, Vec<usize>)>,
    pending_edit: Option<(Rope, PendingEdit)>,
    replaying: bool,
}

impl MathEditing {
    pub(crate) fn new(text: Rope) -> Self {
        let spans = math_results(&text, &[], None)
            .into_iter()
            .map(|(span, _)| span)
            .collect();
        Self {
            text,
            spans,
            corrections: VecDeque::new(),
            history_markers: VecDeque::new(),
            pending_edit: None,
            replaying: false,
        }
    }

    pub(crate) fn blocks_typing(&self, selection: &Range<usize>, text: &str) -> bool {
        self.spans.iter().any(|span| {
            !span.contains_comment_edit(selection)
                && (selection.start > span.equals
                    || (!selection.is_empty() && selection.start == span.equals)
                    || (text == "=" && selection.start >= span.range.start))
                && selection.end <= span.line_end
                && !(selection == &(span.line_end..span.line_end)
                    && can_append_to_result(
                        &self.text.slice(span.range.end..span.line_end).to_string(),
                        text,
                    ))
        })
    }

    pub(crate) fn tracked_markers(&self) -> Vec<usize> {
        self.spans.iter().map(|span| span.equals).collect()
    }

    pub(crate) fn register_submission(&mut self, edit: &TextEdit) {
        if let Some(separator) = edit.replacement.find('=') {
            self.expect_edit(edit, PendingEdit::Submission(edit.range.start + separator));
        }
    }

    pub(crate) fn register_line_move(&mut self, movement: &LineMove) {
        let markers = self
            .spans
            .iter()
            .map(|span| movement.move_marker(span.equals))
            .collect();
        self.expect_edit(&movement.edit, PendingEdit::LineMove(markers));
    }

    fn expect_edit(&mut self, edit: &TextEdit, pending: PendingEdit) {
        let mut expected = self.text.clone();
        expected.replace(edit.range.clone(), &edit.replacement);
        self.pending_edit = (expected != self.text).then_some((expected, pending));
    }

    pub(crate) fn is_replaying(&self) -> bool {
        self.replaying
    }

    pub(crate) fn result_ranges(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.spans.iter().map(|span| {
            let value_start = span.equals + 1;
            let padding = self
                .text
                .slice(value_start..span.range.end)
                .bytes()
                .take_while(|byte| byte.is_ascii_whitespace())
                .count();
            value_start + padding..span.range.end
        })
    }

    pub(crate) fn begin_replay(&mut self) -> bool {
        if self.replaying || (self.spans.is_empty() && self.history_markers.is_empty()) {
            return false;
        }
        self.replaying = true;
        true
    }

    pub(crate) fn history_companion(
        &self,
        before: &Rope,
        after: &Rope,
        direction: HistoryDirection,
    ) -> Option<Range<usize>> {
        if before == after {
            return None;
        }
        self.corrections
            .iter()
            .rev()
            .find(|change| match direction {
                HistoryDirection::Undo => {
                    change.corrected == *before && change.uncorrected == *after
                }
                HistoryDirection::Redo => change.uncorrected == *after,
            })
            .map(|change| change.selection_after.clone())
    }

    pub(crate) fn finish_replay(&mut self, text: Rope) {
        self.replaying = false;
        let results = match self
            .history_markers
            .iter()
            .rev()
            .find(|(snapshot, _)| *snapshot == text)
        {
            Some((_, markers)) => math_results(&text, markers, Some(&[])),
            None => math_results(&text, &[], None),
        };
        self.spans = results.into_iter().map(|(span, _)| span).collect();
        self.text = text;
    }

    pub(crate) fn reconcile(
        &mut self,
        raw: &Rope,
        edits: &[(InputEdit, Rope)],
        selection: Range<usize>,
    ) -> Option<TextEdit> {
        if self.replaying
            || self.text == *raw
            || edits.last().is_none_or(|(_, snapshot)| snapshot != raw)
        {
            return None;
        }

        let pending = self
            .pending_edit
            .take()
            .filter(|(expected, _)| expected == raw)
            .map(|(_, pending)| pending);
        let incoming = raw.to_string();
        if self.spans.is_empty() && !has_math(&incoming) {
            self.text = raw.clone();
            return None;
        }
        let (mut accepted, markers, inserted) =
            if let Some(PendingEdit::LineMove(markers)) = pending {
                // Moving whole lines carries their result markers and bypasses protection
                // for edits inside a result.
                (incoming.clone(), markers, Vec::new())
            } else {
                let before = self.text.to_string();
                let changes = user_changes(&before, &incoming, edits)?;
                let (accepted, mut markers, inserted) =
                    apply_user_changes(&before, changes, &self.spans);
                if let Some(PendingEdit::Submission(marker)) = pending
                    && accepted == incoming
                {
                    markers.push(marker);
                }
                (accepted, markers, inserted)
            };
        let mut selection_after = selection.clone();
        if let Some((range, replacement)) = changed_text(&incoming, &accepted) {
            move_selection(&mut selection_after, &range, replacement.len());
        }

        let results = math_results(&Rope::from(accepted.as_str()), &markers, Some(&inserted));
        let mut shift = 0;
        self.spans = results
            .iter()
            .map(|(span, replacement)| {
                let start = span.range.start.saturating_add_signed(shift);
                let width = replacement.as_ref().map_or(span.range.len(), String::len);
                let equals = replacement
                    .as_ref()
                    .and_then(|suffix| suffix.find('='))
                    .map_or(span.equals.saturating_add_signed(shift), |separator| {
                        start + separator
                    });
                shift += width as isize - span.range.len() as isize;
                ResultSpan {
                    range: start..start + width,
                    equals,
                    line_end: span.line_end.saturating_add_signed(shift),
                    comment_body: span
                        .comment_body
                        .map(|start| start.saturating_add_signed(shift)),
                }
            })
            .collect();
        for (span, replacement) in results.into_iter().rev() {
            if let Some(replacement) = replacement {
                // The expression-side caret stays before any space added with the result.
                for offset in [&mut selection_after.start, &mut selection_after.end] {
                    if *offset >= span.range.end {
                        *offset = *offset - span.range.len() + replacement.len();
                    } else if *offset > span.equals {
                        *offset = span.range.start + replacement.len();
                    }
                }
                accepted.replace_range(span.range, &replacement);
            }
        }

        let change = changed_text(&incoming, &accepted);
        let mut final_text = raw.clone();
        if let Some((range, replacement)) = &change {
            final_text.replace(range.clone(), replacement);
            if self.corrections.len() == MAX_HISTORY {
                self.corrections.pop_front();
            }
            self.corrections.push_back(Correction {
                uncorrected: raw.clone(),
                corrected: final_text.clone(),
                selection_after: selection_after.clone(),
            });
        }
        self.text = final_text;
        if self.history_markers.len() == MAX_HISTORY {
            self.history_markers.pop_front();
        }
        self.history_markers
            .push_back((self.text.clone(), self.tracked_markers()));
        change.map(|(range, replacement)| TextEdit {
            range,
            replacement: replacement.to_owned(),
            selection_after,
        })
    }
}

fn user_changes(
    before: &str,
    incoming: &str,
    edits: &[(InputEdit, Rope)],
) -> Option<Vec<(Range<usize>, String)>> {
    let mut upper_bound = before.len();
    let mut changes = Vec::with_capacity(edits.len());
    // Native batches normally run from the highest offset down. IME
    // commits can report the whole document, so recover the changed range.
    for (edit, snapshot) in edits {
        if edit.old_end_byte > upper_bound
            || (edit.start_byte == 0 && edit.old_end_byte == before.len())
        {
            let (range, replacement) = changed_text(before, incoming)?;
            return Some(vec![(range, replacement.to_owned())]);
        }
        upper_bound = edit.start_byte;
        changes.push((
            edit.start_byte..edit.old_end_byte,
            snapshot
                .slice(edit.start_byte..edit.new_end_byte)
                .to_string(),
        ));
    }
    Some(changes)
}

fn apply_user_changes(
    before: &str,
    changes: Vec<(Range<usize>, String)>,
    spans: &[ResultSpan],
) -> (String, Vec<usize>, Vec<usize>) {
    let mut accepted = before.to_owned();
    let mut markers: Vec<_> = spans.iter().map(|span| span.equals).collect();
    let mut inserted = Vec::new();
    let mut applied_start = before.len();
    for (range, text) in changes {
        let Some((mut range, text)) = protect(before, range, &text, spans) else {
            continue;
        };
        if range.end > applied_start {
            if text.is_empty() && range.start < applied_start {
                range.end = applied_start;
            } else {
                continue;
            }
        }
        markers.retain_mut(|marker| {
            if range.contains(marker) {
                return false;
            }
            if *marker >= range.end {
                *marker = *marker - range.len() + text.len();
            }
            true
        });
        for marker in &mut inserted {
            *marker = *marker - range.len() + text.len();
        }
        inserted.extend(
            text.match_indices('=')
                .map(|(offset, _)| range.start + offset),
        );
        applied_start = range.start;
        accepted.replace_range(range, text);
    }
    (accepted, markers, inserted)
}

fn protect<'a>(
    before: &str,
    mut range: Range<usize>,
    text: &'a str,
    spans: &[ResultSpan],
) -> Option<(Range<usize>, &'a str)> {
    let first = spans.partition_point(|span| span.line_end < range.start);
    for span in &spans[first..] {
        if span.range.start > range.end {
            break;
        }
        if span.contains_comment_edit(&range) {
            continue;
        }
        if range.is_empty() && range.start >= span.range.start && text.starts_with(['\r', '\n']) {
            return Some((span.line_end..span.line_end, text));
        }
        if range == (span.line_end..span.line_end)
            && can_append_to_result(&before[span.range.end..span.line_end], text)
        {
            continue;
        }
        if range.is_empty() && range.start > span.equals {
            return None;
        }
        if !range.is_empty()
            && range.start >= span.equals
            && range.end <= span.line_end
            && !text.is_empty()
        {
            return None;
        }
        if range.start >= span.range.end
            && span.comment_body.is_some_and(|body| {
                let removes_comment =
                    text.is_empty() && range.start <= body - 2 && range.end == span.line_end;
                range.start < body && range.end <= span.line_end && !removes_comment
            })
        {
            // Preserve the separator and slashes that keep the comment outside the result.
            return None;
        }
        if range.start < span.range.end && range.end > span.equals {
            range.start = range.start.min(span.range.start);
            range.end = range.end.max(span.range.end);
        } else if range.start >= span.range.end
            && range.end > span.line_end
            && !before[range.end..].is_empty()
            && !before[range.end..].starts_with(['\r', '\n'])
            && !text.contains(['\r', '\n'])
        {
            return None;
        }
    }
    Some((range, text))
}

fn can_append_to_result(suffix: &str, text: &str) -> bool {
    if text.contains(['\r', '\n']) {
        return false;
    }
    let suffix = format!("{suffix}{text}");
    let rest = suffix
        .trim_start_matches([' ', '\t'])
        .strip_prefix(';')
        .unwrap_or(&suffix);
    let comment = rest.trim_start_matches([' ', '\t']);
    comment.is_empty()
        || (comment.len() < rest.len() && (comment == "/" || comment.starts_with("//")))
}

fn changed_text<'a>(before: &str, after: &'a str) -> Option<(Range<usize>, &'a str)> {
    let start: usize = before
        .chars()
        .zip(after.chars())
        .take_while(|(old, new)| old == new)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    if start == before.len() && start == after.len() {
        return None;
    }
    let tail: usize = before[start..]
        .chars()
        .rev()
        .zip(after[start..].chars().rev())
        .take_while(|(old, new)| old == new)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    Some((
        start..before.len() - tail,
        &after[start..after.len() - tail],
    ))
}

fn move_selection(selection: &mut Range<usize>, range: &Range<usize>, inserted: usize) {
    for offset in [&mut selection.start, &mut selection.end] {
        if *offset >= range.end {
            *offset = *offset - range.len() + inserted;
        } else if *offset > range.start {
            *offset = range.start + inserted;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::note_edit::LineDirection;

    fn input(
        math: &mut MathEditing,
        range: Range<usize>,
        replacement: &str,
    ) -> (Rope, Range<usize>) {
        let before = math.text.clone();
        let mut after = before.clone();
        after.replace(range.clone(), replacement);
        let new_end = range.start + replacement.len();
        let edit = InputEdit {
            start_byte: range.start,
            old_end_byte: range.end,
            new_end_byte: new_end,
            start_position: before.offset_to_point(range.start),
            old_end_position: before.offset_to_point(range.end),
            new_end_position: after.offset_to_point(new_end),
        };
        let mut selection = new_end..new_end;
        if let Some(edit) = math.reconcile(&after, &[(edit, after.clone())], selection.clone()) {
            after.replace(edit.range, &edit.replacement);
            selection = edit.selection_after;
        }
        assert_eq!(math.text, after);
        (after, selection)
    }

    #[test]
    fn recomputes_assigned_values_and_later_results_in_the_same_block() {
        let source = "math:\nn: 5 * 2 = 10\nn + 3 = 13\n;\n5 + 3 = 8\nmath:\n1 + 2 = 3";
        let mut math = MathEditing::new(Rope::from(source));
        let offset = source.find("5 *").unwrap();
        let (text, selection) = input(&mut math, offset..offset + 1, "25");
        assert_eq!(
            text.to_string(),
            "math:\nn: 25 * 2 = 50\nn + 3 = 53\n;\n5 + 3 = 8\nmath:\n1 + 2 = 3"
        );
        assert_eq!(selection, offset + 2..offset + 2);
    }

    #[test]
    fn recomputes_results_using_a_bare_assignment_without_rewriting_it() {
        let source = "test: 99\nmath:\ntest: 4\ntest * 2 = 8\n;\ntest: 100";
        let mut math = MathEditing::new(Rope::from(source));
        let value = source.find("4\n").unwrap();
        let (text, _) = input(&mut math, value..value + 1, "12");
        assert_eq!(
            text.to_string(),
            "test: 99\nmath:\ntest: 12\ntest * 2 = 24\n;\ntest: 100"
        );
        assert_eq!(math.result_ranges().count(), 1);
    }

    #[test]
    fn line_moves_keep_calculation_markers_and_recompute_results() {
        let mut math = MathEditing::new(Rope::from("math:\nx: 4\nx * 2 = 8"));
        let movement = LineMove::new(&math.text, 6..6, LineDirection::Down).unwrap();
        math.register_line_move(&movement);
        let (text, _) = input(&mut math, movement.edit.range, &movement.edit.replacement);
        assert_eq!(text.to_string(), "math:\nx * 2 = n/a\nx: 4");
        assert_eq!(math.result_ranges().count(), 1);

        let caret = text.line_start_offset(2);
        let movement = LineMove::new(&text, caret..caret, LineDirection::Up).unwrap();
        math.register_line_move(&movement);
        let (text, _) = input(&mut math, movement.edit.range, &movement.edit.replacement);
        assert_eq!(text.to_string(), "math:\nx: 4\nx * 2 = 8");
    }

    #[test]
    fn keeps_activation_when_expression_is_temporarily_invalid() {
        let source = "math:\n5 + 3 = 8";
        let mut math = MathEditing::new(Rope::from(source));
        let offset = source.find('3').unwrap();
        let (text, selection) = input(&mut math, offset..offset + 1, "");
        assert_eq!(text.to_string(), "math:\n5 +  = n/a");
        let caret = selection.start.min("math:\n5 +".len());
        let (text, _) = input(&mut math, caret..caret, " 4");
        assert_eq!(text.to_string(), "math:\n5 + 4  = 9");
    }

    #[test]
    fn extends_an_expression_at_the_equals_sign_without_moving_into_the_result() {
        let source = "math:\n5 + 3 = 8";
        let mut math = MathEditing::new(Rope::from(source));
        let equals = source.find('=').unwrap();
        let mut selection = equals..equals;
        assert!(math.blocks_typing(&selection, "="));
        for character in ["*", " ", "2", "0"] {
            assert!(!math.blocks_typing(&selection, character));
            let caret = selection.start + character.len();
            let (_, after) = input(&mut math, selection, character);
            assert_eq!(after, caret..caret);
            selection = after;
        }
        assert_eq!(math.text.to_string(), "math:\n5 + 3 * 20 = 65");
        let equals = math.spans[0].equals;
        assert!(math.blocks_typing(&(equals + 1..equals + 1), "9"));
        let (text, _) = input(&mut math, equals - 2..equals, "1 ");
        assert_eq!(text.to_string(), "math:\n5 + 3 * 21 = 68");
    }

    #[test]
    fn adds_unavailable_results_for_pasted_calculations_only_inside_math_blocks() {
        let mut math = MathEditing::new(Rope::default());
        let (text, _) = input(
            &mut math,
            0..0,
            "math:\n12 usd in eur * 3 =\nFollow up =\n;\n1 / 0 =",
        );
        assert_eq!(
            text.to_string(),
            "math:\n12 usd in eur * 3 = n/a\nFollow up =\n;\n1 / 0 ="
        );
    }

    #[test]
    fn highlights_the_value_after_each_recalculation() {
        let original = Rope::from("Math:\n5 * 3 = 15;\nPlain = text");
        let mut math = MathEditing::new(original);
        let highlighted = |math: &MathEditing| {
            math.result_ranges()
                .map(|range| math.text.slice(range).to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(highlighted(&math), ["15"]);
        input(&mut math, 6..7, "50");
        assert_eq!(highlighted(&math), ["150"]);
    }

    #[test]
    fn deletes_the_whole_result_from_any_position_including_currency_symbols() {
        let source = "math:\n5 eur * 2 = 10€\nplain text";
        for part in ["=", "1", "0", "€"] {
            let mut math = MathEditing::new(Rope::from(source));
            let offset = source.find(part).unwrap();
            let (text, selection) = input(&mut math, offset..offset + part.len(), "");
            assert_eq!(text.to_string(), "math:\n5 eur * 2\nplain text");
            let end = "math:\n5 eur * 2".len();
            assert_eq!(selection, end..end);
        }
    }

    #[test]
    fn protects_the_result_and_comment_delimiter_but_allows_comment_edits() {
        let source = "math:\n5 + 3 = 8  // legacy comment\nplain text";
        let result = source.find('8').unwrap();
        let comment = source.find(" legacy").unwrap();
        let end = source.find("\nplain").unwrap();
        let mut math = MathEditing::new(Rope::from(source));
        assert!(math.blocks_typing(&(result..result), "9"));
        assert!(math.blocks_typing(&(result + 1..result + 1), "9"));
        assert!(!math.blocks_typing(&(end..end), "!"));
        assert!(!math.blocks_typing(&(comment..end), "="));
        for (range, replacement) in [
            (result..result + 1, "9"),
            (result + 1..result + 1, "9"),
            (comment - 1..comment, ""),
            (result + 1..comment - 2, ""),
            (end..end + 1, ""),
        ] {
            let (text, _) = input(&mut math, range, replacement);
            assert_eq!(text.to_string(), source);
        }
        let (text, selection) = input(&mut math, result..result, "\n");
        assert_eq!(text.to_string(), source.replace("\nplain", "\n\nplain"));
        assert_eq!(selection, end + 1..end + 1);

        let mut math = MathEditing::new(Rope::from(source));
        let (text, _) = input(&mut math, comment..end, " updated café");
        assert_eq!(
            text.to_string(),
            source.replace(" legacy comment", " updated café")
        );
        let end = text.to_string().find("\nplain").unwrap();
        let (text, _) = input(&mut math, end..end, "!");
        assert_eq!(
            text.to_string(),
            source.replace(" legacy comment", " updated café!")
        );
        let (text, _) = input(&mut math, comment..end + 1, "");
        assert_eq!(text.to_string(), source.replace(" legacy comment", ""));
        {
            let mut results = math.result_ranges();
            assert_eq!(results.next(), Some(result..result + 1));
            assert_eq!(results.next(), None);
        }
        let (text, _) = input(&mut math, result..result + 1, "");
        assert_eq!(text.to_string(), "math:\n5 + 3  //\nplain text");
    }

    #[test]
    fn starts_comments_after_results_by_typing_or_pasting() {
        for source in ["math:\n5 + 3 = 8", "  Math: 5 + 3 = 8 ;"] {
            let mut math = MathEditing::new(Rope::from(source));
            let mut caret = source.len();
            for key in [" ", "/", "/", " ", "c", "a", "f", "é"] {
                assert!(!math.blocks_typing(&(caret..caret), key));
                let (_, selection) = input(&mut math, caret..caret, key);
                caret += key.len();
                assert_eq!(selection, caret..caret);
                assert_eq!(math.result_ranges().count(), 1);
            }
            let expected = format!("{source} // café");
            assert_eq!(math.text.to_string(), expected);

            let mut math = MathEditing::new(Rope::from(source));
            let end = source.len();
            assert!(math.blocks_typing(&(end..end), "9"));
            let (text, _) = input(&mut math, end..end, "9");
            assert_eq!(text.to_string(), source);
            let (text, _) = input(&mut math, end..end, " // café");
            assert_eq!(text.to_string(), expected);

            let start = source.find('5').unwrap();
            let (text, _) = input(&mut math, start..start + 1, "16");
            assert_eq!(
                text.to_string(),
                expected.replace("5 + 3 = 8", "16 + 3 = 19")
            );
        }
    }

    #[test]
    fn completes_pasted_inline_math_and_allows_typing_a_terminator() {
        let source = "math: 4 * 2 =";
        let mut math = MathEditing::new(Rope::default());
        let (text, selection) = input(&mut math, 0..0, source);
        assert_eq!(text.to_string(), "math: 4 * 2 = 8");
        assert!(!math.blocks_typing(&selection, ";"));
        let (text, _) = input(&mut math, selection, ";");
        assert_eq!(text.to_string(), "math: 4 * 2 = 8;");

        let mut math = MathEditing::new(Rope::default());
        let (text, _) = input(&mut math, 0..0, "math: 4 * 2 = ;\n5 + 3 =");
        assert_eq!(text.to_string(), "math: 4 * 2 = 8 ;\n5 + 3 =");

        let end = text.len();
        let (text, _) = input(&mut math, end..end, "\nmath: floor pi = ;");
        assert!(text.to_string().ends_with("math: floor pi = 3 ;"));
    }

    #[test]
    fn allows_removing_the_whole_comment_or_terminator() {
        let source = "math:\n5 + 3 = 8  // old comment";
        let range = source.find("//").unwrap()..source.len();
        let mut math = MathEditing::new(Rope::from(source));
        let (text, _) = input(&mut math, range, "");
        assert_eq!(text.to_string(), "math:\n5 + 3 = 8  ");
        assert_eq!(math.result_ranges().count(), 1);

        let source = "math:\n5 + 3 = 8;";
        let mut math = MathEditing::new(Rope::from(source));
        let (text, _) = input(&mut math, source.len() - 1..source.len(), "");
        assert_eq!(text.to_string(), "math:\n5 + 3 = 8");
        assert_eq!(math.result_ranges().count(), 1);
    }

    #[test]
    fn unrelated_recalculation_leaves_saved_unsubmitted_rows_untracked() {
        let source = "math:\nx: 2 = 2\nx + 3 = 6\n2026 =";
        let mut math = MathEditing::new(Rope::from(source));
        let offset = source.find("2 =").unwrap();
        let (text, _) = input(&mut math, offset..offset + 1, "3");
        assert_eq!(text.to_string(), "math:\nx: 3 = 3\nx + 3 = 6\n2026 =");
        assert_eq!(math.result_ranges().count(), 1);
        let (text, _) = input(&mut math, offset..offset + 1, "4");
        assert_eq!(text.to_string(), "math:\nx: 4 = 4\nx + 3 = 6\n2026 =");
        assert_eq!(math.result_ranges().count(), 1);
    }

    #[test]
    fn keeps_mismatched_answers_editable_when_opened_or_pasted() {
        let source = "math:\n2026 = project kickoff\n2026 = n/a\n;\nAgenda";
        for paste in [false, true] {
            let mut math = MathEditing::new(if paste {
                Rope::default()
            } else {
                Rope::from(source)
            });
            if paste {
                input(&mut math, 0..0, source);
            }
            assert!(math.result_ranges().next().is_none());
            let (text, _) = input(&mut math, source.len()..source.len(), "!");
            assert_eq!(text.to_string(), format!("{source}!"));
            let prose = source.find("project").unwrap();
            assert!(!math.blocks_typing(&(prose..prose), "a"));
            let (text, _) = input(&mut math, prose..prose, "our ");
            assert_eq!(
                text.to_string(),
                format!("{}!", source.replace("project", "our project"))
            );
        }
    }

    #[test]
    fn explicitly_submitting_a_mismatched_answer_activates_dependent_updates() {
        use crate::note_math::{MathTrigger, math_edit};

        let source = "math:\nx: 5 * 2 = estimate // draft\nx + 3";
        let mut math = MathEditing::new(Rope::from(source));
        let equals = source.find('=').unwrap();
        let edit = math_edit(
            &math.text,
            equals..equals,
            MathTrigger::Equals,
            &math.tracked_markers(),
        )
        .unwrap();
        math.register_submission(&edit);
        let (text, _) = input(&mut math, edit.range, &edit.replacement);
        assert_eq!(text.to_string(), "math:\nx: 5 * 2 = 10 // draft\nx + 3");
        let end = text.len();
        let edit = math_edit(
            &text,
            end..end,
            MathTrigger::Equals,
            &math.tracked_markers(),
        )
        .unwrap();
        math.register_submission(&edit);
        let (text, _) = input(&mut math, edit.range, &edit.replacement);
        assert_eq!(
            text.to_string(),
            "math:\nx: 5 * 2 = 10 // draft\nx + 3 = 13"
        );

        let offset = source.find('5').unwrap();
        let (text, _) = input(&mut math, offset..offset + 1, "8");
        assert_eq!(
            text.to_string(),
            "math:\nx: 8 * 2 = 16 // draft\nx + 3 = 19"
        );
    }

    #[test]
    fn restores_tracking_for_an_invalid_expression_through_undo_and_redo() {
        use crate::note_math::{MathTrigger, math_edit};

        let starting = Rope::from("math:\npi");
        let mut math = MathEditing::new(starting.clone());
        let end = starting.len();
        let edit = math_edit(&starting, end..end, MathTrigger::Equals, &[]).unwrap();
        math.register_submission(&edit);
        let (valid, _) = input(&mut math, edit.range, &edit.replacement);
        let expression = "math:\n".len()..end;
        let (invalid, _) = input(&mut math, expression.clone(), "bogus");
        assert_eq!(invalid.to_string(), "math:\nbogus = n/a");

        assert!(math.begin_replay());
        math.finish_replay(valid.clone());
        assert_eq!(math.result_ranges().count(), 1);
        assert!(math.begin_replay());
        math.finish_replay(invalid);
        assert_eq!(math.result_ranges().count(), 1);

        let (text, _) = input(
            &mut math,
            expression.start..expression.start + "bogus".len(),
            "pi",
        );
        assert_eq!(text, valid);
    }

    #[test]
    fn identifies_the_extra_native_history_step_for_recalculation() {
        let original = Rope::from("math:\n5 + 3 = 8");
        let mut math = MathEditing::new(original.clone());
        let offset = "math:\n".len();
        let (corrected, selection) = input(&mut math, offset..offset + 1, "6");
        let raw = Rope::from("math:\n6 + 3 = 8");
        assert_eq!(
            math.history_companion(&corrected, &raw, HistoryDirection::Undo),
            Some(selection.clone())
        );
        assert_eq!(
            math.history_companion(&original, &raw, HistoryDirection::Redo),
            Some(selection)
        );
        assert_eq!(
            math.history_companion(&original, &corrected, HistoryDirection::Redo),
            None
        );
    }
}
