use kraai_types::MessageId;

use crate::components::TextPlace;

use super::{ChatLayout, ChatRenderCache};

#[derive(Default)]
pub(in crate::app) enum ChatScroll {
    #[default]
    End,
    /// Stays at the first message as older ones load.
    Top,
    At(Anchor),
}

pub(in crate::app) struct Anchor {
    message: MessageId,
    section: usize,
    row: usize,
    /// Kept from the width the user scrolled at, so that resizing back returns to the same row.
    text: Option<TextPlace>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Position {
    pub(super) section: usize,
    /// One past a section's lines is the blank row that separates it from the next.
    pub(super) row: usize,
}

pub(super) enum AnchoredSection {
    Shown(usize),
    HiddenBefore(usize),
    Missing,
}

impl ChatRenderCache {
    pub(in crate::app) fn height(&self) -> u16 {
        self.height
    }

    pub(in crate::app) fn scroll_to(&mut self, scroll: ChatScroll) {
        self.scroll = scroll;
        self.clamped = None;
    }

    pub(super) fn anchored_section(&self) -> Option<usize> {
        match &self.scroll {
            ChatScroll::At(anchor) => Some(anchor.section),
            ChatScroll::End | ChatScroll::Top => None,
        }
    }

    pub(super) fn anchored_message(&self) -> Option<&MessageId> {
        match &self.scroll {
            ChatScroll::At(anchor) => Some(&anchor.message),
            ChatScroll::End | ChatScroll::Top => None,
        }
    }

    fn anchor_at(&mut self, position: Position) {
        if let Some(section) = self.sections.get(position.section) {
            self.scroll_to(ChatScroll::At(Anchor {
                message: section.id.clone(),
                section: position.section,
                row: position.row,
                text: None,
            }));
        }
    }

    /// Without this, a view pushed up by the end of the chat would move as the chat grows.
    pub(super) fn anchor_clamped_view(&mut self) {
        if let Some(position) = self.clamped.take() {
            self.anchor_at(position);
        }
    }

    pub(super) fn text_above_saved_place(&self) -> Option<TextPlace> {
        let ChatScroll::At(anchor) = &self.scroll else {
            return None;
        };
        anchor.text?;
        let laid_out = self.laid_out.get(&anchor.section)?;
        Some(laid_out.lines.place_of(anchor.row))
    }

    pub(super) fn move_anchor(&mut self, to: AnchoredSection, regrouped: bool) {
        let ChatScroll::At(anchor) = &mut self.scroll else {
            return;
        };
        let Some(last) = self.sections.len().checked_sub(1) else {
            self.scroll_to(ChatScroll::Top);
            return;
        };
        let (section, first_row) = match to {
            AnchoredSection::Shown(section) => (section, regrouped),
            AnchoredSection::HiddenBefore(section) => (section, true),
            AnchoredSection::Missing => (anchor.section, false),
        };
        if section > last || first_row {
            anchor.row = if section > last { usize::MAX } else { 0 };
            anchor.text = None;
        }
        anchor.section = section.min(last);
        if !matches!(to, AnchoredSection::Shown(_))
            && let Some(section) = self.sections.get(anchor.section)
        {
            anchor.message = section.id.clone();
        }
    }
}

impl ChatLayout<'_> {
    pub(super) fn forget_moved_place(&mut self, text_above: Option<TextPlace>) {
        let (section, row) = match &self.cache.scroll {
            ChatScroll::At(anchor) if anchor.text.is_some() => (anchor.section, anchor.row),
            ChatScroll::At(_) | ChatScroll::End | ChatScroll::Top => return,
        };
        if Some(self.lines(section).place_of(row)) != text_above
            && let ChatScroll::At(anchor) = &mut self.cache.scroll
        {
            anchor.text = None;
        }
    }

    pub(super) fn resize(&mut self, width: u16) {
        let anchored = if let ChatScroll::At(anchor) = &self.cache.scroll {
            let (section, row, text) = (anchor.section, anchor.row, anchor.text);
            Some((
                section,
                text.unwrap_or_else(|| self.lines(section).place_of(row)),
            ))
        } else {
            None
        };
        self.cache.laid_out.clear();
        self.cache.width = width;
        if let Some((section, text)) = anchored {
            let row = self.lines(section).row_of(text);
            if let ChatScroll::At(anchor) = &mut self.cache.scroll {
                anchor.row = row;
                anchor.text = Some(text);
            }
        }
    }

    pub(super) fn scroll_by(&mut self, rows: isize) {
        let down = rows > 0;
        if self.cache.sections.is_empty() {
            self.cache.scroll_to(if down {
                ChatScroll::End
            } else {
                ChatScroll::Top
            });
            return;
        }
        let top = self.top();
        if down {
            let height = usize::from(self.cache.height);
            let top = self.down(top, rows.unsigned_abs());
            if self.rows_from(top, height + 1) <= height {
                self.cache.scroll_to(ChatScroll::End);
            } else {
                self.cache.anchor_at(top);
            }
        } else if !matches!(self.cache.scroll, ChatScroll::Top) {
            let top = self.up(top, rows.unsigned_abs());
            self.cache.anchor_at(top);
        }
    }

    pub(super) fn top(&mut self) -> Position {
        let Some(last) = self.cache.sections.len().checked_sub(1) else {
            return Position::default();
        };
        let height = usize::from(self.cache.height);
        let top = match &self.cache.scroll {
            ChatScroll::End => None,
            ChatScroll::Top => Some(Position::default()),
            ChatScroll::At(anchor) => {
                let (section, row) = (anchor.section, anchor.row);
                let last_row = self.rows(section).saturating_sub(1);
                Some(Position {
                    section,
                    row: row.min(last_row),
                })
            }
        };
        if let Some(top) = top
            && self.rows_from(top, height) >= height
        {
            self.cache.clamped = None;
            return top;
        }
        let end = Position {
            section: last,
            row: self.rows(last),
        };
        let top = self.up(end, height);
        self.cache.clamped = matches!(self.cache.scroll, ChatScroll::At(_)).then_some(top);
        top
    }

    fn rows(&mut self, section: usize) -> usize {
        let separator = usize::from(section + 1 < self.cache.sections.len());
        self.lines(section).len() + separator
    }

    /// Stops counting at `limit`, because every section it passes has to be laid out.
    fn rows_from(&mut self, position: Position, limit: usize) -> usize {
        let mut rows = self.rows(position.section).saturating_sub(position.row);
        let mut section = position.section + 1;
        while rows < limit && section < self.cache.sections.len() {
            rows += self.rows(section);
            section += 1;
        }
        rows
    }

    fn up(&mut self, mut position: Position, mut rows: usize) -> Position {
        while rows > position.row {
            let Some(section) = position.section.checked_sub(1) else {
                return Position::default();
            };
            rows -= position.row;
            position = Position {
                section,
                row: self.rows(section),
            };
        }
        position.row -= rows;
        position
    }

    fn down(&mut self, mut position: Position, mut rows: usize) -> Position {
        loop {
            let left = self.rows(position.section).saturating_sub(position.row);
            if rows < left || position.section + 1 >= self.cache.sections.len() {
                position.row += rows.min(left);
                return position;
            }
            rows -= left;
            position = Position {
                section: position.section + 1,
                row: 0,
            };
        }
    }
}

#[cfg(test)]
mod tests;
