use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use color_eyre::eyre::Result;
use kraai_persistence::{
    CompactedContext, HistoryCursor, MessageOutline, MessageStore, SessionMeta,
};
use kraai_types::{
    AgentProfilesState, ChatRole, Message, MessageGeneration, MessageId, MessageStatus, SessionId,
    TokenUsage,
};

use super::{AgentManager, AgentResult, SessionContextUsage};

pub const SNAPSHOT_HISTORY_LIMIT: usize = 200;

pub struct SessionSnapshotReader {
    pub status: kraai_persistence::SnapshotStatus,
    session: SessionMeta,
    profile_locked: bool,
    streaming: bool,
    messages: Arc<dyn MessageStore>,
    compacted: Option<CompactedContext>,
    storage_root: std::path::PathBuf,
    in_flight: HashMap<MessageId, Arc<Message>>,
    requests: BTreeMap<MessageId, kraai_types::RequestUsage>,
    history: BTreeMap<MessageId, Message>,
    older: Vec<MessageOutline>,
}

pub struct SessionSnapshotData {
    pub session: SessionMeta,
    pub profile_locked: bool,
    pub streaming: bool,
    pub stored_streaming: bool,
    pub requests: BTreeMap<MessageId, kraai_types::RequestUsage>,
    /// The latest [`SNAPSHOT_HISTORY_LIMIT`] messages and the ones being streamed.
    pub history: BTreeMap<MessageId, Message>,
    pub context_usage: Option<SessionContextUsage>,
    pub profiles: AgentProfilesState,
}

impl AgentManager {
    pub async fn capture_session_snapshot(
        &self,
        session_id: &SessionId,
    ) -> AgentResult<SessionSnapshotReader> {
        let persisted = self
            .message_store
            .read_conversation(session_id, SNAPSHOT_HISTORY_LIMIT)
            .await?;
        let (session, history, older, requests, status) = match persisted {
            Some(snapshot) => (
                snapshot.session,
                snapshot.history,
                snapshot.older,
                snapshot.requests,
                snapshot.status,
            ),
            None => (
                self.require_session(session_id).await?,
                BTreeMap::new(),
                Vec::new(),
                self.usage_store.load(session_id).await?,
                self.persistence
                    .sessions()
                    .snapshot_status(session_id)
                    .await?,
            ),
        };
        let compacted = self
            .persistence
            .compactions()
            .latest_context(session_id)
            .await?;
        let in_flight = self.capture_in_flight_messages(Some(session_id)).await;
        Ok(SessionSnapshotReader {
            status,
            session,
            profile_locked: self.is_profile_locked(session_id),
            streaming: !in_flight.is_empty(),
            messages: self.message_store.clone(),
            compacted,
            storage_root: self.storage_root.clone(),
            in_flight,
            requests,
            history,
            older,
        })
    }

    pub(super) async fn capture_in_flight_messages(
        &self,
        session_id: Option<&SessionId>,
    ) -> HashMap<MessageId, Arc<Message>> {
        let Some(session_id) = session_id else {
            return self
                .streaming_messages
                .write()
                .await
                .iter_mut()
                .map(|(id, state)| (id.clone(), state.message.clone()))
                .collect();
        };
        let streaming = self.streaming_messages.read().await;
        let states: Vec<_> = streaming
            .ids(session_id)
            .filter_map(|id| streaming.lock(id))
            .collect();
        let in_flight = states
            .iter()
            .map(|state| (state.message.id.clone(), state.message.clone()))
            .collect();
        drop(states);
        drop(streaming);
        in_flight
    }

    pub(super) async fn history_context(&self, from: &MessageId) -> AgentResult<Vec<Message>> {
        let in_flight = self.capture_in_flight_messages(None).await;
        Ok(
            HistoryCursor::new(self.message_store.as_ref(), Some(from.clone()))
                .with_overlay(&in_flight)
                .read_to_root()
                .await?,
        )
    }

    pub async fn history_page(
        &self,
        from: &MessageId,
        limit: usize,
    ) -> AgentResult<(Vec<Message>, Option<MessageId>)> {
        let in_flight = self.capture_in_flight_messages(None).await;
        Ok(
            HistoryCursor::new(self.message_store.as_ref(), Some(from.clone()))
                .with_overlay(&in_flight)
                .read_page(limit)
                .await?,
        )
    }

    pub async fn get_session_context_usage(
        &self,
        session_id: &SessionId,
    ) -> AgentResult<Option<SessionContextUsage>> {
        let Some(tip_id) = self.get_tip(session_id).await? else {
            return Ok(None);
        };
        let in_flight = self.capture_in_flight_messages(None).await;
        let mut history =
            HistoryCursor::new(self.message_store.as_ref(), Some(tip_id)).with_overlay(&in_flight);
        let compacted = self
            .persistence
            .compactions()
            .latest_context(session_id)
            .await?;
        let mut covered = false;
        while let Some(page) = history.next_page().await? {
            for message in &page {
                covered |= covers(compacted.as_ref(), &message.id);
                if let Some(usage) = message_context_usage(message) {
                    return Ok(Some(since_compaction(
                        compacted.as_ref(),
                        covered,
                        &message.id,
                        usage,
                    )));
                }
            }
        }
        Ok(None)
    }
}

