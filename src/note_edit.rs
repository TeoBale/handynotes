use std::ops::Range;

use gpui_kit::component::input::{EditorState, Rope, RopeExt};
use gpui_kit::{ClipboardItem, Context, EntityInputHandler, Window};

const LINE_CLIPBOARD_METADATA: &str = "local.handynotes.desktop/whole-line";

pub(crate) fn line_ending(text: &Rope, row: usize) -> &'static str {
    let Some(newline) = text.line_start_offset(row + 1).checked_sub(1) else {
        return "\n";
    };
    let newline = if text.byte(newline) == b'\n' {
        newline
    } else if row > 0 {
        text.line_start_offset(row) - 1
    } else {
        return "\n";
    };
    if newline > 0 && text.byte(newline - 1) == b'\r' {
        "\r\n"
    } else {
        "\n"
    }
}

pub(crate) fn comment_offset(bytes: impl Iterator<Item = u8>) -> Option<usize> {
    let mut bytes = bytes.enumerate().peekable();
    // A whitespace boundary allows trailing comments without matching slashes in URLs.
    let mut at_boundary = true;
    while let Some((offset, byte)) = bytes.next() {
        if at_boundary && byte == b'/' && matches!(bytes.peek(), Some((_, b'/'))) {
            return Some(offset);
        }
        at_boundary = matches!(byte, b' ' | b'\t');
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TextEdit {
    pub(crate) range: Range<usize>,
    pub(crate) replacement: String,
    pub(crate) selection_after: Range<usize>,
}

pub(crate) fn expand_line_selection(text: &Rope, selection: Range<usize>) -> Range<usize> {
    let first = text.offset_to_point(selection.start).row;
    let last = text.offset_to_point(selection.end).row;
    text.line_start_offset(first)..text.line_start_offset(last + 1)
}

pub(crate) fn copy_line(text: &Rope, caret: usize) -> ClipboardItem {
    let row = text.offset_to_point(caret).row;
    let mut line = text
        .slice(text.line_start_offset(row)..text.line_start_offset(row + 1))
        .to_string();
    if row + 1 == text.lines_len() {
        line.push_str(line_ending(text, row));
    }
    ClipboardItem::new_string_with_metadata(line, LINE_CLIPBOARD_METADATA.into())
}

pub(crate) fn cut_line(text: &Rope, caret: usize) -> TextEdit {
    let row = text.offset_to_point(caret).row;
    let mut start = text.line_start_offset(row);
    if row > 0 && row + 1 == text.lines_len() {
        // The last line has no following newline, so remove the one before it.
        start -= line_ending(text, row - 1).len();
    }
    TextEdit {
        range: start..text.line_start_offset(row + 1),
        replacement: String::new(),
        selection_after: start..start,
    }
}

pub(crate) fn paste_line(text: &Rope, caret: usize, item: ClipboardItem) -> Option<TextEdit> {
    if item.metadata().map(String::as_str) != Some(LINE_CLIPBOARD_METADATA) {
        return None;
    }
    let replacement = item.text()?;
    let start = text.line_start_offset(text.offset_to_point(caret).row);
    let caret = caret + replacement.len();
    Some(TextEdit {
        range: start..start,
        replacement,
        selection_after: caret..caret,
    })
}

pub(crate) enum LineDirection {
    Up,
    Down,
}

pub(crate) struct LineMove {
    pub(crate) edit: TextEdit,
    first: Range<usize>,
    second: Range<usize>,
}

impl LineMove {
    pub(crate) fn new(
        text: &Rope,
        selection: Range<usize>,
        direction: LineDirection,
    ) -> Option<Self> {
        let first_selected = text.offset_to_point(selection.start).row;
        // A selection ending at the start of a line excludes that line.
        let last_byte = selection.end - usize::from(!selection.is_empty());
        let last_selected = text.offset_to_point(last_byte).row;
        let (first_row, split_row, last_row) = match direction {
            LineDirection::Up => (
                first_selected.checked_sub(1)?,
                first_selected,
                last_selected,
            ),
            LineDirection::Down if last_selected + 1 < text.lines_len() => {
                (first_selected, last_selected + 1, last_selected + 1)
            }
            LineDirection::Down => return None,
        };

        let start = text.line_start_offset(first_row);
        let split = text.line_start_offset(split_row);
        let end = text.line_start_offset(last_row + 1);
        let first = start..split - line_ending(text, split_row - 1).len();
        let last_content_end = if last_row + 1 < text.lines_len() {
            end - line_ending(text, last_row).len()
        } else {
            end
        };
        let second = split..last_content_end;
        let separator = text.slice(first.end..split);
        let replacement = format!(
            "{}{separator}{}",
            text.slice(second.clone()),
            text.slice(first.clone())
        );

        let new_first_start = start + second.len() + separator.len();
        let (selected, destination) = match direction {
            LineDirection::Up => (&second, start..new_first_start),
            LineDirection::Down => (&first, new_first_start..end),
        };
        let old_end = text.line_start_offset(last_selected + 1);
        let move_endpoint = |offset: usize| {
            if offset == old_end && old_end > selected.end {
                destination.end
            } else {
                (destination.start + (offset - selected.start)).min(destination.end)
            }
        };
        Some(Self {
            edit: TextEdit {
                range: start..last_content_end,
                replacement,
                selection_after: move_endpoint(selection.start)..move_endpoint(selection.end),
            },
            first,
            second,
        })
    }

    pub(crate) fn move_marker(&self, offset: usize) -> usize {
        if self.first.contains(&offset) {
            offset + (self.second.end - self.first.end)
        } else if self.second.contains(&offset) {
            offset - (self.second.start - self.first.start)
        } else {
            offset
        }
    }
}

impl TextEdit {
    pub(crate) fn apply_atomic(
        self,
        state: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let reversed = state.is_selection_reversed();
        state.set_selected_range(self.range, cx);
        state.replace(self.replacement, window, cx);
        state.set_selected_range_with_direction(self.selection_after, reversed, cx);
    }

    pub(crate) fn apply(
        self,
        state: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if !state.is_editable() {
            return;
        }

        let before = state.selected_range();
        let reversed = state.is_selection_reversed();
        let old_text = state.text().slice(self.range.clone());
        let changed = !old_text.bytes().eq(self.replacement.bytes());
        let cursor = if reversed { before.start } else { before.end };
        let insert_at_cursor = self.range.is_empty() && self.range.start == cursor;
        // GPUI can group an explicit insertion or a one-character rewrite with typing.
        let may_coalesce = changed
            && !insert_at_cursor
            && !self.replacement.contains(['\r', '\n'])
            && (self.range.is_empty()
                || (before.is_empty()
                    && before.end == self.range.end
                    && old_text.chars().count() == 1
                    && !old_text.chars().any(|ch| matches!(ch, '\r' | '\n'))));

        if changed {
            if state.marked_text_range(window, cx).is_some() {
                state.unmark_text(window, cx);
            }
            if insert_at_cursor {
                state.insert(self.replacement, window, cx);
            } else {
                if may_coalesce {
                    // Reapplying the real selection separates this command from prior typing.
                    state.set_selected_range_with_direction(before, reversed, cx);
                }
                let text = state.text();
                let utf16_range = text.offset_to_offset_utf16(self.range.start)
                    ..text.offset_to_offset_utf16(self.range.end);
                // The explicit range makes GPUI record the actual selection for Undo.
                state.replace_text_in_range(Some(utf16_range), &self.replacement, window, cx);
            }
        }

        if may_coalesce
            || state.selected_range() != self.selection_after
            || state.is_selection_reversed() != (reversed && !self.selection_after.is_empty())
        {
            state.set_selected_range_with_direction(self.selection_after, reversed, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_partial_and_whole_line_selections_through_eof() {
        let text = Rope::from("a\r\né🙂\nlast");
        let first = expand_line_selection(&text, 3..3);
        assert_eq!(text.slice(first.clone()).to_string(), "é🙂\n");
        let second = expand_line_selection(&text, first);
        assert_eq!(second, 3..text.len());
        assert_eq!(expand_line_selection(&text, second.clone()), second);
        assert_eq!(expand_line_selection(&text, 0..5), 0..10);
    }

    #[test]
    fn cuts_a_whole_line_and_handles_final_and_empty_lines() {
        for (original, caret, copied, remaining) in [
            ("top\r\n café\r\nlast", 7, " café\r\n", "top\r\nlast"),
            ("top\r\nlast", 8, "last\r\n", "top"),
            ("top\r\n", 5, "\r\n", "top"),
            ("only", 2, "only\n", ""),
        ] {
            let mut text = Rope::from(original);
            assert_eq!(copy_line(&text, caret).text().as_deref(), Some(copied));
            let edit = cut_line(&text, caret);
            assert_eq!(edit.selection_after, edit.range.start..edit.range.start);
            text.replace(edit.range, &edit.replacement);
            assert_eq!(text.to_string(), remaining);
        }
    }

    #[test]
    fn pastes_a_copied_line_above_the_caret_without_changing_its_column() {
        let mut text = Rope::from("café\nhello");
        let item = copy_line(&text, 2);
        let edit = paste_line(&text, 9, item).unwrap();
        text.replace(edit.range, &edit.replacement);
        assert_eq!(text.to_string(), "café\ncafé\nhello");
        assert_eq!(edit.selection_after, 15..15);
        assert!(paste_line(&text, 0, ClipboardItem::new_string("hello\n".into())).is_none());
    }

    fn move_lines(
        text: &str,
        selection: Range<usize>,
        direction: LineDirection,
    ) -> (String, Range<usize>) {
        let mut text = Rope::from(text);
        let edit = LineMove::new(&text, selection, direction).unwrap().edit;
        text.replace(edit.range, &edit.replacement);
        (text.to_string(), edit.selection_after)
    }

    #[test]
    fn moves_the_caret_with_its_line_in_both_directions() {
        let (text, caret) = move_lines("one\né🙂\nlast", 6..6, LineDirection::Down);
        assert_eq!(text, "one\nlast\né🙂");
        assert_eq!(caret, 11..11);
        let (text, caret) = move_lines(&text, caret, LineDirection::Up);
        assert_eq!(text, "one\né🙂\nlast");
        assert_eq!(caret, 6..6);
    }

    #[test]
    fn moves_selected_lines_and_respects_the_final_line_boundary() {
        let text = "top\r\nα\nβ\r\nbottom";
        let selection = 5..text.find("bottom").unwrap();
        let (up, moved) = move_lines(text, selection.clone(), LineDirection::Up);
        assert_eq!(up, "α\nβ\r\ntop\r\nbottom");
        assert_eq!(&up[moved], "α\nβ\r\n");

        let (down, moved) = move_lines(text, selection, LineDirection::Down);
        assert_eq!(down, "top\r\nbottom\r\nα\nβ");
        assert_eq!(&down[moved], "α\nβ");
    }

    #[test]
    fn handles_empty_lines_and_document_boundaries() {
        let text = Rope::from("first\nlast");
        assert!(LineMove::new(&text, 0..0, LineDirection::Up).is_none());
        assert!(LineMove::new(&text, 0..text.len(), LineDirection::Down).is_none());

        let (text, caret) = move_lines("first\r\n", 7..7, LineDirection::Up);
        assert_eq!(text, "\r\nfirst");
        assert_eq!(caret, 0..0);
    }
}
