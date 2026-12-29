use super::*;
use kraai_types::ScriptCall;

#[derive(Clone)]
pub struct ScriptResultOutput {
    pub output: kraai_types::MessageContent,
    pub abridged: Option<kraai_types::AbridgedOutput>,
}

impl From<kraai_types::MessageContent> for ScriptResultOutput {
    fn from(output: kraai_types::MessageContent) -> Self {
        Self {
            output,
            abridged: None,
        }
    }
}

impl AgentManager {
    #[cfg(test)]
    pub(super) async fn add_message(
        &self,
        session_id: &SessionId,
        role: ChatRole,
        content: kraai_types::MessageContent,
        agent_profile_id: Option<String>,
    ) -> AgentResult<MessageId> {
        Ok(self
            .append_message(session_id, role, content, agent_profile_id)
            .await?
            .message
            .id)
    }

    pub async fn add_script_result_to_history(
        &self,
        session_id: &SessionId,
        message_id: MessageId,
        profile_id: String,
        call_id: ToolCallId,
        content: ScriptResultOutput,
        outcome: kraai_execution_types::ScriptExecutionOutcome,
    ) -> AgentResult<bool> {
        self.require_session(session_id).await?;
        let append = self
            .conversation_store
            .append_message_idempotent(
                message_id,
                AppendMessageRequest {
                    session_id: session_id.clone(),
                    content: ConversationItem::ScriptResult {
                        call_id,
                        output: content.output,
                        outcome,
                        abridged: content.abridged,
                    },
                    status: MessageStatus::Complete,
                    agent_profile_id: Some(profile_id),
                    generation: None,
                    title_if_first_message: None,
                },
            )
            .await?;
        if append.linked_now {
            self.history_upserted(session_id, append.message);
        }
        Ok(append.linked_now)
    }

    #[cfg(test)]
    pub(super) async fn append_message(
        &self,
        session_id: &SessionId,
        role: ChatRole,
        content: kraai_types::MessageContent,
        agent_profile_id: Option<String>,
    ) -> AgentResult<kraai_persistence::AppendedMessage> {
        let title_if_first_message = if role == ChatRole::User {
            title_from_user_prompt(&content.display_text())
        } else {
            None
        };
        let content = match role {
            ChatRole::System => ConversationItem::System {
                text: content.display_text().into_owned(),
            },
            ChatRole::User => ConversationItem::User { content },
            ChatRole::Assistant => ConversationItem::Assistant {
                items: vec![AssistantItem::Text {
                    phase: AssistantPhase::FinalAnswer,
                    text: content.display_text().into_owned(),
                }],
            },
            ChatRole::ToolCallResult => {
                return Err(eyre!(
                    "script results require add_script_result_to_history and a call id"
                )
                .into());
            }
        };

        let appended = self
            .conversation_store
            .append_message(AppendMessageRequest {
                session_id: session_id.clone(),
                content,
                status: MessageStatus::Complete,
                agent_profile_id,
                generation: None,
                title_if_first_message,
            })
            .await?;

        tracing::debug!(
            "Added message: session={}, id={}, role={:?}, parent={:?}",
            session_id,
            appended.message.id,
            appended.message.role(),
            appended.previous_tip
        );

        Ok(appended)
    }

