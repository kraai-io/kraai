use crate::MessageStore;
use crate::database::{Database, LeaseTokens, assert_owner};
use crate::keyed_locks::KeyedLocks;
use crate::message_references::message_referenced;
use color_eyre::eyre::{Result, ensure};
use kraai_types::{Message, MessageId, SessionId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::OwnedMutexGuard;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    #[serde(skip)]
    pub revision: i64,
    pub id: SessionId,
    pub tip_id: Option<MessageId>,
    pub workspace_dir: PathBuf,
    pub created_at: u64,
    pub updated_at: u64,
    pub title: Option<String>,
    #[serde(default)]
    pub selected_profile_id: Option<String>,
    #[serde(default)]
    pub selected_model: Option<kraai_types::ModelSelection>,
    /// The sessions whose history this one starts with, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forked_from: Vec<SessionId>,
}

impl SessionMeta {
    pub fn prompt_cache_key(&self) -> String {
        self.forked_from.first().unwrap_or(&self.id).to_string()
    }
}

#[async_trait::async_trait]
pub trait SessionStore: Send + Sync {
    async fn list(&self) -> Result<Vec<SessionMeta>>;

    async fn get(&self, id: &SessionId) -> Result<Option<SessionMeta>>;

    async fn save(&self, session: &SessionMeta) -> Result<()>;

    async fn save_if_tip_matches(
        &self,
        session: &SessionMeta,
        expected_tip: Option<&MessageId>,
    ) -> Result<bool>;

    async fn link_message_if_tip_matches(
        &self,
        session: &SessionMeta,
        expected_tip: Option<&MessageId>,
    ) -> Result<bool>;

    async fn remove_queued_messages(&self, session_id: &SessionId, through: i64) -> Result<()>;

    async fn lock_message_mutation(&self, id: &MessageId) -> OwnedMutexGuard<()>;

    async fn delete_unreferenced_messages(&self, ids: &[MessageId]) -> Result<()>;

    async fn delete(&self, id: &SessionId) -> Result<()>;
}

pub struct SqliteSessionStore {
    pub(crate) database: Database,
    message_mutations: KeyedLocks<MessageId>,
    pub(crate) turn_lease_duration: Duration,
}

impl SqliteSessionStore {
    pub fn new(data_dir: &Path, message_store: Arc<dyn MessageStore>) -> Self {
        Self::with_database(
            message_store
                .sqlite_database()
                .unwrap_or_else(|| Database::new(data_dir)),
            crate::LEASE_DURATION,
        )
    }

    pub fn sqlite_database(&self) -> crate::SqliteDatabase {
        self.database.clone()
    }

    pub(crate) fn with_database(database: Database, turn_lease_duration: Duration) -> Self {
        Self {
            database,
            message_mutations: KeyedLocks::default(),
            turn_lease_duration,
        }
    }

    pub(crate) async fn load(&self) -> Result<()> {
        self.database.run(|_, _| Ok(())).await
    }

