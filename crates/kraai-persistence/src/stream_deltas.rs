use color_eyre::eyre::{Result, eyre};
use kraai_types::{
    AssistantItem, AssistantPhase, ConversationItem, Message, MessageId, TokenUsage,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

mod cache;
pub(crate) use cache::{StreamCache, read_message};

use crate::database::{LeaseTokens, assert_owner, bump_revision, record_session};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamDelta {
    Text {
        index: usize,
        phase: AssistantPhase,
        text: String,
    },
    Item {
        item: AssistantItem,
    },
    Usage {
        usage: TokenUsage,
        #[serde(default)]
        request_digest: Option<u64>,
    },
    ReasoningDropped {
        reasoning: Vec<u64>,
    },
    Reset,
}

impl StreamDelta {
    pub fn apply(&self, message: &mut Message) -> Result<()> {
        if let Self::Usage {
            usage,
            request_digest,
        } = self
        {
            if let Some(generation) = message.generation.as_mut() {
                generation.usage = Some(usage.clone());
                generation.request_digest = *request_digest;
            }
            return Ok(());
        }
        if let Self::ReasoningDropped { reasoning } = self {
            if let Some(generation) = message.generation.as_mut() {
                generation.dropped_reasoning.clone_from(reasoning);
            }
            return Ok(());
        }
        let ConversationItem::Assistant { items } = &mut message.content else {
            return Err(eyre!(
                "Stream delta targets non-assistant message {}",
                message.id
            ));
        };
        match self {
            Self::Reset => {
                items.clear();
                if let Some(generation) = message.generation.as_mut() {
                    generation.dropped_reasoning.clear();
                }
            }
            Self::Text { index, phase, text } if *index == items.len() => {
                items.push(AssistantItem::Text {
                    phase: *phase,
                    text: text.clone(),
                });
            }
            Self::Text { index, phase, text } => match items.get_mut(*index) {
                Some(AssistantItem::Text {
                    phase: stored,
                    text: stored_text,
                }) if stored == phase => stored_text.push_str(text),
                _ => {
                    return Err(eyre!(
                        "Stream delta targets missing text item {index} in message {}",
                        message.id
                    ));
                }
            },
            Self::Item { item } => items.push(item.clone()),
            Self::Usage { .. } | Self::ReasoningDropped { .. } => {}
        }
        Ok(())
    }

    pub fn coalesce(&mut self, next: Self) -> Option<Self> {
        match (self, next) {
            (
                Self::Text { index, phase, text },
                Self::Text {
                    index: next_index,
                    phase: next_phase,
                    text: next_text,
                },
            ) if *index == next_index && *phase == next_phase => {
                text.push_str(&next_text);
                None
            }
            (_, next) => Some(next),
        }
    }
}

pub(crate) fn append_stream_deltas(
    connection: &Connection,
    leases: &LeaseTokens,
    message_id: &MessageId,
    first_sequence: u64,
    deltas: &[StreamDelta],
) -> Result<()> {
    let session = record_session(connection, "message", message_id.as_str())?
        .ok_or_else(|| eyre!("Cannot stream into unlinked message {message_id}"))?;
    assert_owner(connection, leases, &session)?;
    let mut statement = connection.prepare_cached(
        "INSERT OR IGNORE INTO stream_deltas(message_id, sequence, data) VALUES (?1, ?2, ?3)",
    )?;
    let mut inserted = false;
    for (sequence, delta) in (first_sequence..).zip(deltas) {
        inserted |= statement.execute(params![
            message_id.as_str(),
            i64::try_from(sequence)?,
            serde_json::to_string(delta)?
        ])? != 0;
    }
    if inserted {
        bump_revision(connection, &session)?;
    }
    Ok(())
}

pub(crate) fn clear_stream_deltas(connection: &Connection, message_id: &str) -> Result<()> {
    let has_deltas: bool = connection
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM stream_deltas WHERE message_id = ?1)")?
        .query_row([message_id], |row| row.get(0))?;
    if !has_deltas {
        return Ok(());
    }
    connection
        .prepare_cached("DELETE FROM stream_deltas WHERE message_id = ?1")?
        .execute([message_id])?;
    Ok(())
}
