use crate::database::{Database, assert_owner, parse_session_id, read_record, write_record};
use crate::message_references::message_sessions;
use color_eyre::eyre::{Result, ensure, eyre};
use kraai_types::{
    AssistantItem, ConversationItem, MessageId, ModelId, ProviderId, SessionId, TokenUsage,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionCheckpoint {
    pub covered_through: MessageId,
    #[serde(default)]
    pub superseded_usage: Vec<MessageId>,
    #[serde(default)]
    pub context_tokens: Option<usize>,
    #[serde(default)]
    pub max_context: Option<usize>,
    pub previous_boundary: Option<MessageId>,
    pub replacement: Vec<ConversationItem>,
    pub model_id: ModelId,
    pub provider_id: ProviderId,
    pub prompt_version: u32,
    pub usage: Option<TokenUsage>,
}

/// What the latest compaction of a session left in its context.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CompactedContext {
    pub covered_through: MessageId,
    #[serde(default)]
    pub superseded_usage: Vec<MessageId>,
    pub context_tokens: Option<usize>,
    pub max_context: Option<usize>,
    pub model_id: ModelId,
    pub provider_id: ProviderId,
}

impl CompactionCheckpoint {
    pub fn compatible_with(
        &self,
        provider_id: &ProviderId,
        provider_type: Option<&str>,
        model_id: &ModelId,
    ) -> bool {
        self.replacement.iter().all(|item| match item {
            ConversationItem::Compaction {
                provider_id: source,
                provider_type: source_type,
                ..
            } => {
                source == provider_id
                    && Some(source_type.as_str()) == provider_type
                    && &self.model_id == model_id
            }
            ConversationItem::Assistant { items } => items.iter().all(|item| {
                !matches!(
                    item,
                    AssistantItem::Reasoning {
                        provider_id: source,
                        provider_type: source_type,
                        ..
                    } if source != provider_id || Some(source_type.as_str()) != provider_type
                )
            }),
            ConversationItem::FileContext { .. }
            | ConversationItem::System { .. }
            | ConversationItem::User { .. }
            | ConversationItem::ScriptResult { .. } => true,
        })
    }

    fn validate(&self) -> Result<()> {
        MessageId::try_new(self.covered_through.as_str()).map_err(|error| eyre!(error))?;
        for message in &self.superseded_usage {
            MessageId::try_new(message.as_str()).map_err(|error| eyre!(error))?;
        }
        if let Some(previous) = &self.previous_boundary {
            MessageId::try_new(previous.as_str()).map_err(|error| eyre!(error))?;
            ensure!(
                previous != &self.covered_through,
                "Compaction checkpoint cannot reference itself"
            );
        }
        ensure!(
            self.prompt_version == 1,
            "Unsupported compaction prompt version"
        );
        ensure!(!self.replacement.is_empty(), "Empty compaction replacement");
        Ok(())
    }
}

#[derive(Clone)]
pub struct SqliteCompactionStore {
    database: Database,
}
impl SqliteCompactionStore {
    pub fn new(data_dir: &Path) -> Self {
        Self::with_database(Database::new(data_dir))
    }
    pub(crate) fn with_database(database: Database) -> Self {
        Self { database }
    }
    pub async fn get(
        &self,
        session: &SessionId,
        boundary: &MessageId,
    ) -> Result<Option<CompactionCheckpoint>> {
        let id = record_id(session, boundary.as_str());
        self.database
            .read(move |connection, _| {
                let checkpoint =
                    read_record::<CompactionCheckpoint>(connection, "compaction", &id)?;
                if let Some(checkpoint) = &checkpoint {
                    checkpoint.validate()?;
                }
                Ok(checkpoint)
            })
            .await
    }
    pub async fn compatible_checkpoints(
        &self,
        session: &SessionId,
        boundaries: impl IntoIterator<Item = &MessageId>,
        provider_id: &ProviderId,
        provider_type: Option<&str>,
        model_id: &ModelId,
    ) -> Result<HashMap<MessageId, CompactionCheckpoint>> {
        let boundaries: HashSet<_> = boundaries.into_iter().map(MessageId::as_str).collect();
        let (Some(first), Some(last)) = (boundaries.iter().min(), boundaries.iter().max()) else {
            return Ok(HashMap::new());
        };
        let prefix = record_id(session, "");
        let saved: Vec<_> = self
            .saved_between(session, first, last)
            .await?
            .into_iter()
            .filter(|id| {
                id.strip_prefix(&prefix)
                    .is_some_and(|boundary| boundaries.contains(boundary))
            })
            .collect();
        if saved.is_empty() {
            return Ok(HashMap::new());
        }
        let (provider_id, model_id) = (provider_id.clone(), model_id.clone());
        let provider_type = provider_type.map(str::to_owned);
        self.database
            .read(move |connection, _| {
                let mut checkpoints = HashMap::new();
                for id in saved {
                    let Some(checkpoint) =
                        read_record::<CompactionCheckpoint>(connection, "compaction", &id)?
                    else {
                        continue;
                    };
                    checkpoint.validate()?;
                    if checkpoint.compatible_with(&provider_id, provider_type.as_deref(), &model_id)
                    {
                        checkpoints.insert(checkpoint.covered_through.clone(), checkpoint);
                    }
                }
                Ok(checkpoints)
            })
            .await
    }