    pub async fn recent_user_inputs(&self, limit: usize) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.database
            .read(move |connection, _| {
                let mut statement = connection.prepare_cached(
                    "SELECT json_extract(data, '$.content.content')
                        FROM records INDEXED BY records_user_messages
                        WHERE kind = 'message' AND json_valid(data)
                        AND json_extract(data, '$.content.type') = 'user'
                        ORDER BY id DESC",
                )?;
                let mut rows = statement.query([])?;
                let mut inputs = Vec::new();
                while inputs.len() < limit
                    && let Some(row) = rows.next()?
                {
                    let content: kraai_types::MessageContent =
                        serde_json::from_str(&row.get::<_, String>(0)?)?;
                    let text = content.text_only();
                    let text = text.trim();
                    if !text.is_empty() {
                        inputs.push(text.to_owned());
                    }
                }
                Ok(inputs)
            })
            .await
    }

    async fn update(
        &self,
        session: &SessionMeta,
        expected: Option<Option<MessageId>>,
        require_message: bool,
    ) -> Result<bool> {
        let session = session.clone();
        self.database.transaction(move |transaction, leases| {
            assert_owner(transaction, leases, &session.id)?;
            let current = read_session(transaction, &session.id)?;
            if let Some(expected) = expected
                && current.as_ref().is_none_or(|current| current.tip_id != expected) {
                return Ok(false);
            }
            assert_session_revision(current.as_ref(), &session)?;
            if require_message && let Some(tip) = &session.tip_id {
                ensure!(crate::database::read_record::<Message>(transaction, "message", tip.as_str())?.is_some(),
                    "Cannot link missing message {tip}");
            }
            save_session(transaction, &session, 0)?;
            if !require_message && current.is_some_and(|current| current.tip_id != session.tip_id) {
                crate::compaction::delete_outside_history(transaction, &session.id)?;
            }
            if let Some(tip) = &session.tip_id {
                transaction
                    .prepare_cached("UPDATE records SET session_id = COALESCE(session_id, ?1) WHERE kind = 'message' AND id = ?2")?
                    .execute(params![session.id.as_str(), tip.as_str()])?;
            }
            Ok(true)
        }).await
    }
}

pub(crate) fn assert_session_revision(
    current: Option<&SessionMeta>,
    updated: &SessionMeta,
) -> Result<()> {
    match current {
        Some(current) => ensure!(
            current.revision == updated.revision,
            kraai_execution_types::DomainError::conflict("Session changed while updating metadata")
        ),
        None => ensure!(
            updated.revision == 0,
            kraai_execution_types::DomainError::not_found(format!(
                "Session not found: {}",
                updated.id
            ))
        ),
    }
    Ok(())
}

