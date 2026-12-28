use color_eyre::eyre::Result;
use kraai_types::{
    ChatRole, ConversationItem, Message, MessageGeneration, MessageId, MessageStatus,
};
use rusqlite::Connection;
use serde::Deserialize;

use crate::database::read_record;
use crate::stream_deltas::{StreamCache, read_message};

#[derive(Debug, Clone, Deserialize)]
pub struct MessageOutline {
    pub id: MessageId,
    pub(crate) parent_id: Option<MessageId>,
    content: ContentOutline,
    pub status: MessageStatus,
    #[serde(default)]
    pub generation: Option<MessageGeneration>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
struct ContentOutline {
    #[serde(rename = "type")]
    kind: ContentKind,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ContentKind {
    FileContext,
    Compaction,
    System,
    User,
    Assistant,
    ScriptResult,
}

impl MessageOutline {
    pub fn reports_usage(&self) -> bool {
        self.role() == ChatRole::Assistant
            && !matches!(self.status, MessageStatus::Streaming { .. })
            && self
                .generation
                .as_ref()
                .is_some_and(|generation| generation.usage.is_some())
    }

    pub fn role(&self) -> ChatRole {
        match self.content.kind {
            ContentKind::System => ChatRole::System,
            ContentKind::User | ContentKind::FileContext => ChatRole::User,
            ContentKind::Assistant | ContentKind::Compaction => ChatRole::Assistant,
            ContentKind::ScriptResult => ChatRole::ToolCallResult,
        }
    }
}

impl From<Message> for MessageOutline {
    fn from(message: Message) -> Self {
        let kind = match message.content {
            ConversationItem::FileContext { .. } => ContentKind::FileContext,
            ConversationItem::Compaction { .. } => ContentKind::Compaction,
            ConversationItem::System { .. } => ContentKind::System,
            ConversationItem::User { .. } => ContentKind::User,
            ConversationItem::Assistant { .. } => ContentKind::Assistant,
            ConversationItem::ScriptResult { .. } => ContentKind::ScriptResult,
        };
        Self {
            id: message.id,
            parent_id: message.parent_id,
            content: ContentOutline { kind },
            status: message.status,
            generation: message.generation,
        }
    }
}

pub(crate) fn read_outline(
    connection: &Connection,
    id: &str,
    streams: Option<&StreamCache>,
) -> Result<Option<MessageOutline>> {
    let outline = read_record::<MessageOutline>(connection, "message", id)?;
    if outline
        .as_ref()
        .is_some_and(|outline| matches!(outline.status, MessageStatus::Streaming { .. }))
    {
        return Ok(read_message(connection, id, streams)?.map(Into::into));
    }
    Ok(outline)
}

#[cfg(test)]
mod tests;