    async fn saved_between(
        &self,
        session: &SessionId,
        first: &str,
        last: &str,
    ) -> Result<Vec<String>> {
        let range = [record_id(session, first), record_id(session, last)];
        self.database
            .read(move |connection, _| {
                let mut statement = connection.prepare_cached(
                    "SELECT id FROM records WHERE kind = 'compaction' AND id BETWEEN ?1 AND ?2",
                )?;
                let ids = statement.query_map(range, |row| row.get(0))?;
                Ok(ids.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    pub async fn latest_context(&self, session: &SessionId) -> Result<Option<CompactedContext>> {
        let session = session.clone();
        self.database
            .read(move |connection, _| {
                let latest: Option<String> = connection
                    .prepare_cached(
                        "SELECT data FROM records WHERE session_id = ?1 AND kind = 'compaction'
                         ORDER BY id DESC LIMIT 1",
                    )?
                    .query_row([session.as_str()], |row| row.get(0))
                    .optional()?;
                Ok(latest
                    .map(|latest| serde_json::from_str(&latest))
                    .transpose()?)
            })
            .await
    }

    pub async fn save(&self, session: &SessionId, checkpoint: &CompactionCheckpoint) -> Result<()> {
        checkpoint.validate()?;
        let (session, checkpoint) = (session.clone(), checkpoint.clone());
        self.database
            .transaction(move |transaction, leases| {
                assert_owner(transaction, leases, &session)?;
                write_record(
                    transaction,
                    "compaction",
                    &record_id(&session, checkpoint.covered_through.as_str()),
                    Some(&session),
                    &checkpoint,
                )
            })
            .await
    }
    pub async fn save_with_barrier(
        &self,
        session: &SessionId,
        checkpoint: &CompactionCheckpoint,
        barrier: Arc<tokio::sync::RwLock<()>>,
    ) -> Result<()> {
        let guard = barrier.read_owned().await;
        let result = self.save(session, checkpoint).await;
        drop(guard);
        result
    }
}

/// Sessions that share a message compact it separately.
fn record_id(session: &SessionId, boundary: &str) -> String {
    format!("{session}:{boundary}")
}

pub(crate) fn migrate_to_v12(connection: &Connection) -> Result<()> {
    let boundaries: Vec<(String, Option<String>)> = connection
        .prepare("SELECT id, session_id FROM records WHERE kind = 'compaction'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut copy = connection.prepare(
        "INSERT INTO records(kind, id, session_id, data)
         SELECT kind, ?2, ?3, data FROM records WHERE kind = 'compaction' AND id = ?1",
    )?;
    let mut remove =
        connection.prepare("DELETE FROM records WHERE kind = 'compaction' AND id = ?1")?;
    for (boundary, owner) in boundaries {
        let owner = owner.map(parse_session_id).transpose()?;
        for session in message_sessions(connection, &boundary, owner.as_ref())? {
            copy.execute(params![
                boundary,
                record_id(&session, &boundary),
                session.as_str()
            ])?;
        }
        remove.execute([&boundary])?;
    }
    Ok(())
}

pub(crate) fn fork(connection: &Connection, source: &SessionId, fork: &SessionId) -> Result<()> {
    connection.execute(
        "INSERT INTO records(kind, id, session_id, data)
         SELECT kind, ?2 || substr(id, length(?1) + 1), ?2, data FROM records
         WHERE session_id = ?1 AND kind = 'compaction'",
        params![source.as_str(), fork.as_str()],
    )?;
    Ok(())
}

pub(crate) fn delete_outside_history(connection: &Connection, session: &SessionId) -> Result<()> {
    connection.execute(
        "DELETE FROM records WHERE session_id = ?1 AND kind = 'compaction'
         AND substr(id, length(?1) + 2) NOT IN (
            WITH RECURSIVE history(id) AS (
                SELECT tip_id FROM sessions WHERE id = ?1 AND tip_id IS NOT NULL
                UNION SELECT json_extract(records.data, '$.parent_id') FROM records JOIN history ON records.id = history.id
                WHERE records.kind = 'message' AND json_valid(records.data)
                AND json_extract(records.data, '$.parent_id') IS NOT NULL
            ) SELECT id FROM history
         )",
        [session.as_str()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
