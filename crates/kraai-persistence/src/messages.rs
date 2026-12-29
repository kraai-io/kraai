use crate::SessionMeta;
use crate::database::{Database, assert_owner};
use crate::history::HistoryChain;
use crate::message_references::{
    delete_message_record, insert_fresh_message, message_session_for_save, update_local_tip,
    write_message_json,
};
use crate::outline::MessageOutline;
use crate::settled_history::SettledHistories;
use crate::stream_deltas::{StreamCache, read_message};
use color_eyre::eyre::{Result, ensure};
use kraai_types::{AssistantItem, Message, MessageId, SessionId};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tokio::runtime::{Handle, RuntimeFlavor};

pub struct ConversationSnapshot {
    pub status: crate::SnapshotStatus,
    pub session: SessionMeta,
    pub history: BTreeMap<MessageId, Message>,
    /// Of the messages before `history`, latest first: the latest one that reports usage, those
    /// whose generation has no entry in `requests`, and those still streaming.
    pub older: Vec<MessageOutline>,
    pub requests: BTreeMap<MessageId, kraai_types::RequestUsage>,
}

#[async_trait::async_trait]
pub trait MessageStore: Send + Sync {
    async fn read_conversation(
        &self,
        _session_id: &SessionId,
        _limit: usize,
    ) -> Result<Option<ConversationSnapshot>> {
        Ok(None)
    }

    /// Fails when the history is broken. `limit` is the one that `read_conversation` will use.
    async fn check_history(
        &self,
        _session_id: &SessionId,
        from: &MessageId,
        _limit: usize,
    ) -> Result<()> {
        self.read_history(from, usize::MAX).await.map(drop)
    }

    fn sqlite_database(&self) -> Option<crate::SqliteDatabase> {
        None
    }

    async fn get(&self, id: &MessageId) -> Result<Option<Message>>;

    async fn read_history(&self, from: &MessageId, limit: usize) -> Result<Vec<Message>> {
        let mut history = Vec::new();
        let mut visited = HashSet::new();
        let mut cursor = Some(from.clone());
        while let Some(id) = cursor
            && history.len() < limit
        {
            if !visited.insert(id.clone()) {
                return Err(crate::history::history_cycle(&id));
            }
            let message = self
                .get(&id)
                .await?
                .ok_or_else(|| crate::history::missing_history_message(&id))?;
            cursor = message.parent_id.clone();
            history.push(message);
        }
        Ok(history)
    }

    async fn save(&self, message: &Message) -> Result<()>;

    /// Deltas are numbered from `first_sequence`, so resending an already stored delta is a
    /// no-op.
    async fn append_stream_deltas(
        &self,
        message_id: &MessageId,
        first_sequence: u64,
        deltas: &[crate::StreamDelta],
    ) -> Result<()>;

    /// `None` means this store cannot link atomically, so the caller saves the messages
    /// individually.
    async fn save_linked(&self, _request: LinkRequest<'_>) -> Result<Option<bool>> {
        Ok(None)
    }

    async fn delete(&self, id: &MessageId) -> Result<()>;

    async fn exists(&self, id: &MessageId) -> Result<bool>;

    async fn list_ids(&self) -> Result<HashSet<MessageId>>;
}

pub struct SqliteMessageStore {
    pub(crate) database: Database,
    settled: Arc<SettledHistories>,
    streams: Arc<StreamCache>,
}

impl SqliteMessageStore {
    pub fn new(data_dir: &Path) -> Self {
        Self::with_database(Database::new(data_dir))
    }
    pub fn with_database(database: Database) -> Self {
        Self {
            database,
            settled: Arc::default(),
            streams: Arc::default(),
        }
    }
}

fn serialize_message(message: &Message) -> serde_json::Result<String> {
    let text = match message.content.assistant_items() {
        Some([]) => Some(""),
        Some([AssistantItem::Text { text, .. }]) => Some(text.as_str()),
        Some(_) => None,
        None => message.content.text(),
    };
    let prepare = || serde_json::to_string(message);
    if text.is_none_or(|text| text.len() >= 64 * 1024)
        && Handle::try_current()
            .is_ok_and(|handle| handle.runtime_flavor() == RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(prepare)
    } else {
        prepare()
    }
}

#[async_trait::async_trait]
impl MessageStore for SqliteMessageStore {
    async fn check_history(
        &self,
        session_id: &SessionId,
        from: &MessageId,
        limit: usize,
    ) -> Result<()> {
        let (session_id, from) = (session_id.clone(), from.clone());
        let settled = self.settled.clone();
        let streams = self.streams.clone();
        self.database
            .read(move |connection, _| {
                let mut chain = HistoryChain::new(connection, Some(from)).with_streams(&streams);
                chain.skip(limit)?;
                if chain.next_id().is_some() {
                    settled.read(connection, &session_id, chain)?;
                }
                Ok(())
            })
            .await
    }

