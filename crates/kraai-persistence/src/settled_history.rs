use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use color_eyre::eyre::Result;
use kraai_types::{MessageId, MessageStatus, RequestUsage, SessionId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::database::read_record;
use crate::history::HistoryChain;
use crate::outline::MessageOutline;

const USAGE_AFTER: &str = "SELECT rowid, id, data FROM records
    WHERE session_id = ?1 AND kind = 'usage' AND rowid > ?2 ORDER BY rowid";

/// `through` and the messages before it, none of which is streaming. Nothing rewrites a message
/// that stopped streaming, or the usage record of its request, so this stays right for as long as
/// `through` is in the chat.
struct SettledHistory {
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
pub(crate) struct SettledHistories(Mutex<HashMap<SessionId, Arc<SettledHistory>>>);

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
        let settled = self.current(connection, session)?;
        let through = settled.as_ref().map(|settled| &settled.through);
        let mut older = chain.outlines_before(through)?;
        let settled = settled.filter(|_| chain.next_id().is_some());

        let mut requests: BTreeMap<MessageId, RequestUsage> = BTreeMap::new();
        let mut records = HashMap::new();
        let mut last_usage = None;
        if let Some(settled) = &settled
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
        if let Some(settled) = &settled {
            older.extend(settled.relevant.iter().cloned());
        }
        let mut reported = false;
        older.retain(|message| {
            let latest_report = message.reports_usage() && !std::mem::replace(&mut reported, true);
            latest_report
                || is_streaming(message)
                || (message.generation.is_some() && !requests.contains_key(&message.id))
        });
        if !newly_older.is_empty()
            && !older.iter().any(is_streaming)
            && let Some(through) = newest
        {
            let is_settled = |id: &MessageId| {
                newly_older.contains(id)
                    || settled
                        .as_ref()
                        .is_some_and(|settled| settled.requests.contains_key(id))
            };
            let (settled, unsettled): (BTreeMap<_, _>, BTreeMap<_, _>) = requests
                .iter()
                .map(|(id, request)| (id.clone(), request.clone()))
                .partition(|(id, _)| is_settled(id));
            self.lock().insert(
                session.clone(),
                Arc::new(SettledHistory {
                    through,
                    relevant: older.clone(),
                    requests: settled,
                    unsettled: unsettled
                        .keys()
                        .filter_map(|id| records.remove(id))
                        .collect(),
                    last_usage,
                }),
            );
        }
        Ok((older, requests))
    }

    /// Another reader may have seen newer usage than `connection` does, and left out the messages
    /// it belongs to.
    fn current(
        &self,
        connection: &Connection,
        session: &SessionId,
    ) -> Result<Option<Arc<SettledHistory>>> {
        let settled = self.lock().get(session).cloned();
        if let Some(settled) = &settled
            && let Some(row) = &settled.last_usage
            && !row.is_current(connection)?
        {
            return Ok(None);
        }
        Ok(settled)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, Arc<SettledHistory>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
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
