use std::path::PathBuf;

use color_eyre::eyre::{Result, ensure, eyre};
use kraai_execution_types::DomainError;
use kraai_types::SessionId;
use rusqlite::{Connection, params};

use crate::sessions::{read_session, save_session};
use crate::{SessionMeta, SqliteSessionStore};

pub struct ForkRequest {
    pub source: SessionId,
    pub id: SessionId,
    pub workspace_dir: PathBuf,
    pub created_at: u64,
}

impl SqliteSessionStore {
    pub async fn fork(&self, request: ForkRequest) -> Result<SessionMeta> {
        self.database
            .transaction(move |transaction, _| {
                let ForkRequest {
                    source,
                    id,
                    workspace_dir,
                    created_at,
                } = request;
                let mut session = read_session(transaction, &source)?.ok_or_else(|| {
                    eyre!(DomainError::not_found(format!(
                        "Session not found: {source}"
                    )))
                })?;
                let running: bool = transaction
                    .prepare_cached("SELECT lease_active FROM sessions WHERE id = ?1")?
                    .query_row([source.as_str()], |row| row.get(0))?;
                ensure!(
                    !running,
                    DomainError::conflict(format!(
                        "Cannot fork session {source} while a turn is running"
                    ))
                );
                session.forked_from.push(source.clone());
                let fork = SessionMeta {
                    revision: 0,
                    id,
                    workspace_dir,
                    created_at,
                    updated_at: created_at,
                    ..session
                };
                save_session(transaction, &fork, 0)?;
                crate::context::fork(transaction, &source, &fork.id)?;
                crate::compaction::fork(transaction, &source, &fork.id)?;
                copy_usage(transaction, &source, &fork.id)?;
                read_session(transaction, &fork.id)?
                    .ok_or_else(|| eyre!("Forked session {} was not saved", fork.id))
            })
            .await
    }

    /// The given sessions that are deleted and that no fork was made from either.
    pub async fn abandoned(&self, sessions: Vec<SessionId>) -> Result<Vec<SessionId>> {
        self.database
            .read(move |connection, _| {
                let mut kept = connection.prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)
                     OR EXISTS(SELECT 1 FROM sessions, json_each(sessions.data, '$.forked_from')
                         WHERE json_each.value = ?1)",
                )?;
                let mut abandoned = Vec::new();
                for session in sessions {
                    if !kept.query_row([session.as_str()], |row| row.get::<_, bool>(0))? {
                        abandoned.push(session);
                    }
                }
                Ok(abandoned)
            })
            .await
    }
}

fn copy_usage(connection: &Connection, source: &SessionId, fork: &SessionId) -> Result<()> {
    connection.execute(
        "WITH RECURSIVE history(id) AS (
            SELECT tip_id FROM sessions WHERE id = ?2 AND tip_id IS NOT NULL
            UNION SELECT json_extract(records.data, '$.parent_id') FROM records JOIN history ON records.id = history.id
            WHERE records.kind = 'message' AND json_extract(records.data, '$.parent_id') IS NOT NULL
        ) INSERT INTO records(kind, id, session_id, data)
        SELECT kind, ?2 || ':' || json_extract(data, '$.message_id'), ?2, data FROM records
        WHERE session_id = ?1 AND kind = 'usage'
        AND json_extract(data, '$.message_id') IN (SELECT id FROM history)",
        params![source.as_str(), fork.as_str()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
