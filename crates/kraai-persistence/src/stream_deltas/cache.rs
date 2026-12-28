use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use color_eyre::eyre::Result;
use kraai_types::{Message, MessageStatus};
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

struct Prefix {
    epoch: i64,
    through: i64,
    base: Box<str>,
    message: Message,
    bytes: usize,
}

impl StreamCache {
    fn take(&self, epoch: i64, through: i64, base: &str) -> Option<Prefix> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let index = entries.iter().position(|entry| {
            entry.epoch == epoch && entry.through <= through && entry.base.as_ref() == base
        })?;
        entries.remove(index)
    }

    fn store(&self, prefix: Prefix) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.epoch != prefix.epoch);
        if entries.len() == MAX_STREAMS {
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
                .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?,
            None => None,
        };
        let mut bytes = base.len();
        let mut after = None;
        let mut stored_base = None;
        if let (Some(cache), Some((epoch, through))) = (cache, stamp)
            && let Some(prefix) = cache.take(epoch, through, base)
        {
            if prefix.through == through {
                let snapshot = prefix.message.clone();
                cache.store(prefix);
                return Ok(snapshot);
            }
            stored_base = Some(prefix.base);
            message = prefix.message;
            bytes = prefix.bytes;
            after = Some(prefix.through);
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
            serde_json::from_str::<StreamDelta>(data)?.apply(&mut message)?;
            bytes = bytes.saturating_add(data.len());
            #[cfg(test)]
            if let Some(cache) = cache {
                cache
                    .replayed
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if let (Some(cache), Some((epoch, through))) = (cache, stamp)
            && bytes <= MAX_STREAM_BYTES
        {
            let snapshot = message.clone();
            cache.store(Prefix {
                epoch,
                through,
                base: stored_base.unwrap_or_else(|| base.into()),
                message,
                bytes,
            });
            return Ok(snapshot);
        }
        Ok(message)
    })
}