impl SessionSnapshotReader {
    pub async fn load(self) -> Result<SessionSnapshotData> {
        let mut history = self.history;
        if history.is_empty() && self.session.tip_id.is_some() {
            history = kraai_persistence::history_by_id(
                HistoryCursor::new(self.messages.as_ref(), self.session.tip_id.clone())
                    .with_overlay(&self.in_flight)
                    .read_to_root()
                    .await?,
            );
        }
        history.extend(
            self.in_flight
                .into_iter()
                .map(|(id, message)| (id, Arc::unwrap_or_clone(message))),
        );
        let mut context_usage = None;
        let mut covered = false;
        let mut cursor = self.session.tip_id.clone();
        while let Some(message) = cursor.as_ref().and_then(|id| history.get(id)) {
            covered |= covers(self.compacted.as_ref(), &message.id);
            if let Some(usage) = message_context_usage(message) {
                context_usage = Some((message.id.clone(), usage));
                break;
            }
            cursor = message.parent_id.clone();
        }

        let context_usage = context_usage
            .or_else(|| {
                self.older
                    .iter()
                    .find_map(|message| Some((message.id.clone(), outline_context_usage(message)?)))
            })
            .map(|(reply, usage)| {
                since_compaction(self.compacted.as_ref(), covered, &reply, usage)
            });

        let mut requests = self.requests;
        let generations = history
            .values()
            .map(|message| (&message.id, &message.generation))
            .chain(
                self.older
                    .iter()
                    .map(|message| (&message.id, &message.generation)),
            );
        for (id, generation) in generations {
            if let Some(generation) = generation {
                requests
                    .entry(id.clone())
                    .or_insert_with(|| kraai_types::RequestUsage {
                        message_id: id.clone(),
                        provider_id: generation.provider_id.clone(),
                        model_id: generation.model_id.clone(),
                        started_at: 0,
                        subscription: false,
                        unpriced_attempts: 0,
                        usage: generation.usage.clone(),
                    });
            }
        }
        let stored_streaming = history
            .values()
            .map(|message| &message.status)
            .chain(self.older.iter().map(|message| &message.status))
            .any(|status| matches!(status, MessageStatus::Streaming { .. }));

        let workspace = self.session.workspace_dir.clone();
        let storage_root = self.storage_root;
        let resolved = tokio::task::spawn_blocking(move || {
            crate::profiles::resolve_profiles(
                &workspace,
                &storage_root,
                &crate::profiles::available_command_ids(),
            )
        })
        .await?;
        let profiles = AgentProfilesState {
            profiles: resolved
                .profiles
                .into_iter()
                .map(crate::profiles::AgentProfile::into_summary)
                .collect(),
            warnings: resolved.warnings,
            selected_profile_id: self.session.selected_profile_id.clone(),
            profile_locked: self.profile_locked,
        };
        Ok(SessionSnapshotData {
            session: self.session,
            profile_locked: self.profile_locked,
            streaming: self.streaming,
            stored_streaming,
            requests,
            history,
            context_usage,
            profiles,
        })
    }
}

fn covers(compacted: Option<&CompactedContext>, message: &MessageId) -> bool {
    compacted.is_some_and(|compacted| &compacted.covered_through == message)
}

/// Usage reported before a compaction says nothing about the context that is left. `covered` is
/// whether the compaction covers `reply`.
fn since_compaction(
    compacted: Option<&CompactedContext>,
    covered: bool,
    reply: &MessageId,
    usage: SessionContextUsage,
) -> SessionContextUsage {
    let left = compacted
        .filter(|compacted| covered || compacted.superseded_usage.contains(reply))
        .and_then(|compacted| compacted.context_tokens);
    match left {
        Some(input_tokens) => SessionContextUsage {
            usage: TokenUsage {
                input_tokens,
                ..Default::default()
            },
            ..usage
        },
        None => usage,
    }
}

pub(super) fn message_context_usage(message: &Message) -> Option<SessionContextUsage> {
    reported_usage(
        &message.role(),
        &message.status,
        message.generation.as_ref(),
    )
}

fn outline_context_usage(message: &MessageOutline) -> Option<SessionContextUsage> {
    reported_usage(
        &message.role(),
        &message.status,
        message.generation.as_ref(),
    )
}

fn reported_usage(
    role: &ChatRole,
    status: &MessageStatus,
    generation: Option<&MessageGeneration>,
) -> Option<SessionContextUsage> {
    if *role != ChatRole::Assistant || matches!(status, MessageStatus::Streaming { .. }) {
        return None;
    }
    let generation = generation?;
    let usage = generation.usage.clone()?;
    Some(SessionContextUsage {
        provider_id: generation.provider_id.clone(),
        model_id: generation.model_id.clone(),
        max_context: generation.max_context,
        usage,
    })
}
