use std::borrow::Cow;
use std::cell::{Ref, RefCell};
use std::collections::VecDeque;
use std::ops::Range;

use super::super::{display_width, normalize_terminal_text, normalized_byte_len};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(crate) struct WrappedLines(RefCell<Kept>);

#[derive(Default)]
struct Kept {
    width: usize,
    lines: VecDeque<WrappedLine>,
}

pub(super) struct WrappedLine {
    pub(super) start: usize,
    source: String,
    normalized: Option<String>,
    rows: Vec<WrappedSegment>,
    located: Option<LocatedCursor>,
}

#[derive(Clone, Copy)]
struct LocatedCursor {
    source_cursor: usize,
    row: usize,
    column: usize,
}

pub(super) struct WrappedSegment {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) rendered_end: usize,
}

pub(super) struct Window<'a> {
    kept: Ref<'a, Kept>,
    pub(super) cursor_row: usize,
    pub(super) cursor_column: usize,
}

impl WrappedLines {
    pub(super) fn around(
        &self,
        text: &str,
        cursor: usize,
        width: usize,
        rows_each_side: usize,
    ) -> Window<'_> {
        let text = if width == 0 { "" } else { text };
        let mut kept = self.0.borrow_mut();
        if kept.width != width {
            kept.lines.clear();
            kept.width = width;
        }
        let mut previous = std::mem::take(&mut kept.lines);
        let mut wrap = |range: Range<usize>| {
            let source = &text[range.clone()];
            let mut line = previous
                .iter()
                .position(|line| line.source == source)
                .and_then(|index| previous.remove(index))
                .unwrap_or_else(|| WrappedLine::new(source, width));
            line.start = range.start;
            line
        };

        let cursor = text.floor_char_boundary(cursor);
        let mut start = line_start(text, cursor);
        let mut end = line_end(text, cursor);
        let mut line = wrap(start..end);
        let LocatedCursor { row, column, .. } = line.locate(cursor - start);
        let mut above = row;
        let mut below = line.rows.len().saturating_sub(row + 1);
        kept.lines.push_back(line);
        while above < rows_each_side && start > 0 {
            let end = start - 1;
            start = line_start(text, end);
            let line = wrap(start..end);
            above += line.rows.len();
            kept.lines.push_front(line);
        }
        while below < rows_each_side && end < text.len() {
            let start = end + 1;
            end = line_end(text, start);
            let line = wrap(start..end);
            below += line.rows.len();
            kept.lines.push_back(line);
        }
        drop(kept);
        Window {
            kept: self.0.borrow(),
            cursor_row: above,
            cursor_column: column,
        }
    }
}

impl Window<'_> {
    pub(super) fn rows(&self) -> impl Iterator<Item = (&WrappedLine, &WrappedSegment)> {
        self.kept
            .lines
            .iter()
            .flat_map(|line| line.rows.iter().map(move |row| (line, row)))
    }

    pub(super) fn cursor_in(&self, row: usize) -> Option<usize> {
        self.rows()
            .nth(row)
            .map(|(line, row)| line.source_cursor(row, self.cursor_column))
    }

    pub(super) fn row_count(&self) -> usize {
        self.kept.lines.iter().map(|line| line.rows.len()).sum()
    }
}

impl WrappedLine {
    fn new(source: &str, width: usize) -> Self {
        let normalized = normalize_terminal_text(source);
        Self {
            start: 0,
            source: source.to_owned(),
            rows: wrap(&normalized, width),
            normalized: match normalized {
                Cow::Borrowed(_) => None,
                Cow::Owned(text) => Some(text),
            },
            located: None,
        }
    }

    pub(super) fn text(&self) -> &str {
        self.normalized.as_deref().unwrap_or(&self.source)
    }

