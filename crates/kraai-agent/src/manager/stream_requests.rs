use super::*;
use crate::turn_history::HistoryMessage;
use kraai_types::ModelSelection;
use model_context::ModelHistory;

pub(super) struct TurnInput {
    pub(super) tip: Option<MessageId>,
    pub(super) users: Vec<kraai_persistence::NewMessage>,
    pub(super) title: Option<String>,
    pub(super) consumed_queue_through: Option<i64>,
}

impl AgentManager {
    pub async fn prepare_start_stream(
        &self,
        session_id: &SessionId,
        message: kraai_types::MessageContent,
        model_id: ModelId,
        provider_id: ProviderId,
        options: ModelOptionValues,
    ) -> AgentResult<PendingStreamRequest> {
        if self.is_turn_active(session_id) {
            return Err(AgentError::conflict(
                "Cannot send a new message while the current turn is active",
            ));
        }
        self.prepare_messages_stream(session_id, vec![message], model_id, provider_id, options)
            .await?
            .ok_or_else(|| eyre!("Failed to prepare a new message stream").into())
    }

    pub async fn prepare_continuation_stream(
        &self,
        session_id: &SessionId,
    ) -> AgentResult<Option<PendingStreamRequest>> {
        let selection = lock(&self.session_states)
            .get(session_id)
            .and_then(|state| {
                Some(ModelSelection {
                    model_id: state.last_model.clone()?,
                    provider_id: state.last_provider.clone()?,
                    options: state.last_options.clone(),
                })
            });
        let Some(selection) = selection else {
            return Ok(None);
        };
        self.validate_model_options(
            &selection.provider_id,
            &selection.model_id,
            &selection.options,
            true,
        )
        .await?;
        let session = self
            .recover_interrupted_stream(self.require_session(session_id).await?)
            .await?;
        let selected_profile = self.resolve_selected_profile(&session)?;
        let (profile, workspace_dir) =
            self.with_runtime_state(session_id, &session.workspace_dir, |state| {
                let profile = state.active_turn_profile_or_start(Arc::new(selected_profile));
                (profile, state.active_workspace_dir.clone())
            });

        if self.session_has_active_stream(session_id).await || session.tip_id.is_none() {
            return Ok(None);
        }
        self.persist_turn_model(&session, &selection).await?;
        self.prepare_turn_stream(
            session,
            selection,
            &profile,
            &workspace_dir,
            Vec::new(),
            None,
        )
        .await
        .map(Some)
    }

    pub(super) async fn persist_turn_model(
        &self,
        session: &SessionMeta,
        selection: &ModelSelection,
    ) -> AgentResult<()> {
        if session.selected_model.as_ref() != Some(selection) {
            self.persist_model_selection(&session.id, selection).await?;
        }
        Ok(())
    }

    pub(super) async fn prepare_turn_stream(
        &self,
        session: SessionMeta,
        selection: ModelSelection,
        profile: &AgentProfile,
        workspace_dir: &Path,
        users: Vec<kraai_types::MessageContent>,
        consumed_queue_through: Option<i64>,
    ) -> AgentResult<PendingStreamRequest> {
        let session_id = &session.id;
        let input = TurnInput {
            title: users
                .first()
                .and_then(|content| title_from_user_prompt(&content.display_text())),
            users: users
                .into_iter()
                .map(|content| kraai_persistence::NewMessage {
                    id: MessageId::new(kraai_persistence::next_id()),
                    content: ConversationItem::User { content },
                    status: MessageStatus::Complete,
                    agent_profile_id: Some(profile.id.clone()),
                    generation: None,
                })
                .collect(),
            tip: session.tip_id.clone(),
            consumed_queue_through,
        };
        let mut parent_id = input.tip.clone();
        let pending_users: Vec<HistoryMessage> = input
            .users
            .iter()
            .map(|message| {
                Message {
                    parent_id: parent_id.replace(message.id.clone()),
                    id: message.id.clone(),
                    content: message.content.clone(),
                    status: message.status.clone(),
                    agent_profile_id: message.agent_profile_id.clone(),
                    generation: None,
                }
                .into()
            })
            .collect();

        let providers = self.cloned_provider_manager();
        let TurnContext {
            context:
                model_context::ModelContext {
                    request: provider_request,
                    compaction: context_compaction,
                    compact_first,
                    notifications,
                    saved: saved_context,
                },
            max_context,
            discovery_warnings: warnings,
            prompt_cache_key,
        } = self
            .turn_context(
                &session,
                input.tip.as_ref(),
                pending_users,
                (profile, workspace_dir),
                model_context::ModelTarget {
                    selection: &selection,
                    providers: &providers,
                },
            )
            .await?;

        let ModelSelection {
            provider_id,
            model_id,
            options,
        } = selection;
        let stream_id = StreamId::new(Ulid::generate());
        let generation = Some(MessageGeneration {
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            options,
            max_context,
            usage: None,
            request_digest: None,
        });
        let assistant_msg_id = self
            .start_streaming_message(
                session_id,
                input,
                stream_id,
                Some(profile.id.clone()),
                generation,
                &providers,
            )
            .await?;

        // Mark the warnings only after all fallible preparation has completed, so a failed
        // request cannot consume a warning before a client sees it.
        let mut context_notifications = match lock(&self.session_states).get_mut(session_id) {
            Some(state) => state.take_unreported_discovery_warnings(warnings),
            None => warnings,
        };
        context_notifications.extend(notifications);
        Ok(PendingStreamRequest {
            message_id: assistant_msg_id,
            providers,
            provider_id,
            model_id,
            provider_request,
            prompt_cache_key,
            context_compaction,
            compact_first,
            context_notifications,
            saved_context,
        })
    }

