use super::*;
use crate::compaction::{ContextCompaction, assemble};

pub(super) struct ModelContext {
    pub(super) request: ProviderRequest,
    pub(super) compaction: Option<ContextCompaction>,
    pub(super) compact_first: bool,
    pub(super) notifications: Vec<String>,
}

impl ModelContext {
    #[cfg(test)]
    pub(super) fn due_compaction(self) -> Option<ContextCompaction> {
        self.compaction.filter(|_| self.compact_first)
    }
}

impl AgentManager {
    pub(super) async fn get_model_history(
        &self,
        from: &MessageId,
        identity: (&ProviderId, &ModelId),
        latest_user_pending: bool,
    ) -> AgentResult<Vec<Message>> {
        let store = self.persistence.compactions().clone();
        let mut cursor = HistoryCursor::new(self.message_store.as_ref(), Some(from.clone()));
        let mut history = Vec::new();
        let mut covered = false;
        let mut found_user = latest_user_pending;
        'walk: while let Some(page) = cursor.next_page().await? {
            let boundaries = if covered {
                HashMap::new()
            } else {
                store
                    .compatible_checkpoints(
                        page.iter().map(|message| &message.id),
                        identity.0,
                        identity.1,
                    )
                    .await?
            };
            for message in page {
                let user = matches!(message.content, ConversationItem::User { .. });
                let boundary = boundaries.contains_key(&message.id);
                if !covered || (!found_user && user) {
                    history.push(message);
                }
                found_user |= user;
                covered |= boundary;
                if covered && found_user {
                    break 'walk;
                }
            }
        }
        history.reverse();
        Ok(history)
    }

    pub(super) async fn retained_history(
        &self,
        from: &MessageId,
        identity: (&ProviderId, &ModelId),
    ) -> AgentResult<Vec<Message>> {
        let history = self.get_model_history(from, identity, false).await?;
        let checkpoints = self
            .persistence
            .compactions()
            .compatible_checkpoints(
                history.iter().map(|message| &message.id),
                identity.0,
                identity.1,
            )
            .await?;
        let start = history
            .iter()
            .rposition(|message| checkpoints.contains_key(&message.id))
            .map_or(0, |index| index + 1);
        Ok(history.into_iter().skip(start).collect())
    }

    pub(super) async fn build_model_context(
        &self,
        session_id: &SessionId,
        history: Vec<Message>,
        prompt: &prompts::TurnSystemPrompt,
        script_tool: Option<ScriptToolDefinition>,
        compaction_point: Option<usize>,
        selection: &kraai_types::ModelSelection,
    ) -> AgentResult<ModelContext> {
        let store = self.persistence.compactions().clone();
        let mut checkpoints = store
            .compatible_checkpoints(
                history.iter().map(|message| &message.id),
                &selection.provider_id,
                &selection.model_id,
            )
            .await?;
        let (start, previous) = history
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, message)| {
                checkpoints
                    .remove(&message.id)
                    .map(|checkpoint| (index + 1, Some(checkpoint)))
            })
            .unwrap_or((0, None));
        let latest_user = history
            .iter()
            .enumerate()
            .rev()
            .find(|(_, message)| matches!(message.content, ConversationItem::User { .. }));
        let pinned_user = latest_user
            .filter(|(index, _)| *index < start)
            .map(|(_, message)| match &message.content {
                ConversationItem::User { content } => ConversationItem::User {
                    content: content.without_images(),
                },
                other @ (ConversationItem::FileContext { .. }
                | ConversationItem::Compaction { .. }
                | ConversationItem::System { .. }
                | ConversationItem::Assistant { .. }
                | ConversationItem::ScriptResult { .. }) => other.clone(),
            });
        let latest = history
            .last()
            .map(|message| message.id.clone())
            .ok_or_else(|| eyre!("Cannot prepare file context without a conversation message"))?;
        let history: Vec<_> = history.into_iter().skip(start).collect();
        let files = crate::context_state::refresh_context_state(
            self.context_state_store.as_ref(),
            session_id,
            &latest,
            &history,
            previous
                .as_ref()
                .map(|checkpoint| &checkpoint.covered_through),
            prompt.instructions.clone(),
            &prompt.workspace_dir,
        )
        .await?;
        let superseded_usage: HashSet<_> = previous
            .iter()
            .flat_map(|checkpoint| &checkpoint.superseded_usage)
            .collect();
        let usage = |message: &Message| {
            (!superseded_usage.contains(&message.id))
                .then(|| snapshot::message_context_usage(message))
                .flatten()
                .filter(|context| {
                    context.provider_id == selection.provider_id
                        && context.model_id == selection.model_id
                })
                .map(|context| context.usage)
        };
        let reported = history
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, message)| usage(message).map(|usage| (index, usage)));
        let measured_through: Vec<_> = history
            .iter()
            .skip(1)
            .map(|message| usage(message).map(|usage| usage.prompt_tokens()))
            .chain([None])
            .collect();
        let tail_start = history
            .iter()
            .rposition(|message| snapshot::message_context_usage(message).is_some())
            .filter(|index| *index > 0)
            .unwrap_or(history.len());
        let history: Arc<[Message]> = history.into();
        let (mut request, mut message_indices) = assemble(
            &prompt.prefix,
            &files,
            previous.as_ref(),
            &history,
            script_tool,
            &selection.options,
        );
        if let Some(user) = &pinned_user
            && !previous.as_ref().is_some_and(|p| {
                p.replacement
                    .iter()
                    .any(|item| matches!(item, ConversationItem::User { .. }))
            })
        {
            request.messages.insert(1, user.clone());
            message_indices.iter_mut().for_each(|index| *index += 1);
        }
        crate::context_state::append_notifications(&mut request, &files.notifications);
        request.measured = reported.and_then(|(index, usage)| {
            message_indices
                .get(index)
                .map(|item| kraai_provider_core::MeasuredInput {
                    items: item + 1,
                    tokens: usage.used_context_tokens(),
                })
        });
        let compact_first = compaction_point.is_some_and(|point| request.input_tokens() >= point);
        let notifications = files.notifications.clone();
        let compaction = (!history.is_empty()).then(|| ContextCompaction {
            store,
            usage_store: self.usage_store.clone(),
            session_id: session_id.clone(),
            prefix: prompt.prefix.clone(),
            context: files,
            history,
            message_indices,
            measured_through,
            tail_start,
            previous_boundary: previous.map(|checkpoint| checkpoint.covered_through),
            on_usage: None,
            usage_barrier: None,
            image_resolver: None,
        });
        Ok(ModelContext {
            request,
            compaction,
            compact_first,
            notifications,
        })
    }
}
