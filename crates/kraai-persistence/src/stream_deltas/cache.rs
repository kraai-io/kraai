use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use color_eyre::eyre::Result;
use kraai_types::{ConversationItem, Message, MessageId, MessageStatus};
use rusqlite::{Connection, OptionalExtension, params};

use super::StreamDelta;
use crate::database::read_record_with;

const MAX_STREAMS: usize = 16;
const MAX_STREAM_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct StreamCache {
    entries: Mutex<VecDeque<Prefix>>,
    #[cfg(test)]
    pub(crate) replayed: std::sync::atomic::AtomicUsize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Stamp {
    epoch: i64,
    through: i64,
}

struct Prefix {
    stamp: Stamp,
    base: Box<str>,
    message: Message,
    content_bytes: usize,
    usage_bytes: usize,
}

impl StreamCache {
    fn lock(&self) -> MutexGuard<'_, VecDeque<Prefix>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn evict_where(&self, finished: impl Fn(&MessageId) -> bool) {
        self.lock().retain(|entry| !finished(&entry.message.id));
    }

    fn take(&self, id: &MessageId, stamp: Stamp, base: &str) -> Option<Prefix> {
        let mut entries = self.lock();
        let index = entries
            .iter()
            .position(|entry| entry.message.id == *id && entry.stamp <= stamp)?;
        let prefix = entries.remove(index)?;
        drop(entries);
        (prefix.stamp.epoch == stamp.epoch && prefix.base.as_ref() == base).then_some(prefix)
    }

    fn store(&self, prefix: Prefix) {
        let mut entries = self.lock();
        if let Some((index, existing)) = entries
            .iter()
            .enumerate()
            .find(|(_, entry)| entry.message.id == prefix.message.id)
        {
            if existing.stamp > prefix.stamp {
                return;
            }
            entries.remove(index);
        } else if entries.len() == MAX_STREAMS {
            entries.pop_front();
        }
        entries.push_back(prefix);
    }
}

pub(crate) fn read_message(
    connection: &Connection,
    id: &str,
    cache: Option<&StreamCache>,
) -> Result<Option<Message>> {
    read_record_with(connection, "message", id, |base| {
        let mut message: Message = serde_json::from_str(base)?;
        if !matches!(message.status, MessageStatus::Streaming { .. }) {
            return Ok(message);
        }
        let stamp = match cache {
            Some(_) => connection
                .prepare_cached(
                    "SELECT epoch, through FROM stream_prefixes
                     WHERE message_id = ?1 AND typeof(through) = 'integer'",
                )?
                .query_row([id], |row| {
                    Ok(Stamp {
                        epoch: row.get(0)?,
                        through: row.get(1)?,
                    })
                })
                .optional()?,
            None => None,
        };
        let mut content_bytes = 0usize;
        let mut usage_bytes = 0;
        let mut after = None;
        let mut stored_base = None;
        if let (Some(cache), Some(stamp)) = (cache, stamp)
            && let Some(prefix) = cache.take(&message.id, stamp, base)
        {
            if prefix.stamp == stamp {
                let snapshot = prefix.message.clone();
                cache.store(prefix);
                return Ok(snapshot);
            }
            stored_base = Some(prefix.base);
            message = prefix.message;
            content_bytes = prefix.content_bytes;
            usage_bytes = prefix.usage_bytes;
            after = Some(prefix.stamp.through);
        }

        let mut statement = connection.prepare_cached(if after.is_some() {
            "SELECT data FROM stream_deltas WHERE message_id = ?1 AND sequence > ?2 ORDER BY sequence"
        } else {
            "SELECT data FROM stream_deltas WHERE message_id = ?1 ORDER BY sequence"
        })?;
        let mut rows = match after {
            Some(sequence) => statement.query(params![id, sequence])?,
            None => statement.query([id])?,
        };
        while let Some(row) = rows.next()? {
            let data = row.get_ref(0)?.as_str()?;
            let delta: StreamDelta = serde_json::from_str(data)?;
            delta.apply(&mut message)?;
            match delta {
                StreamDelta::Reset => {
                    content_bytes = 0;
                    if let ConversationItem::Assistant { items } = &mut message.content {
                        items.shrink_to_fit();
                    }
                }
                StreamDelta::Usage { .. } => usage_bytes = data.len(),
                StreamDelta::Text { .. }
                | StreamDelta::Item { .. }
                | StreamDelta::ReasoningDropped { .. } => {
                    content_bytes = content_bytes.saturating_add(data.len());
                }
            }
            #[cfg(test)]
            if let Some(cache) = cache {
                cache
                    .replayed
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if let (Some(cache), Some(stamp)) = (cache, stamp)
            && base
                .len()
                .saturating_add(content_bytes)
                .saturating_add(usage_bytes)
                <= MAX_STREAM_BYTES
        {
            let snapshot = message.clone();
            cache.store(Prefix {
                stamp,
                base: stored_base.unwrap_or_else(|| base.into()),
                message,
                content_bytes,
                usage_bytes,
            });
            return Ok(snapshot);
        }
        Ok(message)
    })
}

#[cfg(test)]
mod tests;
