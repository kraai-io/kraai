use std::cmp::Ordering;

use ratatui::layout::{Rect, Size};
use ratatui::style::Color;

use super::super::types::UiMode;
use super::super::{App, AppState};
use super::motion::Motion;
use super::view::{NAME_COLUMN, PickerView, Row, TAG, reach};
use crate::glyphs::{Glyphs, solid};
use crate::terminal_images::{Pixels, TerminalImages};
use crate::theme;

const SHADES: f32 = 12.0;
const INK: [u8; 3] = [10, 11, 15];
const STRIPE_LAYER: i32 = 1;
const TEXT_LAYER: i32 = 2;
const BAR_LAYER: i32 = 4;
const INK_LAYER: i32 = 6;

pub(in crate::app) struct Style {
    glyphs: Glyphs,
    cell: Size,
    text: [u8; 3],
    stripe: [u8; 3],
}

#[derive(Clone, Copy)]
enum Tone {
    Text,
    Accent,
}

fn rgb(color: Color) -> Option<[u8; 3]> {
    let Color::Rgb(red, green, blue) = color else {
        return None;
    };
    Some([red, green, blue])
}

impl AppState {
    pub(in crate::app) fn picker_images(&self, view: &PickerView) -> Option<Style> {
        if self.mode != UiMode::Model || self.errors.open && self.errors.last.is_some() {
            return None;
        }
        let cell = self.images.cell.filter(|_| self.images.accepted)?;
        let colors = self.palette.colors;
        let style = Style {
            glyphs: Glyphs::new(cell)?,
            cell,
            text: rgb(colors.text?)?,
            stripe: rgb(theme::mix(colors.background?, colors.text?, 0.2)?)?,
        };
        view.texts()
            .all(|text| style.glyphs.covers(text))
            .then_some(style)
    }
}

impl App {
    pub(in crate::app) fn picker_frame(&mut self, screen: Size) -> String {
        let body = self.state.sheet.body.get();
        let drawn = self.state.picker_view().and_then(|view| {
            let style = self.state.picker_images(&view)?;
            (body.width > 0 && body.height > 0).then_some((view, style))
        });
        let Some((view, style)) = drawn else {
            return self.terminal_images.hide();
        };
        self.terminal_images
            .begin(screen, body.as_position(), style.cell);
        let mut painter = Painter {
            images: &mut self.terminal_images,
            style: &style,
            body,
            bar: None,
        };
        painter.draw(&view, &self.state.sheet.motion);
        self.terminal_images.finish()
    }
}

struct Painter<'a> {
    images: &'a mut TerminalImages,
    style: &'a Style,
    body: Rect,
    bar: Option<Pixels>,
}

fn lit(distance: f32) -> f32 {
    (0.95 - 0.13 * distance).clamp(0.3, 1.0)
}

fn nearness(distance: f32) -> f32 {
    (1.0 - distance).clamp(0.0, 1.0)
}

