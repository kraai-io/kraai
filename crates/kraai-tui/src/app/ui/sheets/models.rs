use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::super::super::AppState;
use super::super::super::model_sheet::{NAME_COLUMN, PickerView, Row, TAG, reach};
use super::super::super::palette::Colors;
use super::super::sheet::{self, INDENT, put};
use super::super::status::fit;
use super::{notice, plural};
use crate::components::display_width;
use crate::theme;

const ROWS: usize = 11;
const EIGHTHS: [&str; 7] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉"];

pub(in crate::app::ui) fn render(state: &AppState, space: Rect, screen: Rect, buf: &mut Buffer) {
    let view = state.picker_view();
    let count = plural(state.filtered_models().len(), "model");
    let rows = if view.is_some() { ROWS } else { 1 };
    let notes = notice(state);
    let Some(mut body) = sheet::frame("model", &count, &notes, rows, space, screen, buf) else {
        state.sheet.body.set(Rect::default());
        return;
    };
    let Some(view) = view else {
        state.sheet.body.set(Rect::default());
        let empty = if state.models.by_provider.values().all(Vec::is_empty) {
            "No models yet. Connect a provider with /providers"
        } else {
            "No models match"
        };
        let width = usize::from(body.width).saturating_sub(INDENT + 1);
        let style = Style::default().fg(theme::MUTED);
        put(buf, body.x, body.y, INDENT, &fit(empty, width), style);
        return;
    };
    if body.height.is_multiple_of(2) {
        body.height -= 1;
        body.y += 1;
    }
    state.sheet.body.set(body);
    if state.picker_images(&view).is_none() {
        Picker {
            view: &view,
            colors: state.palette.colors,
            body,
        }
        .draw(state, buf);
    }
}

struct Picker<'a> {
    view: &'a PickerView,
    colors: Colors,
    body: Rect,
}

impl Picker<'_> {
    fn shade(&self, row: isize, color: Option<Color>, light: f32) -> Style {
        let under = if row == 0 {
            self.colors.muted
        } else {
            self.colors.background
        };
        let style = self.under(row);
        match under
            .zip(color)
            .and_then(|(under, color)| theme::mix(under, color, f64::from(light)))
        {
            Some(color) => style.fg(color),
            None if row == 0 || light >= 0.65 => style,
            None => style.fg(theme::MUTED),
        }
    }

    fn under(&self, row: isize) -> Style {
        if row == 0 {
            Style::default().bg(theme::RAISED)
        } else {
            Style::default()
        }
    }

    fn write(&self, row: isize, column: u16, text: &str, style: Style, buf: &mut Buffer) {
        let middle = self.body.y + self.body.height / 2;
        let room = usize::from(self.body.width).saturating_sub(usize::from(column) + 1);
        if let Some(y) = middle.checked_add_signed(row as i16) {
            let text = fit(text, room);
            put(buf, self.body.x, y, usize::from(column), &text, style);
        }
    }

    fn draw(&self, state: &AppState, buf: &mut Buffer) {
        let middle = usize::from(self.body.height / 2);
        let stripe = Rect::new(
            self.body.x,
            self.body.y + self.body.height / 2,
            self.body.width,
            1,
        );
        buf.set_style(stripe, self.under(0));
        let (up, down) = reach(self.view.rows.len(), middle);
        for row in -(up as isize)..=down as isize {
            self.model(row, buf);
        }
        for (number, side) in (1..).zip(&self.view.sides) {
            let open = self.view.column >= number;
            let (up, down) = if open {
                reach(side.items.len(), middle)
            } else {
                (0, 0)
            };
            for row in -(up as isize)..=down as isize {
                let count = side.items.len().max(1) as isize;
                let item = (side.chosen as isize + row).rem_euclid(count) as usize;
                let Some(item) = side.items.get(item) else {
                    continue;
                };
                let light = match row {
                    0 => 1.0,
                    _ if self.view.column == number => fading(row),
                    _ => fading(row) * 0.6,
                };
                let style = self.shade(row, self.colors.text, light);
                self.write(row, side.column, &item.label, style, buf);
                let style = self.shade(row, self.colors.text, light * 0.75);
                self.write(row, side.detail_column, &item.detail, style, buf);
            }
        }
        if let Ok(length) = u16::try_from(display_width(&self.view.extra))
            && let Some(column) = self.body.width.checked_sub(length + 1)
            && column > self.view.detail_end()
        {
            let style = self.shade(0, self.colors.text, 0.75);
            self.write(0, column, &self.view.extra, style, buf);
        }
        let bars = self.view.bars();
        let target = bars.get(self.view.column).copied().unwrap_or_default();
        let (left, width) = match &state.sheet.motion.bar {
            Some(bar) => (bar.left.at, bar.width.at),
            None => (f32::from(target.0), f32::from(target.1)),
        };
        bar(left, width, stripe, buf);
        buf.set_string(stripe.x, stripe.y, "▌", self.under(0).fg(theme::ACCENT));
    }

    fn model(&self, row: isize, buf: &mut Buffer) {
        let light = if self.view.column == 0 || row == 0 {
            fading(row)
        } else {
            fading(row) * 0.72
        };
        let index = self.view.row as isize + row;
        let index = index.rem_euclid(self.view.rows.len().max(1) as isize) as usize;
        match self.view.rows.get(index) {
            None | Some(Row::Blank) => {}
            Some(Row::Heading(name)) => {
                let style = self.shade(row, self.colors.text, light * 0.5);
                self.write(row, NAME_COLUMN, name, style, buf);
            }
            Some(Row::Model { name, current }) => {
                let style = self.shade(row, self.colors.text, light);
                self.write(row, NAME_COLUMN, name, style, buf);
                if *current && let Ok(width) = u16::try_from(display_width(name)) {
                    let style = match self.colors.background {
                        Some(_) => self.shade(row, Some(theme::ACCENT), light * 0.8),
                        None => self.under(row).fg(theme::ACCENT),
                    };
                    self.write(row, NAME_COLUMN + width + 1, TAG, style, buf);
                }
            }
        }
    }
}

fn fading(row: isize) -> f32 {
    if row == 0 {
        1.0
    } else {
        (0.9 - 0.1 * row.unsigned_abs() as f32).clamp(0.42, 1.0)
    }
}

fn bar(left: f32, width: f32, stripe: Rect, buf: &mut Buffer) {
    let start = (left * 8.0).round() as usize;
    let end = ((left + width) * 8.0).round() as usize;
    for column in 0..stripe.width {
        let cell_start = usize::from(column) * 8;
        let (from, to) = (start.max(cell_start), end.min(cell_start + 8));
        let Some(filled) = to.checked_sub(from).filter(|filled| *filled > 0) else {
            continue;
        };
        let Some(cell) = buf.cell_mut((stripe.x + column, stripe.y)) else {
            continue;
        };
        let blank = cell.symbol() == " ";
        if filled == 8 || !blank && filled >= 4 {
            cell.set_bg(theme::ACCENT).set_fg(theme::ON_ACCENT);
        } else if blank && from == cell_start {
            if let Some(part) = EIGHTHS.get(filled - 1) {
                cell.set_symbol(part).set_fg(theme::ACCENT);
            }
        } else if blank && let Some(part) = EIGHTHS.get(7 - filled) {
            cell.set_symbol(part)
                .set_fg(theme::RAISED)
                .set_bg(theme::ACCENT);
        }
    }
}
