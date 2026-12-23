use std::cell::RefCell;
use std::collections::BTreeMap;

use kraai_types::{Message, MessageId};

use crate::app::chat_render::{ChatRenderCache, ChatScroll};
use crate::app::types::OptimisticMessage;

pub(in crate::app) struct ChatView {
    pub(in crate::app) history: BTreeMap<MessageId, Message>,
    pub(in crate::app) tip_id: Option<String>,
    pub(in crate::app) optimistic_messages: Vec<OptimisticMessage>,
    pub(in crate::app) optimistic_seq: u64,
    pub(in crate::app) epoch: u64,
    pub(in crate::app) cards_epoch: u64,
    pub(in crate::app) render_cache: RefCell<ChatRenderCache>,
    pub(in crate::app) scripts_expanded: bool,
}

impl Default for ChatView {
    fn default() -> Self {
        Self {
            history: BTreeMap::new(),
            tip_id: None,
            optimistic_messages: Vec::new(),
            optimistic_seq: 0,
            epoch: 0,
            cards_epoch: 0,
            render_cache: RefCell::new(ChatRenderCache::default()),
            scripts_expanded: false,
        }
    }
}

impl ChatView {
    pub(in crate::app) fn scroll_to(&mut self, scroll: ChatScroll) {
        self.render_cache.get_mut().scroll_to(scroll);
    }

    pub(in crate::app) fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub(in crate::app) fn invalidate_cards(&mut self) {
        self.cards_epoch = self.cards_epoch.wrapping_add(1);
    }
}
