use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use kraai_types::{AssistantItem, ChatRole, ConversationItem, Message, MessageStatus};

use crate::app::state::AppState;

use super::sections::{Section, SectionSource, is_completed_call};

impl AppState {
    pub(super) fn section_fingerprint(
        &self,
        section: &Section,
        completed: &HashSet<String>,
    ) -> u64 {
        let history = &self.chat.history;
        let mut hasher = DefaultHasher::new();
        std::mem::discriminant(&section.source).hash(&mut hasher);
        match &section.source {
            SectionSource::Message => {
                if let Some(message) = history.get(&section.id) {
                    message_fingerprint(message, completed).hash(&mut hasher);
                    self.hash_cards(message, completed, &mut hasher);
                }
            }
            SectionSource::Optimistic(index) => {
                if let Some(optimistic) = self.chat.optimistic_messages.get(*index) {
                    (&optimistic.content, optimistic.is_queued).hash(&mut hasher);
                }
            }
            SectionSource::Script(source) => {
                if let Some(message) = history.get(&section.id) {
                    message_fingerprint(message, completed).hash(&mut hasher);
                }
                source
                    .as_ref()
                    .and_then(|source| self.script_source(source))
                    .hash(&mut hasher);
            }
            SectionSource::Group(messages) => {
                for message in messages.iter().filter_map(|id| history.get(id)) {
                    message_fingerprint(message, completed).hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    fn hash_cards(
        &self,
        message: &Message,
        completed: &HashSet<String>,
        hasher: &mut DefaultHasher,
    ) {
        let ConversationItem::Assistant { items } = &message.content else {
            return;
        };
        let writing = matches!(message.status, MessageStatus::Streaming { .. });
        for item in items {
            if let AssistantItem::ScriptCall(call) = item
                && !completed.contains(call.call_id.as_str())
            {
                self.script_card(call.call_id.as_str(), writing)
                    .hash(hasher);
            }
        }
    }
}

pub(super) fn message_fingerprint(msg: &Message, completed: &HashSet<String>) -> u64 {
    let mut hasher = DefaultHasher::new();
    msg.id.as_str().hash(&mut hasher);
    msg.parent_id
        .as_ref()
        .map(|id| id.as_str())
        .hash(&mut hasher);
    match msg.role() {
        ChatRole::System => 0u8,
        ChatRole::User => 1u8,
        ChatRole::Assistant => 2u8,
        ChatRole::ToolCallResult => 3u8,
    }
    .hash(&mut hasher);
    match &msg.status {
        MessageStatus::Complete => 0u8.hash(&mut hasher),
        MessageStatus::Streaming { stream_id } => {
            1u8.hash(&mut hasher);
            stream_id.as_str().hash(&mut hasher);
        }
        MessageStatus::Cancelled => 2u8.hash(&mut hasher),
        MessageStatus::Failed => 3u8.hash(&mut hasher),
    }
    match &msg.content {
        ConversationItem::Assistant { items } => {
            for item in items {
                match item {
                    AssistantItem::Text { text, .. } => {
                        0u8.hash(&mut hasher);
                        text.hash(&mut hasher);
                    }
                    AssistantItem::ScriptCall(call) if !is_completed_call(item, completed) => {
                        1u8.hash(&mut hasher);
                        call.call_id.as_str().hash(&mut hasher);
                        call.input.hash(&mut hasher);
                    }
                    AssistantItem::ScriptCall(_) | AssistantItem::Reasoning { .. } => {}
                }
            }
        }
        ConversationItem::ScriptResult { outcome, .. } => {
            msg.display_text().hash(&mut hasher);
            (outcome.status.as_str(), outcome.exit_code).hash(&mut hasher);
        }
        content @ (ConversationItem::FileContext { .. }
        | ConversationItem::Compaction { .. }
        | ConversationItem::System { .. }
        | ConversationItem::User { .. }) => content.display_text().hash(&mut hasher),
    }
    hasher.finish()
}