pub(crate) fn read_session(connection: &Connection, id: &SessionId) -> Result<Option<SessionMeta>> {
    let row: Option<(String, i64)> = connection
        .prepare_cached("SELECT data, metadata_revision FROM sessions WHERE id = ?1")?
        .query_row([id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    row.map(|(json, revision)| {
        let mut session: SessionMeta = serde_json::from_str(&json)?;
        session.revision = revision;
        Ok(session)
    })
    .transpose()
}

pub(crate) fn save_session(
    connection: &Connection,
    session: &SessionMeta,
    fresh_messages: i64,
) -> Result<()> {
    connection.prepare_cached("INSERT INTO sessions(id, data, tip_id, revision, metadata_revision) VALUES (?1, ?2, ?3, 1, 1)
        ON CONFLICT(id) DO UPDATE SET data = excluded.data, tip_id = excluded.tip_id, revision = sessions.revision + 1 + ?4, metadata_revision = sessions.metadata_revision + 1")?
        .execute(params![session.id.as_str(), serde_json::to_string(session)?, session.tip_id.as_ref().map(MessageId::as_str), fresh_messages])?;
    Ok(())
}

fn delete_unreferenced(connection: &Connection, leases: &LeaseTokens, id: &str) -> Result<()> {
    if message_referenced(connection, id)? {
        return Ok(());
    }
    delete_message_records(connection, leases, id)
}

fn delete_message_records(connection: &Connection, leases: &LeaseTokens, id: &str) -> Result<()> {
    if let Some(session) = crate::database::record_session(connection, "message", id)?
        && read_session(connection, &session)?.is_some()
    {
        assert_owner(connection, leases, &session)?;
    }
    connection.execute(
        "DELETE FROM records WHERE kind = 'message' AND id = ?1",
        [id],
    )?;
    crate::stream_deltas::clear_stream_deltas(connection, id)?;
    Ok(())
}

#[async_trait::async_trait]
impl SessionStore for SqliteSessionStore {
    async fn list(&self) -> Result<Vec<SessionMeta>> {
        self.database.read(|connection, _| {
            let mut statement = connection.prepare("SELECT data, metadata_revision FROM sessions ORDER BY json_extract(data, '$.updated_at') DESC, id")?;
            let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
            rows.map(|row| {
                let (json, revision) = row?;
                let mut session: SessionMeta = serde_json::from_str(&json)?;
                session.revision = revision;
                Ok(session)
            }).collect()
        }).await
    }

    async fn get(&self, id: &SessionId) -> Result<Option<SessionMeta>> {
        let id = id.clone();
        self.database
            .read(move |connection, _| read_session(connection, &id))
            .await
    }

    async fn save(&self, session: &SessionMeta) -> Result<()> {
        self.update(session, None, false).await.map(|_| ())
    }

    async fn save_if_tip_matches(
        &self,
        session: &SessionMeta,
        expected_tip: Option<&MessageId>,
    ) -> Result<bool> {
        self.update(session, Some(expected_tip.cloned()), false)
            .await
    }

    async fn link_message_if_tip_matches(
        &self,
        session: &SessionMeta,
        expected_tip: Option<&MessageId>,
    ) -> Result<bool> {
        self.update(session, Some(expected_tip.cloned()), true)
            .await
    }

    async fn delete(&self, id: &SessionId) -> Result<()> {
        let id = id.clone();
        self.database.transaction(move |transaction, leases| {
            assert_owner(transaction, leases, &id)?;
            let id = id.as_str();
            let message_ids: Vec<String> = {
                let mut statement = transaction.prepare("WITH RECURSIVE history(id) AS (
                    SELECT tip_id FROM sessions WHERE id = ?1 AND tip_id IS NOT NULL
                    UNION SELECT json_extract(records.data, '$.parent_id') FROM records JOIN history ON records.id = history.id
                    WHERE records.kind = 'message' AND json_extract(records.data, '$.parent_id') IS NOT NULL
                ), retained_history(id) AS (
                    SELECT tip_id FROM sessions WHERE id != ?1 AND tip_id IS NOT NULL
                    UNION SELECT json_extract(records.data, '$.parent_id') FROM records JOIN retained_history ON records.id = retained_history.id
                    WHERE records.kind = 'message' AND json_extract(records.data, '$.parent_id') IS NOT NULL
                ) SELECT id FROM history UNION SELECT id FROM records WHERE kind = 'message' AND session_id = ?1
                EXCEPT SELECT id FROM retained_history")?;
                statement.query_map([id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            transaction.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
            transaction.execute("DELETE FROM queued_messages WHERE session_id = ?1", [id])?;
            for message in message_ids { delete_message_records(transaction, leases, &message)?; }
            transaction.execute("DELETE FROM execution_output WHERE execution_id IN (SELECT id FROM records WHERE kind = 'execution' AND session_id = ?1)", [id])?;
            transaction.execute("DELETE FROM execution_sources WHERE execution_id IN (SELECT id FROM records WHERE kind = 'execution' AND session_id = ?1)", [id])?;
            transaction.execute("DELETE FROM context_texts WHERE session_id = ?1", [id])?;
            transaction.execute("DELETE FROM records WHERE session_id = ?1 AND kind != 'message'", [id])?;
            Ok(())
        }).await
    }

    async fn remove_queued_messages(&self, session_id: &SessionId, through: i64) -> Result<()> {
        let session = session_id.clone();
        self.database
            .transaction(move |transaction, leases| {
                assert_owner(transaction, leases, &session)?;
                crate::queue::consume_queued_messages(transaction, &session, through)
            })
            .await
    }

    async fn lock_message_mutation(&self, id: &MessageId) -> OwnedMutexGuard<()> {
        self.message_mutations.lock(id).await
    }

    async fn delete_unreferenced_messages(&self, ids: &[MessageId]) -> Result<()> {
        let ids = ids.to_vec();
        self.database
            .transaction(move |transaction, leases| {
                for id in ids {
                    match delete_unreferenced(transaction, leases, id.as_str()) {
                        Err(error) if error.is::<kraai_execution_types::DomainError>() => {
                            tracing::warn!(message_id = %id, %error, "Kept an unreferenced message");
                        }
                        result => result?,
                    }
                }
                Ok(())
            })
            .await
    }
}
