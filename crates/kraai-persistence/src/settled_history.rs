use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use color_eyre::eyre::Result;
use kraai_types::{
    MessageId, MessageStatus, ModelOptionValue, RequestUsage, SessionId, TokenUsage,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::database::read_record;
use crate::history::HistoryChain;
use crate::outline::MessageOutline;

const MAX_SESSIONS: usize = 16;
const MAX_ESTIMATED_BYTES: usize = 8 * 1024 * 1024;

const USAGE_AFTER: &str = "SELECT rowid, id, data FROM records
    WHERE session_id = ?1 AND kind = 'usage' AND rowid > ?2 ORDER BY rowid";

/// `through` and the messages before it, none of which is streaming. Nothing rewrites a message
/// that stopped streaming, or the usage record of its request, so this stays right for as long as
/// `through` is in the chat.
struct SettledHistory {
    session: SessionId,
    estimated_bytes: usize,
    through: MessageId,
    relevant: Vec<MessageOutline>,
    requests: BTreeMap<MessageId, RequestUsage>,
    /// Records of requests that do not belong to these messages, so they can still change.
    unsettled: Vec<String>,
    last_usage: Option<UsageRow>,
}

/// SQLite numbers a new row after the highest one, and only deleting the chat deletes its usage,
/// so every later record has a higher number. A VACUUM can renumber rows, which `id` reveals.
#[derive(Clone)]
struct UsageRow {
    number: i64,
    id: String,
}

#[derive(Default)]
pub(crate) struct SettledHistories(Mutex<VecDeque<Arc<SettledHistory>>>);

impl SettledHistories {
    /// Reads the rest of `chain` and the requests of the session, except for what an earlier call
    /// already read and cannot have changed.
    pub(crate) fn read(
        &self,
        connection: &Connection,
        session: &SessionId,
        mut chain: HistoryChain<'_>,
    ) -> Result<(Vec<MessageOutline>, BTreeMap<MessageId, RequestUsage>)> {
        let newest = chain.next_id().cloned();
        let cached = self.retained(session);
        let settled = match cached.as_ref() {
            Some(entry) if entry.is_current(connection)? => Some(entry),
            _ => None,
        };
        let through = settled.map(|settled| &settled.through);
        let mut older = chain.outlines_before(through)?;
        let settled = settled.filter(|_| chain.next_id().is_some());

        let mut requests: BTreeMap<MessageId, RequestUsage> = BTreeMap::new();
        let mut records = HashMap::new();
        let mut last_usage = None;
        if let Some(settled) = settled
            && let Some(row) = &settled.last_usage
        {
            requests.clone_from(&settled.requests);
            for id in &settled.unsettled {
                if let Some(request) = read_record::<RequestUsage>(connection, "usage", id)? {
                    records.insert(request.message_id.clone(), id.clone());
                    requests.insert(request.message_id.clone(), request);
                }
            }
            last_usage = Some(row.clone());
        }
        let after = last_usage.as_ref().map_or(i64::MIN, |row| row.number);
        let mut statement = connection.prepare_cached(USAGE_AFTER)?;
        let mut rows = statement.query(params![session.as_str(), after])?;
        while let Some(row) = rows.next()? {
            let request: RequestUsage = serde_json::from_str(&row.get::<_, String>(2)?)?;
            let id: String = row.get(1)?;
            records.insert(request.message_id.clone(), id.clone());
            last_usage = Some(UsageRow {
                number: row.get(0)?,
                id,
            });
            requests.insert(request.message_id.clone(), request);
        }

        let newly_older: HashSet<_> = older.iter().map(|message| message.id.clone()).collect();
        if let Some(settled) = settled {
            older.extend(settled.relevant.iter().cloned());
        }
        let mut reported = false;
        older.retain(|message| {
            let latest_report = message.reports_usage() && !std::mem::replace(&mut reported, true);
            latest_report
                || is_streaming(message)
                || (message.generation.is_some() && !requests.contains_key(&message.id))
        });
        let next = if !newly_older.is_empty()
            && !older.iter().any(is_streaming)
            && let Some(through) = newest
        {
            SettledHistory::for_cache(
                session,
                through,
                &older,
                &requests,
                records,
                last_usage,
                |id| {
                    newly_older.contains(id)
                        || settled.is_some_and(|settled| settled.requests.contains_key(id))
                },
            )
            .map(Arc::new)
        } else {
            settled.cloned()
        };
        self.update(cached.as_ref(), next);
        Ok((older, requests))
    }

    fn retained(&self, session: &SessionId) -> Option<Arc<SettledHistory>> {
        self.lock()
            .iter()
            .rev()
            .find(|entry| &entry.session == session)
            .cloned()
    }

    fn update(&self, cached: Option<&Arc<SettledHistory>>, next: Option<Arc<SettledHistory>>) {
        if cached.is_none() && next.is_none() {
            return;
        }
        let mut evicted = Vec::new();
        let mut entries = self.lock();
        if let Some(previous) = cached {
            let Some(index) = entries
                .iter()
                .rposition(|entry| Arc::ptr_eq(entry, previous))
            else {
                return;
            };
            entries.remove(index);
        } else if let Some(next) = &next
            && entries.iter().any(|entry| entry.session == next.session)
        {
            return;
        }
        let Some(next) = next else {
            return;
        };
        let mut bytes = next.estimated_bytes
            + entries
                .iter()
                .map(|entry| entry.estimated_bytes)
                .sum::<usize>();
        while (entries.len() >= MAX_SESSIONS || bytes > MAX_ESTIMATED_BYTES)
            && let Some(oldest) = entries.pop_front()
        {
            bytes -= oldest.estimated_bytes;
            evicted.push(oldest);
        }
        entries.push_back(next);
        drop(entries);
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<Arc<SettledHistory>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SettledHistory {
    /// Another reader may have seen newer usage than `connection` does, and left out the messages
    /// it belongs to.
    fn is_current(&self, connection: &Connection) -> Result<bool> {
        match &self.last_usage {
            Some(row) => row.is_current(connection),
            None => Ok(true),
        }
    }

    fn for_cache(
        session: &SessionId,
        through: MessageId,
        relevant: &[MessageOutline],
        requests: &BTreeMap<MessageId, RequestUsage>,
        mut records: HashMap<MessageId, String>,
        last_usage: Option<UsageRow>,
        is_settled: impl Fn(&MessageId) -> bool,
    ) -> Option<Self> {
        let mut estimated_bytes = size_of::<Self>()
            + session.as_str().len()
            + through.as_str().len()
            + last_usage.as_ref().map_or(0, |row| row.id.len())
            + relevant.iter().map(outline_bytes).sum::<usize>();
        if estimated_bytes > MAX_ESTIMATED_BYTES {
            return None;
        }
        let mut settled = BTreeMap::new();
        let mut unsettled = Vec::new();
        for (id, request) in requests {
            if is_settled(id) {
                estimated_bytes += size_of::<MessageId>()
                    + id.as_str().len()
                    + size_of::<RequestUsage>()
                    + request.provider_id.as_str().len()
                    + request.model_id.as_str().len()
                    + usage_bytes(request.usage.as_ref());
                if estimated_bytes > MAX_ESTIMATED_BYTES {
                    return None;
                }
                settled.insert(id.clone(), request.clone());
            } else {
                let record_id = records.remove(id)?;
                estimated_bytes += size_of::<String>() + record_id.len();
                if estimated_bytes > MAX_ESTIMATED_BYTES {
                    return None;
                }
                unsettled.push(record_id);
            }
        }
        Some(Self {
            session: session.clone(),
            estimated_bytes,
            through,
            relevant: relevant.to_vec(),
            requests: settled,
            unsettled,
            last_usage,
        })
    }
}

fn outline_bytes(message: &MessageOutline) -> usize {
    let mut bytes = size_of::<MessageOutline>()
        + message.id.as_str().len()
        + message.parent_id.as_ref().map_or(0, |id| id.as_str().len());
    if let Some(generation) = &message.generation {
        bytes += generation.provider_id.as_str().len()
            + generation.model_id.as_str().len()
            + usage_bytes(generation.usage.as_ref());
        for (key, value) in &generation.options {
            bytes += size_of::<(String, ModelOptionValue)>() + key.len();
            if let ModelOptionValue::Choice(value) = value {
                bytes += value.len();
            }
        }
    }
    bytes
}

fn usage_bytes(usage: Option<&TokenUsage>) -> usize {
    usage
        .and_then(|usage| usage.cost.as_ref())
        .map_or(0, |cost| cost.source.len())
}

impl UsageRow {
    fn is_current(&self, connection: &Connection) -> Result<bool> {
        let id: Option<String> = connection
            .prepare_cached("SELECT id FROM records WHERE rowid = ?1 AND kind = 'usage'")?
            .query_row([self.number], |row| row.get(0))
            .optional()?;
        Ok(id.as_ref() == Some(&self.id))
    }
}

fn is_streaming(message: &MessageOutline) -> bool {
    matches!(message.status, MessageStatus::Streaming { .. })
}

#[cfg(test)]
mod tests;