    fn locate(&mut self, source_cursor: usize) -> LocatedCursor {
        if let Some(located) = self.located
            && located.source_cursor == source_cursor
        {
            return located;
        }
        let cursor = if self.normalized.is_some() {
            self.source[..source_cursor]
                .chars()
                .map(normalized_byte_len)
                .sum()
        } else {
            source_cursor
        };
        let (row, column) = self
            .rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains_cursor(cursor))
            .map_or((0, 0), |(index, row)| {
                let before = &self.text()[row.start..cursor.min(row.rendered_end)];
                (index, display_width(before))
            });
        let located = LocatedCursor {
            source_cursor,
            row,
            column,
        };
        self.located = Some(located);
        located
    }

    fn source_cursor(&self, row: &WrappedSegment, column: usize) -> usize {
        self.start + self.source_offset(self.offset_at(row, column))
    }

    fn offset_at(&self, row: &WrappedSegment, column: usize) -> usize {
        let mut width = 0usize;
        for (idx, grapheme) in self.text()[row.start..row.rendered_end].grapheme_indices(true) {
            let grapheme_width = display_width(grapheme);
            if width + grapheme_width > column {
                return row.start + idx;
            }
            width += grapheme_width;
            if width == column {
                return row.start + idx + grapheme.len();
            }
        }
        row.rendered_end
    }

    fn source_offset(&self, offset: usize) -> usize {
        if self.normalized.is_none() {
            return offset;
        }
        let mut normalized_offset = 0usize;
        for (source_offset, ch) in self.source.char_indices() {
            if offset <= normalized_offset {
                return source_offset;
            }
            normalized_offset += normalized_byte_len(ch);
        }
        self.source.len()
    }
}

impl WrappedSegment {
    fn contains_cursor(&self, cursor: usize) -> bool {
        cursor >= self.start
            && (cursor < self.end
                || cursor == self.end
                    && (self.rendered_end == self.end || self.rendered_end == self.start))
    }
}

fn line_start(text: &str, position: usize) -> usize {
    text[..position].rfind('\n').map_or(0, |index| index + 1)
}

fn line_end(text: &str, position: usize) -> usize {
    text[position..]
        .find('\n')
        .map_or(text.len(), |index| position + index)
}

pub(super) fn wrap(text: &str, width: usize) -> Vec<WrappedSegment> {
    if text.is_empty() {
        return vec![wrapped_segment(0, 0, 0)];
    }
    let mut wrapped: Vec<WrappedSegment> = Vec::new();
    let mut segment_start = 0usize;
    let mut segment_width = 0usize;
    let mut word_boundary = None;
    for (grapheme_start, grapheme) in text.grapheme_indices(true) {
        let grapheme_width = display_width(grapheme);
        if grapheme.chars().all(char::is_whitespace) {
            word_boundary = Some(grapheme_start + grapheme.len());
        }
        if grapheme_width > width {
            if segment_start < grapheme_start {
                wrapped.push(wrapped_segment(
                    segment_start,
                    grapheme_start,
                    grapheme_start,
                ));
            }

            let segment_end = grapheme_start + grapheme.len();
            wrapped.push(wrapped_segment(grapheme_start, segment_end, grapheme_start));
            segment_start = segment_end;
            segment_width = 0;
            word_boundary = None;
            continue;
        }

        if segment_width > 0 && segment_width + grapheme_width > width {
            let segment_end = word_boundary
                .filter(|boundary| *boundary > segment_start)
                .unwrap_or(grapheme_start);
            let rendered_end = segment_start + text[segment_start..segment_end].trim_end().len();
            wrapped.push(wrapped_segment(segment_start, segment_end, rendered_end));
            segment_start = segment_end;
            segment_width = display_width(&text[segment_start..grapheme_start.max(segment_start)]);
            word_boundary = None;
            if segment_start > grapheme_start {
                continue;
            }
            if segment_width + grapheme_width > width {
                wrapped.push(wrapped_segment(
                    segment_start,
                    grapheme_start,
                    grapheme_start,
                ));
                segment_start = grapheme_start;
                segment_width = 0;
            }
        }
        segment_width += grapheme_width;
    }

    if segment_start < text.len()
        || wrapped.last().is_some_and(|segment| {
            segment.end == text.len()
                && segment.rendered_end > segment.start
                && segment.rendered_end < segment.end
        })
    {
        wrapped.push(wrapped_segment(segment_start, text.len(), text.len()));
    }
    wrapped
}

fn wrapped_segment(start: usize, end: usize, rendered_end: usize) -> WrappedSegment {
    WrappedSegment {
        start,
        end,
        rendered_end,
    }
}
