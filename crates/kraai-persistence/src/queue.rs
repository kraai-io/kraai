use color_eyre::eyre::Result;
use kraai_types::{MessageContent, ModelSelection, SessionId};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::SqliteSessionStore;
use crate::database::assert_owner;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub content: MessageContent,
    pub selection: ModelSelection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueuedEntry {
    pub sequence: i64,
    pub message: QueuedMessage,
}

fn advance_sequence(connection: &Connection, session: &SessionId) -> Result<i64> {
    // A cancelled preparation may still consume its prefix after the queue was emptied.
    // Older databases numbered queue entries independently of the session revision.
    Ok(connection
        .prepare_cached(
            "UPDATE sessions SET revision = MAX(revision,
                COALESCE((SELECT MAX(sequence) FROM queued_messages WHERE session_id = ?1), 0)
             ) + 1 WHERE id = ?1 RETURNING revision",
        )?
        .query_row([session.as_str()], |row| row.get(0))?)
}

pub(crate) fn consume_queued_messages(
    connection: &Connection,
    session: &SessionId,
    through: i64,
) -> Result<()> {
    advance_sequence(connection, session)?;
    connection
        .prepare_cached("DELETE FROM queued_messages WHERE session_id = ?1 AND sequence <= ?2")?
        .execute(params![session.as_str(), through])?;
    Ok(())
}

pub(crate) fn queue_count(connection: &Connection, session: &SessionId) -> Result<usize> {
    let count: i64 = connection
        .prepare_cached("SELECT COUNT(*) FROM queued_messages WHERE session_id = ?1")?
        .query_row([session.as_str()], |row| row.get(0))?;
    Ok(usize::try_from(count)?)
}

impl SqliteSessionStore {
    pub async fn enqueue_message(
        &self,
        session_id: &SessionId,
        message: &QueuedMessage,
    ) -> Result<usize> {
        let (session, data) = (session_id.clone(), serde_json::to_string(message)?);
        self.database
            .transaction(move |transaction, leases| {
                assert_owner(transaction, leases, &session)?;
                let sequence = advance_sequence(transaction, &session)?;
                transaction.prepare_cached(
                    "INSERT INTO queued_messages(session_id, sequence, data) VALUES (?1, ?2, ?3)",
                )?.execute(params![session.as_str(), sequence, data])?;
                queue_count(transaction, &session)
            })
            .await
    }

    pub async fn queued_messages(&self, session_id: &SessionId) -> Result<Vec<QueuedEntry>> {
        let session = session_id.clone();
        self.database
            .read(move |connection, _| {
                let mut statement = connection.prepare_cached(
                    "SELECT sequence, data FROM queued_messages WHERE session_id = ?1 ORDER BY sequence",
                )?;
                let rows = statement.query_map([session.as_str()], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?;
                rows.map(|row| {
                    let (sequence, data) = row?;
                    Ok(QueuedEntry {
                        sequence,
                        message: serde_json::from_str(&data)?,
                    })
                })
                .collect()
            })
            .await
    }

    pub async fn has_queued_messages(&self, session_id: &SessionId) -> Result<bool> {
        let session = session_id.clone();
        self.database
            .read(move |connection, _| {
                Ok(connection
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM queued_messages WHERE session_id = ?1)",
                    )?
                    .query_row([session.as_str()], |row| row.get(0))?)
            })
            .await
    }

    pub async fn clear_queued_messages(&self, session_id: &SessionId) -> Result<bool> {
        let session = session_id.clone();
        self.database
            .transaction(move |transaction, leases| {
                assert_owner(transaction, leases, &session)?;
                if queue_count(transaction, &session)? == 0 {
                    return Ok(false);
                }
                consume_queued_messages(transaction, &session, i64::MAX)?;
                Ok(true)
            })
            .await
    }
}