    pub(super) async fn start_streaming_message(
        &self,
        session_id: &SessionId,
        input: stream_requests::TurnInput,
        stream_id: StreamId,
        agent_profile_id: Option<String>,
        generation: Option<MessageGeneration>,
        providers: &ProviderManager,
    ) -> AgentResult<MessageId> {
        self.require_session(session_id).await?;

        if self.session_has_active_stream(session_id).await {
            return Err(AgentError::conflict(format!(
                "Session already has an active stream: {session_id}"
            )));
        }

        let subscription = generation
            .as_ref()
            .is_some_and(|generation| providers.is_subscription(&generation.provider_id));
        let stream_tip = input
            .users
            .last()
            .map(|message| message.id.clone())
            .or_else(|| input.tip.clone());
        let started_users = !input.users.is_empty();
        let mut messages = input.users;
        messages.push(kraai_persistence::NewMessage {
            id: MessageId::new(kraai_persistence::next_id()),
            content: ConversationItem::Assistant { items: Vec::new() },
            status: MessageStatus::Streaming { stream_id },
            agent_profile_id,
            generation,
        });
        let mut appended = self
            .conversation_store
            .append_messages(
                session_id,
                input.tip.as_ref(),
                messages,
                input.title,
                input.consumed_queue_through,
            )
            .await?;
        let message = appended
            .messages
            .pop()
            .ok_or_else(|| eyre!("Starting a stream linked no assistant message"))?;
        for user in appended.messages {
            self.history_upserted(session_id, user);
        }
        self.history_upserted(session_id, message.clone());
        let message_id = message.id.clone();

        self.streaming_messages.write().await.insert(
            message_id.clone(),
            StreamingMessageState {
                session_id: session_id.clone(),
                previous_tip: stream_tip,
                previous_title: if started_users {
                    appended.title
                } else {
                    appended.previous_title
                },
                message: Arc::new(message),
                text_item_ids: HashMap::new(),
                publish_deltas: !self.persistence.sessions().exclusive(),
                pending_deltas: Vec::new(),
                first_pending_sequence: 0,
                sealed_deltas: 0,
                publish_failed: false,
                subscription,
                usage_order: Arc::default(),
                unpriced_attempts: 0,
                reissued_attempts: 0,
                request_started_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .try_into()
                    .unwrap_or(u64::MAX),
            },
        );
        Ok(message_id)
    }

    pub async fn session_has_active_stream(&self, session_id: &SessionId) -> bool {
        let streaming = self.streaming_messages.read().await;
        streaming
            .values()
            .any(|state| state.session_id == *session_id)
    }

    pub async fn discard_streaming_state(&self, session_id: &SessionId) {
        let _persistence = self.publication_guard().await;
        self.streaming_messages
            .write()
            .await
            .retain(|_, state| state.session_id != *session_id);
    }

    pub async fn append_text_chunk(
        &self,
        message_id: &MessageId,
        item_id: &str,
        phase: AssistantPhase,
        chunk: impl Into<String> + Send,
    ) -> Option<StreamedItem> {
        let chunk = chunk.into();
        let mut streaming = self.streaming_messages.write().await;
        let state = streaming.get_mut(message_id)?;
        let ConversationItem::Assistant { items } = &state.message.content else {
            return None;
        };
        let (index, started) = match state.text_item_ids.get(item_id).copied() {
            Some(index) => (index, false),
            None => {
                let index = items.len();
                state.text_item_ids.insert(item_id.to_string(), index);
                (index, true)
            }
        };
        state
            .record(kraai_persistence::StreamDelta::Text {
                index,
                phase,
                text: chunk.clone(),
            })
            .ok()?;
        drop(streaming);
        Some(if started {
            StreamedItem::Started {
                index,
                item: AssistantItem::Text { phase, text: chunk },
            }
        } else {
            StreamedItem::Delta {
                index,
                delta: chunk,
            }
        })
    }

    pub async fn append_reasoning(
        &self,
        message_id: &MessageId,
        provider_id: ProviderId,
        provider_type: &str,
        payload: serde_json::Value,
    ) -> Option<StreamedItem> {
        self.append_item(
            message_id,
            AssistantItem::Reasoning {
                provider_id,
                provider_type: provider_type.to_owned(),
                payload,
            },
            |_| true,
        )
        .await
    }

    pub async fn append_script_call(
        &self,
        message_id: &MessageId,
        call: ScriptCall,
    ) -> Option<StreamedItem> {
        let id = call.call_id.clone();
        self.append_item(message_id, AssistantItem::ScriptCall(call), |items| {
            !items
                .iter()
                .any(|item| matches!(item, AssistantItem::ScriptCall(call) if call.call_id == id))
        })
        .await
    }

    async fn append_item(
        &self,
        message_id: &MessageId,
        item: AssistantItem,
        allowed: impl FnOnce(&[AssistantItem]) -> bool,
    ) -> Option<StreamedItem> {
        let mut streaming = self.streaming_messages.write().await;
        let state = streaming.get_mut(message_id)?;
        let items = state.message.content.assistant_items()?;
        if !allowed(items) {
            return None;
        }
        let index = items.len();
        state
            .record(kraai_persistence::StreamDelta::Item { item: item.clone() })
            .ok()?;
        drop(streaming);
        Some(StreamedItem::Started { index, item })
    }

