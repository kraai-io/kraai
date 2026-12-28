use super::super::wrapped_lines::wrap;
use super::*;
use crate::components::normalized_byte_len;
use unicode_segmentation::UnicodeSegmentation;

const PIECES: &[&str] = &[
    "a",
    "word ",
    "   ",
    "\n",
    "\n\n",
    "\t",
    "\r",
    "\r\n",
    "\u{7}",
    "你",
    "好吗 ",
    "e\u{301}",
    "\u{301}",
    "\u{200d}",
    "👩‍💻",
    "🇩",
    "🇩🇪",
    "\u{a0}",
    "\u{3000}",
    "[Image #1]",
    "a-much-longer-word-that-never-fits-on-one-row",
    "several words that wrap over a few rows\n",
];

struct Row {
    start: usize,
    end: usize,
    rendered_end: usize,
}

struct WholeText<'a> {
    source: &'a str,
    text: String,
    rows: Vec<Row>,
    row: usize,
    column: usize,
}

impl<'a> WholeText<'a> {
    fn new(source: &'a str, cursor: usize, width: u16) -> Self {
        let width = usize::from(width.saturating_sub(2));
        let text = normalize_terminal_text(source).into_owned();
        let mut rows = Vec::new();
        let mut start = 0;
        if width == 0 {
            rows.push(Row {
                start: 0,
                end: 0,
                rendered_end: 0,
            });
        } else {
            for line in text.split('\n') {
                rows.extend(wrap(line, width).into_iter().map(|row| Row {
                    start: start + row.start,
                    end: start + row.end,
                    rendered_end: start + row.rendered_end,
                }));
                start += line.len() + 1;
            }
        }
        let cursor: usize = source[..source.floor_char_boundary(cursor)]
            .chars()
            .map(normalized_byte_len)
            .sum();
        let (row, column) = rows
            .iter()
            .position(|row| {
                (row.start..row.end).contains(&cursor)
                    || cursor == row.end && [row.start, row.end].contains(&row.rendered_end)
            })
            .map_or((0, 0), |index| {
                let row = &rows[index];
                let before = &text[row.start..cursor.min(row.rendered_end)];
                (index, display_width(before))
            });
        Self {
            source,
            text,
            rows,
            row,
            column,
        }
    }

    fn cursor_in(&self, row: usize) -> Option<usize> {
        let row = self.rows.get(row)?;
        let mut end = row.start;
        let mut width = 0;
        for grapheme in self.text[row.start..row.rendered_end].graphemes(true) {
            width += display_width(grapheme);
            if width > self.column {
                break;
            }
            end += grapheme.len();
            if width == self.column {
                break;
            }
        }
        (0..=self.source.len())
            .filter(|offset| self.source.is_char_boundary(*offset))
            .find(|offset| normalize_terminal_text(&self.source[..*offset]).len() >= end)
    }

    fn first_visible(&self, area: Rect) -> usize {
        let visible = usize::from(area.height.saturating_sub(2).max(1));
        self.row.saturating_sub(visible - 1)
    }

    fn cursor_position(&self, area: Rect) -> (u16, u16) {
        let row = (self.row - self.first_visible(area)) as u16;
        (
            (area.x + 1 + self.column as u16).min(area.right() - 1),
            (area.y + 1.min(area.height - 1) + row).min(area.bottom() - 1),
        )
    }

    fn drawn(&self, area: Rect, prefix_len: usize) -> Buffer {
        let mut buffer = Buffer::empty(area);
        buffer.set_style(area, INPUT_STYLE);
        if area.width <= 2 {
            return buffer;
        }
        let visible = usize::from(area.height.saturating_sub(2).max(1));
        let rows = self
            .rows
            .iter()
            .skip(self.first_visible(area))
            .take(visible);
        for (y, row) in (area.y + 1.min(area.height - 1)..).zip(rows) {
            let width = usize::from(area.width - 2);
            let text = &self.text[row.start..row.rendered_end];
            buffer.set_stringn(area.x + 1, y, text, width, INPUT_STYLE);
            if row.start < prefix_len {
                let prefix = &self.text[row.start..row.rendered_end.min(prefix_len)];
                let style = INPUT_STYLE.fg(crate::theme::ACCENT);
                buffer.set_stringn(area.x + 1, y, prefix, width, style);
            }
        }
        buffer
    }
}

