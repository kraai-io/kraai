use std::ops::Deref;
use std::sync::Arc;

use kraai_provider_core::RequestItem;
use kraai_types::{ConversationItem, Message, MessageId, MessageStatus};

#[derive(Clone)]
pub(crate) struct HistoryMessage {
    message: Arc<Message>,
    item: RequestItem,
}

impl HistoryMessage {
    pub(crate) fn item(&self) -> &RequestItem {
        &self.item
    }

    pub(crate) fn is_user(&self) -> bool {
        matches!(self.content, ConversationItem::User { .. })
    }
}

impl From<Message> for HistoryMessage {
    fn from(message: Message) -> Self {
        let message = Arc::new(message);
        Self {
            item: message.clone().into(),
            message,
        }
    }
}

impl Deref for HistoryMessage {
    type Target = Message;

    fn deref(&self) -> &Message {
        &self.message
    }
}

/// A stored message never changes once it stops streaming, and neither do its ancestors. So
/// whatever moved the tip in the meantime, a walk that starts at the stored tip and arrives at
/// one of these messages would read exactly these from there on.
#[derive(Default)]
pub(crate) struct TurnHistory {
    messages: Vec<HistoryMessage>,
    latest_user_before: Option<HistoryMessage>,
}

impl TurnHistory {
    pub(crate) fn new(
        from: &MessageId,
        newest_first: &[HistoryMessage],
        latest_user_before: Option<HistoryMessage>,
    ) -> Self {
        let mut expected = Some(from);
        let mut messages: Vec<_> = newest_first
            .iter()
            .take_while(|message| {
                let settled = !matches!(message.status, MessageStatus::Streaming { .. });
                let linked = expected == Some(&message.id);
                expected = message.parent_id.as_ref();
                settled && linked
            })
            .cloned()
            .collect();
        let complete = messages.len() == newest_first.len();
        messages.reverse();
        Self {
            messages,
            latest_user_before: latest_user_before.filter(|_| complete),
        }
    }

    pub(crate) fn get(&self, id: &MessageId) -> Option<&HistoryMessage> {
        self.position(id).and_then(|index| self.messages.get(index))
    }

    pub(crate) fn through(&self, id: &MessageId) -> Option<&[HistoryMessage]> {
        self.position(id)
            .and_then(|index| self.messages.get(..=index))
    }

    pub(crate) fn starts_at(&self, id: &MessageId) -> bool {
        self.messages.first().is_some_and(|first| &first.id == id)
    }

    pub(crate) fn latest_user_from(&self, next: &MessageId) -> Option<&HistoryMessage> {
        self.latest_user_before.as_ref().filter(|_| {
            self.messages
                .first()
                .and_then(|first| first.parent_id.as_ref())
                == Some(next)
        })
    }

    fn position(&self, id: &MessageId) -> Option<usize> {
        self.messages.iter().rposition(|message| &message.id == id)
    }
}

#[cfg(test)]
mod tests;