    async fn take_stream(&self, message_id: &MessageId) -> Option<StreamingMessageState> {
        let _persistence = self.publication_guard().await;
        self.streaming_messages.write().await.remove(message_id)
    }

    pub async fn complete_message(&self, message_id: &MessageId) -> AgentResult<Option<SessionId>> {
        self.complete_response(message_id, None).await
    }

    pub async fn complete_response(
        &self,
        message_id: &MessageId,
        script: Option<(
            &dyn kraai_persistence::ScriptExecutionStore,
            kraai_persistence::NewScriptExecution,
        )>,
    ) -> AgentResult<Option<SessionId>> {
        let state = self.take_stream(message_id).await;
        let Some(mut state) = state else {
            return Ok(None);
        };
        let message = Arc::make_mut(&mut state.message);
        let original_status = std::mem::replace(&mut message.status, MessageStatus::Complete);
        let saved = if let Some((store, execution)) = script {
            store
                .create_with_message(execution, Some(message))
                .await
                .map(drop)
        } else {
            self.message_store.save(message).await
        };
        if let Err(error) = saved {
            message.status = original_status;
            self.streaming_messages
                .write()
                .await
                .insert(message_id.clone(), state);
            return Err(error.into());
        }
        self.history_upserted(&state.session_id, Arc::unwrap_or_clone(state.message));
        Ok(Some(state.session_id))
    }

    pub async fn abort_streaming_message(
        &self,
        message_id: &MessageId,
    ) -> AgentResult<Option<SessionId>> {
        let state = self.take_stream(message_id).await;
        let Some(state) = state else {
            return Ok(None);
        };
        if let Err(error) = self
            .conversation_store
            .restore_tip_title_and_delete_message(
                &state.session_id,
                message_id,
                state.previous_tip.clone(),
                state.previous_title.clone(),
            )
            .await
        {
            self.streaming_messages
                .write()
                .await
                .insert(message_id.clone(), state);
            return Err(error.into());
        }
        self.history_removed(&state.session_id, vec![message_id.clone()]);
        Ok(Some(state.session_id))
    }

    pub async fn cancel_streaming_message(
        &self,
        message_id: &MessageId,
    ) -> AgentResult<Option<CancelledStreamResult>> {
        self.keep_streamed_text(message_id, MessageStatus::Cancelled)
            .await
    }

    pub async fn fail_streaming_message(
        &self,
        message_id: &MessageId,
    ) -> AgentResult<Option<CancelledStreamResult>> {
        self.keep_streamed_text(message_id, MessageStatus::Failed)
            .await
    }

    async fn keep_streamed_text(
        &self,
        message_id: &MessageId,
        status: MessageStatus,
    ) -> AgentResult<Option<CancelledStreamResult>> {
        let state = self.take_stream(message_id).await;
        let Some(mut state) = state else {
            return Ok(None);
        };
        let message = Arc::make_mut(&mut state.message);
        let original_status = message.status.clone();
        if let ConversationItem::Assistant { items } = &mut message.content {
            items.retain(|item| !matches!(item, AssistantItem::ScriptCall(_)));
        }

        let persisted = message.content.assistant_items().is_some_and(|items| {
            items
                .iter()
                .any(|item| !matches!(item, AssistantItem::Reasoning { .. }))
        });
        let persist_result = if persisted {
            message.status = status;
            self.message_store.save(message).await
        } else {
            self.conversation_store
                .restore_tip_title_and_delete_message(
                    &state.session_id,
                    message_id,
                    state.previous_tip.clone(),
                    state.previous_title.clone(),
                )
                .await
        };
        if let Err(error) = persist_result {
            message.status = original_status;
            self.streaming_messages
                .write()
                .await
                .insert(message_id.clone(), state);
            return Err(error.into());
        }
        if persisted {
            self.history_upserted(&state.session_id, Arc::unwrap_or_clone(state.message));
        } else {
            self.history_removed(&state.session_id, vec![message_id.clone()]);
        }

        Ok(Some(CancelledStreamResult {
            session_id: state.session_id,
            message_id: message_id.clone(),
            persisted,
        }))
    }

    pub(super) async fn abort_streaming_messages_for_session(
        &self,
        session_id: &SessionId,
    ) -> AgentResult<()> {
        let to_abort: Vec<MessageId> = {
            let streaming = self.streaming_messages.read().await;
            streaming
                .iter()
                .filter_map(|(message_id, state)| {
                    (state.session_id == *session_id).then_some(message_id.clone())
                })
                .collect()
        };

        for message_id in to_abort {
            self.abort_streaming_message(&message_id).await?;
        }

        Ok(())
    }

