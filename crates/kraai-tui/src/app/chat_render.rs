use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use kraai_types::{MessageId, MessageStatus};
use ratatui::{buffer::Buffer, layout::Rect};

use crate::components::{ChatHistory, RenderedLines, StreamedText};

use super::state::AppState;

mod fingerprint;
mod scroll;
mod sections;

pub(super) use scroll::ChatScroll;
use scroll::Position;
pub(super) use sections::build_tip_chain;
use sections::{Section, is_visible};

#[derive(Default)]
pub(super) struct ChatRenderCache {
    width: u16,
    height: u16,
    epoch: Option<u64>,
    cards_epoch: u64,
    sections: Vec<Section>,
    laid_out: BTreeMap<usize, LaidOut>,
    completed: HashSet<String>,
    streamed: BTreeSet<MessageId>,
    streams: HashMap<MessageId, Vec<StreamedText>>,
    scroll: ChatScroll,
    /// The top of the view when the anchor is too close to the end of the chat to be there.
    clamped: Option<Position>,
}

struct LaidOut {
    fingerprint: u64,
    lines: RenderedLines,
}

impl ChatRenderCache {
    pub(super) fn mark_streamed(&mut self, id: MessageId) {
        self.streamed.insert(id);
    }
}

impl AppState {
    pub(super) fn draw_chat(&self, area: Rect, buf: &mut Buffer) {
        let mut cache = self.chat.render_cache.borrow_mut();
        cache.height = area.height;
        if area.is_empty() {
            return;
        }
        ChatLayout::refreshed(self, &mut cache, area.width).draw(area, buf);
    }

    pub(super) fn scroll_chat(&self, rows: isize) {
        let mut cache = self.chat.render_cache.borrow_mut();
        let width = cache.width;
        ChatLayout::refreshed(self, &mut cache, width).scroll_by(rows);
    }
}

struct ChatLayout<'a> {
    state: &'a AppState,
    cache: &'a mut ChatRenderCache,
}

impl<'a> ChatLayout<'a> {
    fn refreshed(state: &'a AppState, cache: &'a mut ChatRenderCache, width: u16) -> Self {
        let mut layout = Self { state, cache };
        layout.refresh(width);
        layout
    }

    fn refresh(&mut self, width: u16) {
        let chat = &self.state.chat;
        let regroup = self.cache.epoch != Some(chat.epoch);
        let cards_changed = self.cache.cards_epoch != chat.cards_epoch;
        if regroup || cards_changed || !self.cache.streamed.is_empty() {
            self.cache.anchor_clamped_view();
            let text_above = self.cache.text_above_saved_place();
            if regroup || !self.refresh_streamed_messages() {
                self.rebuild_sections();
            } else if cards_changed {
                self.refresh_script_cards();
            }
            self.forget_moved_place(text_above);
        }
        if self.cache.width != width {
            self.resize(width);
        }
    }

    /// False when a streamed message has no section of its own yet or came out empty.
    fn refresh_streamed_messages(&mut self) -> bool {
        for id in std::mem::take(&mut self.cache.streamed) {
            let section = self
                .cache
                .sections
                .iter()
                .rposition(|section| section.id == id);
            let message = self.state.chat.history.get(&id);
            let (Some(section), Some(message)) = (section, message) else {
                return false;
            };
            if !is_visible(message, &self.cache.completed) {
                return false;
            }
            self.cache.laid_out.remove(&section);
        }
        true
    }

    fn refresh_script_cards(&mut self) {
        let ChatRenderCache {
            laid_out,
            sections,
            completed,
            ..
        } = &mut *self.cache;
        laid_out.retain(|index, laid_out| {
            sections.get(*index).is_some_and(|section| {
                !self.state.has_pending_calls(section, completed)
                    || self.state.section_fingerprint(section, completed) == laid_out.fingerprint
            })
        });
        self.cache.cards_epoch = self.state.chat.cards_epoch;
    }

    fn lines(&mut self, index: usize) -> &RenderedLines {
        let ChatRenderCache {
            width,
            sections,
            laid_out,
            completed,
            streams,
            ..
        } = &mut *self.cache;
        &laid_out
            .entry(index)
            .or_insert_with(|| {
                sections.get(index).map_or_else(
                    || LaidOut {
                        fingerprint: 0,
                        lines: RenderedLines::default(),
                    },
                    |section| LaidOut {
                        fingerprint: self.state.section_fingerprint(section, completed),
                        lines: self
                            .state
                            .section_lines(section, completed, *width, streams),
                    },
                )
            })
            .lines
    }

    fn draw(&mut self, area: Rect, buf: &mut Buffer) {
        let top = self.top();
        let separator = ChatHistory::separator_line();
        let mut left = area;
        let mut section = top.section;
        let mut hidden_rows = top.row;
        while left.height > 0 && section < self.cache.sections.len() {
            let separator = (section + 1 < self.cache.sections.len()).then_some(&separator);
            let rows = self.lines(section).iter().chain(separator);
            let drawn = ChatHistory::render_rows(rows.skip(hidden_rows), left, buf);
            left.y += drawn;
            left.height -= drawn;
            hidden_rows = 0;
            section += 1;
        }
        self.cache
            .laid_out
            .retain(|index, _| (top.section..section).contains(index));
        self.cache.streams.retain(|id, _| {
            self.state
                .chat
                .history
                .get(id)
                .is_some_and(|message| matches!(message.status, MessageStatus::Streaming { .. }))
        });
    }
}

#[cfg(test)]
mod tests;
