use super::types::UiMode;
use std::io::Write;

use base64::Engine;
use color_eyre::eyre::Result;
use ratatui::{buffer::Buffer, layout::Rect};

use super::AppState;

mod error;
mod script_approval;
mod sheet;
mod sheets;
mod status;
use script_approval::render_script_approval_panel;
pub(super) use status::fit;
use status::render_status;
pub(super) use status::{activity_text, format_token_count};

pub(super) fn bottom_panel_height(state: &AppState, area: Rect) -> u16 {
    let available = area.height.saturating_sub(footer_height(state, area));
    if state.mode == UiMode::Chat && state.has_local_script_approval() {
        if state.turn.approval_expanded {
            available
        } else {
            12.min(available)
        }
    } else {
        state
            .composer_input()
            .get_height(area.width)
            .min((area.height / 3).max(3))
            .min(available)
    }
}

fn footer_height(state: &AppState, area: Rect) -> u16 {
    (2 + u16::from(state.errors.last.is_some())).min(area.height.saturating_sub(1))
}

pub(super) fn chat_layout(state: &AppState, area: Rect) -> [Rect; 3] {
    let footer = footer_height(state, area);
    let input = bottom_panel_height(state, area);
    let history = area.height - footer - input;
    let status_y = area.y.saturating_add(history);
    [
        Rect {
            height: history,
            ..area
        },
        Rect {
            y: status_y,
            height: footer,
            ..area
        },
        Rect {
            y: status_y.saturating_add(footer),
            height: input,
            ..area
        },
    ]
}

impl AppState {
    pub(super) fn render_frame(&self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        let [chat_history_area, status_area, input_area] = chat_layout(self, area);

        self.draw_chat(chat_history_area, buf);
        let mut space = chat_history_area;
        if self.mode == UiMode::Model {
            let errors = u16::from(self.errors.last.is_some());
            let bottom = status_area.bottom() - errors.min(status_area.height);
            space.height = bottom - space.y;
            let status_area = Rect::new(area.x, bottom, area.width, status_area.bottom() - bottom);
            render_status(self, status_area, buf);
        } else {
            render_status(self, status_area, buf);
        }

        let cursor = if self.mode == UiMode::Chat && self.has_local_script_approval() {
            render_script_approval_panel(self, input_area, buf);
            None
        } else {
            self.composer_input().draw(input_area, buf)
        };
        if self.mode == UiMode::Model {
            sheets::models::render(self, space, area, buf);
        } else if let Some(sheet) = sheets::active(self) {
            sheet::render(&sheet, &self.sheet.scroll, chat_history_area, area, buf);
        }

        error::render_error(self, area, buf);
        cursor.filter(|_| self.composer_cursor_enabled())
    }
}

#[cfg(test)]
impl ratatui::widgets::Widget for &AppState {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_frame(area, buf);
    }
}

pub(super) fn copy_via_osc52(text: &str) -> Result<(), String> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    let sequence = format!("\x1b]52;c;{encoded}\x07");
    let mut stdout = std::io::stdout();
    stdout
        .write_all(sequence.as_bytes())
        .map_err(|err| format!("stdout write failed: {err}"))?;
    stdout
        .flush()
        .map_err(|err| format!("stdout flush failed: {err}"))
}

pub(super) fn next_wrapping(current_index: usize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }

    (current_index + 1) % len
}

pub(super) fn previous_wrapping(current_index: usize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }

    (current_index + len - 1) % len
}
