use super::*;
use crate::compaction::{AssemblyBase, ContextCompaction, assemble};
use crate::context_plan::{self, CompactionEstimate, Economics, Pressure, Rebuild};
use kraai_persistence::{CacheObservation, ContextRefresh, ModelLayout};

const REFRESH_ATTEMPTS: usize = 3;

pub(super) struct ModelContext {
    pub(super) request: ProviderRequest,
    pub(super) compaction: Option<ContextCompaction>,
    pub(super) compact_first: bool,
    pub(super) notifications: Vec<String>,
    /// The context generation the request's layout was saved at.
    pub(super) generation: u64,
}

#[derive(Clone, Copy)]
struct RefreshInput<'a> {
    session_id: &'a SessionId,
    history: &'a Arc<[Message]>,
    previous: Option<&'a kraai_persistence::CompactionCheckpoint>,
    pinned_user: Option<&'a ConversationItem>,
    latest: &'a MessageId,
    prompt: &'a prompts::TurnSystemPrompt,
    script_tool: Option<&'a ScriptToolDefinition>,
    compaction_point: Option<usize>,
    selection: &'a kraai_types::ModelSelection,
    profile: crate::context_state::ProfileTurn<'a>,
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
        let (provider_id, model_id) = (&selection.provider_id, &selection.model_id);
        let store = self.persistence.compactions().clone();
        let mut checkpoints = store
            .compatible_checkpoints(
                history.iter().map(|message| &message.id),
                provider_id,
                model_id,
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
            .filter(|_| {
                !previous.as_ref().is_some_and(|checkpoint| {
                    checkpoint
                        .replacement
                        .iter()
                        .any(|item| matches!(item, ConversationItem::User { .. }))
                })
            })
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
        let previous_profile = history
            .iter()
            .rev()
            .filter(|message| !matches!(message.content, ConversationItem::User { .. }))
            .find_map(|message| message.agent_profile_id.as_deref());
        let profile = crate::context_state::ProfileTurn {
            name: &prompt.profile_name,
            switched: previous_profile.is_some_and(|previous| previous != prompt.profile_id),
        };
        let history: Arc<[Message]> = history.into_iter().skip(start).collect();
        let input = RefreshInput {
            session_id,
            history: &history,
            previous: previous.as_ref(),
            pinned_user: pinned_user.as_ref(),
            latest: &latest,
            prompt,
            script_tool: script_tool.as_ref(),
            compaction_point,
            selection,
            profile,
        };
        for _ in 0..REFRESH_ATTEMPTS {
            if let Some(context) = self.refresh_model_context(&input).await? {
                return Ok(context);
            }
        }
        Err(AgentError::conflict(
            "File context kept changing while the request was being prepared",
        ))
    }

    /// Returns `None` when the file context changed before the refresh could be saved.
    async fn refresh_model_context(
        &self,
        input: &RefreshInput<'_>,
    ) -> AgentResult<Option<ModelContext>> {
        let RefreshInput {
            session_id,
            history,
            previous,
            pinned_user,
            latest,
            prompt,
            script_tool,
            compaction_point,
            selection,
            profile,
        } = *input;
        let (provider_id, model_id) = (&selection.provider_id, &selection.model_id);
        let context_store = self.context_state_store.as_ref();
        let document = context_store.load(session_id).await?;
        let sequence = document.sequence.saturating_add(1);
        let layouts = document.layouts(provider_id, model_id).cloned();
        let workspace = prompt.workspace_dir.clone();
        let opened = document.open_files();
        let files = tokio::task::spawn_blocking(move || {
            crate::context_state::read_open_files(opened, &workspace)
        })
        .await?;
        let update = crate::context_state::update_entries(
            document.entries,
            files,
            prompt.instructions.clone(),
            history,
            previous.is_some(),
            sequence,
            &prompt.workspace_dir,
        );

        let mut observation = match context_store.cache_observation(provider_id, model_id).await {
            Ok(observation) => observation,
            Err(error) => {
                tracing::warn!(%error, "Failed to load prompt cache observations");
                None
            }
        };
        let observed = observe_cache(
            history,
            layouts
                .as_ref()
                .and_then(|layouts| layouts.submitted.as_ref()),
            selection,
            &mut observation,
        );

        let base = AssemblyBase {
            prefix: &prompt.prefix,
            previous,
            pinned_user,
            tool: script_tool,
            options: &selection.options,
        };
        let measurements = Measurements::new(history, previous, selection);
        let mut candidate = assemble(&base, &update.entries, history);
        candidate.request.measured = measurements.measured(&candidate.indices);
        let hashes = context_plan::request_hashes(&candidate.request);
        let reusable = context_plan::reusable_items(
            &hashes,
            layouts
                .as_ref()
                .and_then(|layouts| layouts.submitted.as_ref()),
        );
        let tokens: Vec<_> = candidate
            .request
            .messages
            .iter()
            .map(ConversationItem::estimated_tokens)
            .collect();
        let pressure = compaction_point.map(|compaction_point| Pressure {
            compaction_point,
            projected: candidate.request.input_tokens(),
        });
        let output_tokens = last_output_tokens(history, selection);
        let providers = self.cloned_provider_manager();
        let compaction_estimate = (!history.is_empty()).then(|| {
            let native = providers
                .supports_native_compaction(provider_id, model_id)
                .unwrap_or(false);
            compaction_estimate(
                &candidate,
                &tokens,
                &update.entries,
                previous,
                output_tokens,
                measurements.tail_start,
                native,
            )
        });
        let quote = providers.quote(provider_id, model_id).await;
        let has_price = quote.is_some();
        let price = move |usage: &kraai_types::TokenUsage| {
            quote
                .as_ref()
                .and_then(|quote| quote.estimate(usage))
                .map(|cost| cost.amount)
        };
        let economics = Economics::new(
            has_price.then_some(&price as context_plan::PriceFn<'_>),
            observation.as_ref(),
            output_tokens,
        );
        let plan = context_plan::plan(
            &context_plan::Candidate {
                tokens: &tokens,
                slots: &candidate.slots,
                entries: &update.entries,
                reusable,
            },
            &economics,
            pressure.as_ref(),
            compaction_estimate.as_ref(),
        );
        let instruction_order: Vec<_> = prompt
            .instructions
            .iter()
            .map(|section| section.key)
            .collect();
        let entries = context_plan::rebuild(
            update.entries.clone(),
            plan.cut,
            &Rebuild {
                slots: &candidate.slots,
                leading: candidate.leading,
                reusable,
                latest: history.last().map(|message| &message.id),
                sequence,
                instruction_order: &instruction_order,
            },
        );
        let (mut request, items, indices) = if entries == update.entries {
            (candidate.request, hashes, candidate.indices)
        } else {
            let assembled = assemble(&base, &entries, history);
            let items = context_plan::request_hashes(&assembled.request);
            (assembled.request, items, assembled.indices)
        };
        request.measured = measurements.measured(&indices);
        let Some(saved) = context_store
            .save_refresh(
                session_id,
                document.generation,
                ContextRefresh {
                    entries,
                    sequence,
                    removals: update.removals,
                    pending: Some(ModelLayout {
                        provider_id: provider_id.clone(),
                        model_id: model_id.clone(),
                        layout: context_plan::request_layout(&request, items, latest.clone()),
                    }),
                    observed: observed.clone(),
                },
                &history.iter().map(|message| message.id.clone()).collect(),
            )
            .await?
        else {
            return Ok(None);
        };
        if let Some(observation) = observation.as_ref().filter(|_| observed.is_some())
            && let Err(error) = context_store
                .save_cache_observation(provider_id, model_id, observation)
                .await
        {
            tracing::warn!(%error, "Failed to save prompt cache observations");
        }
        let compaction = (!history.is_empty()).then(|| ContextCompaction {
            store: self.persistence.compactions().clone(),
            usage_store: self.usage_store.clone(),
            context_store: self.context_state_store.clone(),
            session_id: session_id.clone(),
            prefix: prompt.prefix.clone(),
            entries: context_plan::compacted(&saved.entries, &instruction_order, sequence),
            generation: saved.generation,
            history: Arc::clone(history),
            message_indices: indices,
            measured_through: measurements.measured_through,
            tail_start: measurements.tail_start,
            previous_boundary: previous.map(|checkpoint| checkpoint.covered_through.clone()),
            on_usage: None,
            usage_barrier: None,
            image_resolver: None,
        });
        Ok(Some(ModelContext {
            request,
            compaction,
            compact_first: plan.compact,
            notifications: crate::context_state::notifications(
                update.file_notifications,
                &update.sections,
                &profile,
            ),
            generation: saved.generation,
        }))
    }
}