    pub async fn get_chat_history(
        &self,
        session_id: &SessionId,
    ) -> AgentResult<BTreeMap<MessageId, Message>> {
        let Some(tip_id) = self.get_tip(session_id).await? else {
            return Ok(BTreeMap::new());
        };

        let mut result = kraai_persistence::history_by_id(self.history_context(&tip_id).await?);

        let streaming_messages = self.capture_in_flight_messages(Some(session_id)).await;
        result.extend(
            streaming_messages
                .into_iter()
                .map(|(id, message)| (id, Arc::unwrap_or_clone(message))),
        );

        Ok(result)
    }

    pub async fn undo_last_user_message(
        &self,
        session_id: &SessionId,
    ) -> AgentResult<Option<kraai_types::MessageContent>> {
        if self.is_turn_active(session_id) {
            return Err(AgentError::conflict(
                "Cannot undo while the current turn is active",
            ));
        }

        let mut session = self.require_session(session_id).await?;
        let expected_tip = session.tip_id.clone();
        let in_flight = self.capture_in_flight_messages(None).await;
        let mut history = HistoryCursor::new(self.message_store.as_ref(), expected_tip.clone())
            .with_overlay(&in_flight);
        let mut removed = Vec::new();
        let undone = 'history: loop {
            let Some(page) = history.next_page().await? else {
                return Ok(None);
            };
            for message in page {
                removed.push(message.id.clone());
                if message.role() == ChatRole::User {
                    break 'history message;
                }
            }
        };

        session.tip_id = undone.parent_id;
        if !self
            .session_store
            .save_if_tip_matches(&session, expected_tip.as_ref())
            .await?
        {
            return Err(AgentError::conflict(
                "Session changed while undoing a message",
            ));
        }
        self.history_removed(session_id, removed.clone());
        if let Err(error) = self
            .context_state_store
            .revert_messages(session_id, &removed)
            .await
        {
            tracing::warn!(%session_id, %error, "Failed to drop file context from undone messages");
        }
        if let Err(error) = self
            .session_store
            .delete_unreferenced_messages(&removed)
            .await
        {
            tracing::warn!(%session_id, %error, "Failed to clean up undone messages");
        }
        Ok(match undone.content {
            ConversationItem::User { content } => Some(content),
            ConversationItem::FileContext { .. }
            | ConversationItem::Compaction { .. }
            | ConversationItem::System { .. }
            | ConversationItem::Assistant { .. }
            | ConversationItem::ScriptResult { .. } => None,
        })
    }
}

impl AgentManager {
    async fn publication_guard(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        if self.persistence.sessions().exclusive() {
            None
        } else {
            Some(self.streaming_persistence.lock().await)
        }
    }

    pub async fn publish_streaming_snapshots(&self) -> Vec<(SessionId, AgentError)> {
        let _persistence = self.publication_guard().await;
        let batches: Vec<_> = self
            .streaming_messages
            .write()
            .await
            .iter_mut()
            .filter(|(_, state)| !state.pending_deltas.is_empty())
            .map(|(message_id, state)| {
                state.sealed_deltas = state.pending_deltas.len();
                (
                    message_id.clone(),
                    state.first_pending_sequence,
                    state.pending_deltas.clone(),
                )
            })
            .collect();
        let mut failures = Vec::new();
        for (message_id, first_sequence, deltas) in batches {
            let result = self
                .message_store
                .append_stream_deltas(&message_id, first_sequence, &deltas)
                .await;
            let mut streaming = self.streaming_messages.write().await;
            let Some(state) = streaming.get_mut(&message_id) else {
                continue;
            };
            match result {
                Ok(()) => {
                    state.pending_deltas.drain(..deltas.len());
                    state.first_pending_sequence += deltas.len() as u64;
                    state.sealed_deltas = 0;
                    state.publish_failed = false;
                }
                Err(error) => {
                    if !std::mem::replace(&mut state.publish_failed, true) {
                        failures.push((state.session_id.clone(), error.into()));
                    }
                }
            }
            drop(streaming);
        }
        failures
    }
}