    async fn read_conversation(
        &self,
        session_id: &SessionId,
        limit: usize,
    ) -> Result<Option<ConversationSnapshot>> {
        let session_id = session_id.clone();
        let settled = self.settled.clone();
        let streams = self.streams.clone();
        self.database
            .read(move |connection, leases| {
                let status = crate::leases::read_snapshot_status(connection, leases, &session_id)?;
                let Some(session) = crate::sessions::read_session(connection, &session_id)? else {
                    return Ok(None);
                };
                let mut chain =
                    HistoryChain::new(connection, session.tip_id.clone()).with_streams(&streams);
                let history = crate::history_by_id(chain.messages(limit)?);
                let (older, requests) = settled.read(connection, &session_id, chain)?;
                Ok(Some(ConversationSnapshot {
                    status,
                    session,
                    history,
                    older,
                    requests,
                }))
            })
            .await
    }

    fn sqlite_database(&self) -> Option<crate::SqliteDatabase> {
        Some(self.database.clone())
    }

    async fn get(&self, id: &MessageId) -> Result<Option<Message>> {
        let id = id.to_string();
        self.database
            .read(move |connection, _| read_message(connection, &id, None))
            .await
    }

    async fn read_history(&self, from: &MessageId, limit: usize) -> Result<Vec<Message>> {
        let from = from.clone();
        self.database
            .read(move |connection, _| HistoryChain::new(connection, Some(from)).messages(limit))
            .await
    }

    async fn append_stream_deltas(
        &self,
        message_id: &MessageId,
        first_sequence: u64,
        deltas: &[crate::StreamDelta],
    ) -> Result<()> {
        let (message_id, deltas) = (message_id.clone(), deltas.to_vec());
        self.database
            .transaction(move |transaction, leases| {
                crate::stream_deltas::append_stream_deltas(
                    transaction,
                    leases,
                    &message_id,
                    first_sequence,
                    &deltas,
                )
            })
            .await
    }

    async fn save(&self, message: &Message) -> Result<()> {
        let id = message.id.clone();
        let parent = message.parent_id.clone();
        let json = serialize_message(message);
        self.database
            .transaction(move |transaction, leases| {
                if leases.exclusive
                    && let Ok(data) = &json
                    && update_local_tip(transaction, id.as_str(), data)?
                {
                    return Ok(());
                }
                let session = message_session_for_save(transaction, leases, &id, parent.as_ref())?;
                write_message_json(
                    transaction,
                    leases,
                    "message",
                    id.as_str(),
                    session.as_ref(),
                    json,
                )
            })
            .await
    }

    async fn save_linked(&self, request: LinkRequest<'_>) -> Result<Option<bool>> {
        let messages: Vec<_> = request
            .messages
            .iter()
            .map(|message| (message.clone(), serialize_message(message)))
            .collect();
        let session = request.session.clone();
        let expected = request.expected_tip.cloned();
        let consumed_queue_through = request.consumed_queue_through;
        self.database
            .transaction(move |transaction, leases| {
                assert_owner(transaction, leases, &session.id)?;
                let current = crate::sessions::read_session(transaction, &session.id)?;
                if current
                    .as_ref()
                    .is_none_or(|current| current.tip_id != expected)
                {
                    return Ok(false);
                }
                crate::sessions::assert_session_revision(current.as_ref(), &session)?;
                let mut fresh = 0;
                for (message, json) in messages {
                    if leases.exclusive
                        && let Ok(data) = &json
                        && insert_fresh_message(
                            transaction,
                            message.id.as_str(),
                            &session.id,
                            data,
                        )?
                    {
                        fresh += 1;
                        continue;
                    }
                    if let Some(existing) = read_message(transaction, message.id.as_str(), None)? {
                        ensure!(
                            serde_json::to_value(&existing)? == serde_json::to_value(&message)?,
                            "Message ID reused with different content"
                        );
                    }
                    write_message_json(
                        transaction,
                        leases,
                        "message",
                        message.id.as_str(),
                        Some(&session.id),
                        json,
                    )?;
                }
                crate::sessions::save_session(transaction, &session, fresh)?;
                if let Some(through) = consumed_queue_through {
                    crate::queue::consume_queued_messages(transaction, &session.id, through)?;
                }
                Ok(true)
            })
            .await
            .map(Some)
    }

    async fn delete(&self, id: &MessageId) -> Result<()> {
        let id = id.to_string();
        self.database
            .transaction(move |transaction, leases| {
                delete_message_record(transaction, leases, "message", &id)
            })
            .await
    }

    async fn exists(&self, id: &MessageId) -> Result<bool> {
        Ok(self.get(id).await?.is_some())
    }
    async fn list_ids(&self) -> Result<HashSet<MessageId>> {
        self.database
            .read(|connection, _| {
                let mut statement =
                    connection.prepare("SELECT id FROM records WHERE kind = 'message'")?;
                let ids = statement.query_map([], |row| row.get::<_, String>(0))?;
                ids.map(|id| {
                    MessageId::try_new(id?).map_err(|error| color_eyre::eyre::eyre!(error))
                })
                .collect()
            })
            .await
    }
}

pub struct LinkRequest<'a> {
    pub messages: &'a [Message],
    pub session: &'a SessionMeta,
    pub expected_tip: Option<&'a MessageId>,
    pub consumed_queue_through: Option<i64>,
}

#[cfg(test)]
mod tests;