/// Compares the cache use reported for the last sent request with what its layout expected.
fn observe_cache(
    history: &[Message],
    submitted: Option<&kraai_persistence::RequestLayout>,
    selection: &kraai_types::ModelSelection,
    observation: &mut Option<CacheObservation>,
) -> Option<ModelLayout> {
    let layout = submitted.filter(|layout| !layout.observed)?;
    let usage = history.iter().find_map(|message| {
        let generation = message.generation.as_ref()?;
        (message.parent_id.as_ref() == Some(&layout.latest)
            && generation.provider_id == selection.provider_id
            && generation.model_id == selection.model_id)
            .then_some(snapshot::message_context_usage(message)?.usage)
    })?;
    context_plan::observe(
        observation.get_or_insert_with(CacheObservation::default),
        layout,
        &usage,
    );
    Some(ModelLayout {
        provider_id: selection.provider_id.clone(),
        model_id: selection.model_id.clone(),
        layout: layout.clone(),
    })
}

/// Provider-reported request sizes from the replies in the history.
struct Measurements {
    /// The latest reported usage and the index of the reply that carries it.
    reported: Option<(usize, kraai_types::TokenUsage)>,
    /// The size of a request that ends with each history message, from the reply after it.
    measured_through: Vec<Option<usize>>,
    /// Compaction keeps the history from here on verbatim.
    tail_start: usize,
}