impl Painter<'_> {
    fn whole(&self) -> Pixels {
        Pixels {
            x: 0,
            y: 0,
            width: i32::from(self.body.width) * i32::from(self.style.cell.width),
            height: i32::from(self.body.height) * i32::from(self.style.cell.height),
        }
    }

    fn middle(&self) -> u16 {
        self.body.height / 2
    }

    fn top(&self, rows: f32) -> i32 {
        ((f32::from(self.middle()) + rows) * f32::from(self.style.cell.height)).round() as i32
    }

    fn word(&mut self, column: u16, top: i32, text: &str, tone: Tone, alpha: f32, room: Pixels) {
        let shade = (alpha.clamp(0.0, 1.0) * SHADES).round();
        if shade == 0.0 || text.is_empty() {
            return;
        }
        let style = self.style;
        let (name, color) = match tone {
            Tone::Text => ("text", style.text),
            Tone::Accent => ("accent", rgb(theme::ACCENT).unwrap_or(style.text)),
        };
        let at = (i32::from(column) * i32::from(style.cell.width), top);
        let plain = self
            .images
            .image(&format!("{name} {color:?} {shade} {text}"), || {
                style.glyphs.word(text, color, shade / SHADES)
            });
        let Some(plain) = plain else {
            return;
        };
        self.images.place(plain, at, TEXT_LAYER, room);
        let word = Pixels {
            x: at.0,
            y: at.1,
            width: plain.width,
            height: plain.height,
        };
        let Some(inked) = self.bar.and_then(|bar| bar.overlap(room)) else {
            return;
        };
        if word.overlap(inked).is_some()
            && let Some(ink) = self
                .images
                .image(&format!("ink {text}"), || style.glyphs.word(text, INK, 1.0))
        {
            self.images.place(ink, at, INK_LAYER, inked);
        }
    }

    fn draw(&mut self, view: &PickerView, motion: &Motion) {
        let style = self.style;
        let (width, height) = (style.cell.width, style.cell.height);
        let accent = rgb(theme::ACCENT).unwrap_or(style.text);
        let whole = self.whole();

        if let Some(stripe) = self
            .images
            .image(&format!("stripe {:?}", style.stripe), || {
                solid(2, height, style.stripe, 0.6)
            })
        {
            let row = Rect::new(0, self.middle(), self.body.width, 1);
            self.images.fill(stripe, row, STRIPE_LAYER);
        }
        if let Some(edge) = self.images.image("edge", || {
            solid((width * 3 / 10).max(1), height, accent, 1.0)
        }) {
            self.images
                .place(edge, (0, self.top(0.0)), TEXT_LAYER, whole);
        }

        if let Some(bar) = &motion.bar {
            let cursor = motion
                .reels
                .get(view.column)
                .map_or(0.0, |reel| reel.cursor);
            let across = |cells: f32| (cells * f32::from(width)).round() as i32;
            self.bar = Pixels {
                x: across(bar.left.at),
                y: self.top(cursor),
                width: across(bar.width.at),
                height: i32::from(height),
            }
            .overlap(whole);
        }
        if let Some(bar) = self.bar
            && let Some(block) = self.images.image(&format!("bar {}", self.body.width), || {
                solid(width.checked_mul(self.body.width)?, height, accent, 1.0)
            })
        {
            self.images.place(block, (0, bar.y), BAR_LAYER, bar);
        }

        self.models(view, motion);
        self.sides(view, motion);
        if let Ok(length) = u16::try_from(view.extra.chars().count())
            && let Some(column) = self.body.width.checked_sub(length + 1)
            && column > view.detail_end()
        {
            let top = self.top(0.0);
            self.word(column, top, &view.extra, Tone::Text, 0.75, whole);
        }
    }

    fn models(&mut self, view: &PickerView, motion: &Motion) {
        let whole = self.whole();
        let [reel, ..] = &motion.reels;
        let [open, _] = &motion.open;
        let at = reel.spring.at;
        let limit = f32::from(self.middle());
        let (up, down) = reach(view.rows.len(), usize::from(self.middle()));
        let (up, down) = (up as f32, down as f32);
        let dimmed = 1.0 - 0.3 * open.at.clamp(0.0, 1.0);
        for index in (at - up).floor() as isize - 1..=(at + down).ceil() as isize + 1 {
            let y = index as f32 - at;
            let near = nearness(y.abs());
            let rim = |room: f32, cut: bool| {
                if cut { (room + 0.75) / 1.3 } else { room + 1.0 }
            };
            let edge = rim(y + up, up == limit)
                .min(rim(down - y, down == limit))
                .clamp(0.0, 1.0)
                * (dimmed + (1.0 - dimmed) * near);
            let light = lit(y.abs());
            let top = self.top(y);
            let item = index.rem_euclid(view.rows.len().max(1) as isize) as usize;
            match view.rows.get(item) {
                None | Some(Row::Blank) => {}
                Some(Row::Heading(name)) => {
                    self.word(
                        NAME_COLUMN,
                        top,
                        name,
                        Tone::Text,
                        0.5 * edge * light,
                        whole,
                    );
                }
                Some(Row::Model { name, current }) => {
                    let alpha = edge * (light + (1.0 - light) * near);
                    self.word(NAME_COLUMN, top, name, Tone::Text, alpha, whole);
                    if *current {
                        let column = name.chars().count() as u16 + NAME_COLUMN + 1;
                        self.word(column, top, TAG, Tone::Accent, edge * 0.75, whole);
                    }
                }
            }
        }
    }

    fn sides(&mut self, view: &PickerView, motion: &Motion) {
        let whole = self.whole();
        let height = i32::from(self.style.cell.height);
        let reels = motion.reels.iter().skip(1);
        for (number, ((side, reel), open)) in
            (1..).zip(view.sides.iter().zip(reels).zip(&motion.open))
        {
            let count = side.items.len();
            let at = reel.spring.at;
            let (up, down) = reach(count, usize::from(self.middle()));
            let (up, down) = (up as f32, down as f32);
            let open = open.at.clamp(0.0, 1.2);
            let hot = if view.column == number { 1.0 } else { 0.62 };
            let middle = at.round() as isize;
            let spot = |index: isize| {
                let y = index as f32 - at;
                let near = nearness(y.abs());
                self.top(y * (near + (1.0 - near) * open))
            };
            let mut words = Vec::new();
            for index in (at - up).floor() as isize - 1..=(at + down).ceil() as isize + 1 {
                if count == 1 && index != middle {
                    continue;
                }
                let y = index as f32 - at;
                let near = nearness(y.abs());
                let rim = if count == 1 {
                    1.0
                } else {
                    (y + up + 1.0).min(down + 1.0 - y).clamp(0.0, 1.0)
                };
                let shown = near + (1.0 - near) * (open * 1.5 - 0.5).clamp(0.0, 1.0);
                let alpha = (lit(y.abs()) * hot * (1.0 - near) + near) * rim * shown;
                let (from, to) = match index.cmp(&middle) {
                    Ordering::Less => (0, spot(index + 1)),
                    Ordering::Equal => (0, whole.height),
                    Ordering::Greater => (spot(index - 1) + height, whole.height),
                };
                let room = Pixels {
                    y: from,
                    height: to - from,
                    ..whole
                };
                let item = index.rem_euclid(count.max(1) as isize) as usize;
                words.push((spot(index), item, alpha, room));
            }
            for (top, item, alpha, room) in words {
                if let Some(item) = side.items.get(item) {
                    self.word(side.column, top, &item.label, Tone::Text, alpha, room);
                    let soft = alpha * 0.75;
                    self.word(
                        side.detail_column,
                        top,
                        &item.detail,
                        Tone::Text,
                        soft,
                        room,
                    );
                }
            }
        }
    }
}