    /// Prepares to compact the conversation outside a turn. The caller ends the turn this starts.
    pub async fn prepare_compaction(
        &self,
        session_id: &SessionId,
        selection: kraai_types::ModelSelection,
    ) -> AgentResult<CompactionPreparation> {
        self.validate_model_options(
            &selection.provider_id,
            &selection.model_id,
            &selection.options,
            true,
        )
        .await?;
        let session = self
            .recover_interrupted_stream(self.require_session(session_id).await?)
            .await?;
        let Some(tip) = &session.tip_id else {
            return Ok(CompactionPreparation::default());
        };
        let selected_profile = Arc::new(self.resolve_selected_profile(&session)?);
        let (profile, workspace_dir) =
            self.with_runtime_state(session_id, &session.workspace_dir, |state| {
                if state.active_turn.is_none() {
                    state.promote_pending_workspace_dir();
                }
                let profile = state.active_turn_profile_or_start(selected_profile);
                (profile, state.active_workspace_dir.clone())
            });
        self.persist_turn_model(&session, &selection).await?;
        let providers = self.cloned_provider_manager();
        let TurnContext { context, .. } = self
            .turn_context(
                &session,
                Some(tip),
                Vec::new(),
                (&profile, &workspace_dir),
                model_context::ModelTarget {
                    selection: &selection,
                    providers: &providers,
                },
            )
            .await?;
        Ok(CompactionPreparation {
            notifications: context.notifications,
            compaction: context
                .compaction
                .filter(crate::ContextCompaction::is_worthwhile)
                .map(|compaction| PendingCompaction {
                    providers,
                    selection,
                    request: context.request,
                    compaction,
                }),
        })
    }

    async fn turn_context(
        &self,
        session: &SessionMeta,
        tip: Option<&MessageId>,
        pending_users: Vec<HistoryMessage>,
        (profile, workspace_dir): (&AgentProfile, &Path),
        target: model_context::ModelTarget<'_>,
    ) -> AgentResult<TurnContext> {
        let session_id = &session.id;
        let (selection, providers) = (target.selection, target.providers);
        let (provider_id, model_id) = (&selection.provider_id, &selection.model_id);
        let provider_type = providers.provider_type(provider_id).ok();
        let mut history = match tip {
            Some(tip) => {
                self.get_model_history(
                    session_id,
                    tip,
                    (provider_id, model_id),
                    provider_type,
                    !pending_users.is_empty(),
                )
                .await?
            }
            None => ModelHistory::default(),
        };
        history.messages.extend(pending_users);
        let provider = providers.get_provider(provider_id).ok_or_else(|| {
            kraai_provider_core::ProviderError::ProviderNotFound(provider_id.clone())
        })?;
        let system_prompt = self
            .build_turn_system_prompt(session_id, profile, workspace_dir)
            .await?;
        let model = provider.get_model(model_id).await;
        let max_context = model.as_ref().and_then(|model| model.max_context);
        let compaction_point = model
            .as_ref()
            .and_then(kraai_provider_core::Model::compaction_point);
        let mut context = self
            .build_model_context(
                session_id,
                history,
                &system_prompt,
                Some(ScriptToolDefinition::nushell()),
                compaction_point,
                target,
            )
            .await?;
        let prompt_cache_key = session.prompt_cache_key();
        context.compaction = context
            .compaction
            .map(|compaction| compaction.with_prompt_cache_key(prompt_cache_key.clone()));
        Ok(TurnContext {
            context,
            max_context,
            discovery_warnings: system_prompt.discovery_warnings,
            prompt_cache_key,
        })
    }
}

struct TurnContext {
    context: model_context::ModelContext,
    max_context: Option<usize>,
    discovery_warnings: Vec<String>,
    prompt_cache_key: String,
}