impl Measurements {
    fn new(
        history: &[Message],
        previous: Option<&kraai_persistence::CompactionCheckpoint>,
        selection: &kraai_types::ModelSelection,
    ) -> Self {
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
        let measured_through = history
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
        Self {
            reported,
            measured_through,
            tail_start,
        }
    }

    /// `indices` holds the request item of each history message.
    fn measured(&self, indices: &[usize]) -> Option<kraai_provider_core::MeasuredInput> {
        let (index, usage) = self.reported.as_ref()?;
        indices
            .get(*index)
            .map(|item| kraai_provider_core::MeasuredInput {
                items: item + 1,
                tokens: usage.used_context_tokens(),
            })
    }
}

fn last_output_tokens(history: &[Message], selection: &kraai_types::ModelSelection) -> usize {
    history
        .iter()
        .rev()
        .find_map(|message| {
            let context = snapshot::message_context_usage(message)?;
            (context.provider_id == selection.provider_id && context.model_id == selection.model_id)
                .then(|| {
                    context
                        .usage
                        .output_tokens
                        .saturating_add(context.usage.reasoning_tokens)
                })
        })
        .unwrap_or(0)
}

/// The compacted request keeps the system prompt, recent user messages, the summary, the
/// current context entries and the history from `tail_start` on.
fn compaction_estimate(
    candidate: &crate::compaction::Assembled,
    tokens: &[usize],
    entries: &[kraai_persistence::ContextEntry],
    previous: Option<&kraai_persistence::CompactionCheckpoint>,
    output_tokens: usize,
    tail_start: usize,
    native: bool,
) -> CompactionEstimate {
    let kept_tokens = tokens.first().copied().unwrap_or(0);
    let summary_tokens = previous
        .and_then(|checkpoint| checkpoint.usage.as_ref())
        .map_or(output_tokens, |usage| {
            usage.output_tokens.saturating_add(usage.reasoning_tokens)
        });
    let tail_item = candidate
        .indices
        .get(tail_start)
        .copied()
        .unwrap_or(tokens.len());
    let user_budget = if native { 64_000 } else { 20_000 };
    let user_tokens = candidate
        .request
        .messages
        .iter()
        .zip(tokens)
        .take(tail_item)
        .filter(|(item, _)| matches!(item, ConversationItem::User { .. }))
        .map(|(_, tokens)| *tokens)
        .fold(0, usize::saturating_add)
        .min(user_budget);
    let tail_tokens = tokens
        .iter()
        .zip(&candidate.slots)
        .skip(tail_item)
        .filter(|(_, slot)| slot.is_none())
        .map(|(tokens, _)| *tokens)
        .fold(0, usize::saturating_add);
    let current_tokens = entries
        .iter()
        .filter(|entry| entry.state == kraai_persistence::ContextEntryState::Current)
        .map(|entry| kraai_types::estimate_text_tokens(&entry.text))
        .fold(0, usize::saturating_add);
    CompactionEstimate {
        kept_tokens,
        summary_tokens,
        result_tokens: kept_tokens
            .saturating_add(user_tokens)
            .saturating_add(summary_tokens)
            .saturating_add(current_tokens)
            .saturating_add(tail_tokens),
    }
}
