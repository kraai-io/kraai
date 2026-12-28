use std::borrow::Cow;

use super::normalize_terminal_text;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
};

mod wrapped_lines;

use wrapped_lines::Window;
pub(crate) use wrapped_lines::WrappedLines;

pub struct TextInput<'a> {
    text: Cow<'a, str>,
    cursor: usize,
    prefix_len: usize,
    wrapped: &'a WrappedLines,
}

const H_PADDING: u16 = 1;
const V_PADDING: u16 = 1;
const MAX_HEIGHT: u16 = 10;
const MAX_ROWS: u16 = MAX_HEIGHT - V_PADDING * 2;

const INPUT_STYLE: Style = Style::new().fg(Color::Reset).bg(Color::DarkGray);

impl<'a> TextInput<'a> {
    pub(crate) fn new(text: &'a str, cursor: usize, wrapped: &'a WrappedLines) -> Self {
        Self {
            text: Cow::Borrowed(text),
            cursor,
            prefix_len: 0,
            wrapped,
        }
    }

    pub(crate) fn with_prefix(
        prefix: &str,
        text: &str,
        cursor: usize,
        wrapped: &'a WrappedLines,
    ) -> Self {
        let prefix = normalize_terminal_text(prefix);
        Self {
            cursor: prefix.len() + cursor,
            prefix_len: prefix.len(),
            text: Cow::Owned(format!("{prefix}{text}")),
            wrapped,
        }
    }

    fn window(&self, max_width: u16, rows: u16) -> Window<'_> {
        let width = max_width.saturating_sub(H_PADDING * 2);
        self.wrapped.around(
            &self.text,
            self.cursor,
            usize::from(width),
            usize::from(rows.max(MAX_ROWS)),
        )
    }

    pub(crate) fn cursor_above(&self, max_width: u16) -> Option<usize> {
        let window = self.window(max_width, MAX_ROWS);
        window.cursor_in(window.cursor_row.checked_sub(1)?)
    }

    pub(crate) fn cursor_below(&self, max_width: u16) -> Option<usize> {
        let window = self.window(max_width, MAX_ROWS);
        window.cursor_in(window.cursor_row + 1)
    }

    pub fn get_height(&self, max_width: u16) -> u16 {
        let rows = self.window(max_width, MAX_ROWS).row_count();
        rows.min(usize::from(MAX_ROWS)) as u16 + V_PADDING * 2
    }

    #[cfg(test)]
    pub fn get_cursor_position(&self, area: Rect) -> (u16, u16) {
        let visible = visible_rows(area);
        let window = self.window(area.width, visible);
        cursor_position(&window, area, visible)
    }
}

fn cursor_position(window: &Window<'_>, area: Rect, visible: u16) -> (u16, u16) {
    let row = window.cursor_row - first_visible_row(window, visible);
    (
        area.x
            .saturating_add(H_PADDING)
            .saturating_add(window.cursor_column.min(u16::MAX as usize) as u16)
            .min(area.right().saturating_sub(1)),
        area.y
            .saturating_add(V_PADDING.min(area.height.saturating_sub(1)))
            .saturating_add(row as u16)
            .min(area.bottom().saturating_sub(1)),
    )
}

fn visible_rows(area: Rect) -> u16 {
    area.height.saturating_sub(V_PADDING * 2).max(1)
}

fn first_visible_row(window: &Window<'_>, visible: u16) -> usize {
    window
        .cursor_row
        .saturating_sub(usize::from(visible.saturating_sub(1)))
}

impl TextInput<'_> {
    pub(crate) fn draw(self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                buf[(x, y)].set_char(' ').set_style(INPUT_STYLE);
            }
        }

        if area.width == 0 || area.height == 0 {
            return None;
        }
        let visible = visible_rows(area);
        let window = self.window(area.width, visible);
        let cursor = cursor_position(&window, area, visible);
        if area.width <= H_PADDING * 2 {
            return Some(cursor);
        }
        let rows = window
            .rows()
            .skip(first_visible_row(&window, visible))
            .take(usize::from(visible));
        for (i, (line, row)) in rows.enumerate() {
            let y = area.y + V_PADDING.min(area.height.saturating_sub(1)) + i as u16;
            if y < area.y + area.height {
                let width = area.width.saturating_sub(H_PADDING * 2) as usize;
                let x = area.x + H_PADDING;
                let text = line.text();
                buf.set_stringn(x, y, &text[row.start..row.rendered_end], width, INPUT_STYLE);
                if self.prefix_len <= line.start + row.start {
                    continue;
                }
                let prefix_end = self
                    .prefix_len
                    .saturating_sub(line.start)
                    .min(row.rendered_end);
                let prefix = text.get(row.start..prefix_end).unwrap_or_default();
                buf.set_stringn(x, y, prefix, width, INPUT_STYLE.fg(crate::theme::ACCENT));
            }
        }
        Some(cursor)
    }
}

#[cfg(test)]
mod tests;