fn assert_matches_whole_text(text: &str, cursor: usize, area: Rect, wrapped: &WrappedLines) {
    let whole = WholeText::new(text, cursor, area.width);
    let input = || TextInput::new(text, cursor, wrapped);
    let context = format!("{text:?} at {cursor} in {area:?}");
    let height = whole.rows.len().min(8) as u16 + 2;
    assert_eq!(input().get_height(area.width), height, "{context}");
    let position = input().get_cursor_position(area);
    assert_eq!(position, whole.cursor_position(area), "{context}");
    let above = whole
        .row
        .checked_sub(1)
        .and_then(|row| whole.cursor_in(row));
    assert_eq!(input().cursor_above(area.width), above, "{context}");
    let below = whole.cursor_in(whole.row + 1);
    assert_eq!(input().cursor_below(area.width), below, "{context}");
    let mut buffer = Buffer::empty(area);
    assert_eq!(input().draw(area, &mut buffer), Some(position));
    assert_eq!(buffer, whole.drawn(area, 0), "{context}");
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % limit as u64) as usize
    }
}

#[test]
fn kept_lines_match_a_wrap_of_the_whole_text_after_any_edits_moves_and_resizes() {
    for seed in 0..60 {
        let mut random = Random(seed);
        let wrapped = WrappedLines::default();
        let mut text = String::new();
        let mut cursor = 0;
        let mut area = Rect::new(2, 3, 12, 6);
        for _ in 0..120 {
            match random.below(8) {
                0..=3 => {
                    let at = text.floor_char_boundary(cursor);
                    let piece = PIECES[random.below(PIECES.len())];
                    text.insert_str(at, piece);
                    cursor = at + piece.len();
                }
                4 => {
                    let end = text.floor_char_boundary(cursor);
                    let start = text.floor_char_boundary(end.saturating_sub(random.below(12)));
                    text.replace_range(start..end, "");
                    cursor = start;
                }
                5 | 6 => cursor = random.below(text.len() + 2),
                _ => {
                    area.width = random.below(16) as u16 + 1;
                    area.height = random.below(14) as u16 + 1;
                }
            }
            assert_matches_whole_text(&text, cursor, area, &wrapped);
        }
    }
}

#[test]
fn every_cursor_offset_matches_a_wrap_of_the_whole_text_at_every_narrow_width() {
    let text = format!("{}\n", PIECES.concat());
    let wrapped = WrappedLines::default();
    for width in [1, 2, 3, 4, 5, 6, 7, 11, 40] {
        for cursor in 0..=text.len() + 1 {
            assert_matches_whole_text(&text, cursor, Rect::new(0, 0, width, 5), &wrapped);
        }
    }
}

#[test]
fn a_prefix_matches_a_wrap_of_the_whole_text() {
    let prefix = "/mcp › a server\twith a name › ";
    let query = "你好 several words\tand e\u{301} more";
    let whole = format!("{}{query}", normalize_terminal_text(prefix));
    let prefix_len = whole.len() - query.len();
    let wrapped = WrappedLines::default();
    for width in 1..40 {
        for cursor in 0..=query.len() {
            let area = Rect::new(0, 0, width, 6);
            let expected = WholeText::new(&whole, prefix_len + cursor, width);
            let input = || TextInput::with_prefix(prefix, query, cursor, &wrapped);
            let position = input().get_cursor_position(area);
            assert_eq!(position, expected.cursor_position(area));
            let mut buffer = Buffer::empty(area);
            assert_eq!(input().draw(area, &mut buffer), Some(position));
            assert_eq!(buffer, expected.drawn(area, prefix_len));
        }
    }
}

fn wrapped_at(wrapped: &WrappedLines, text: &str, cursor: usize) -> Vec<(usize, *const u8)> {
    wrapped
        .around(text, cursor, 20, 8)
        .rows()
        .map(|(line, _)| (line.start, line.text().as_ptr()))
        .collect()
}

#[test]
fn a_frame_wraps_only_lines_near_the_cursor_and_an_edit_only_its_own_line() {
    let mut text: String = (0..1000).map(|line| format!("line {line:04}\n")).collect();
    let edited = text.len() / 2;
    let wrapped = WrappedLines::default();
    let before = wrapped_at(&wrapped, &text, edited);
    assert_eq!(before.len(), 17);
    assert_eq!(wrapped_at(&wrapped, &text, edited), before);
    text.insert(edited, 'x');
    let after = wrapped_at(&wrapped, &text, edited + 1);
    assert_eq!(after[..8], before[..8]);
    for (after, before) in after[9..].iter().zip(&before[9..]) {
        assert_eq!(*after, (before.0 + 1, before.1));
    }
}
