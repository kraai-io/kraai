use super::live_reasoning::{LiveReasoning, requests_per_turn};
use super::*;
use crate::compaction::{Assembled, AssemblyBase, ContextCompaction, SavedContext, assemble};
use crate::context_plan::{self, CompactionEstimate, Economics, Pressure, Rebuild};
use crate::rereads::{self, drops::OpenText};
use crate::turn_history::HistoryMessage;
use kraai_persistence::{
    CacheObservation, CompactionCheckpoint, ContextRefresh, DroppedRead, ModelLayout, ModelLayouts,
    ReplyUsage, RequestLayout,
};
use kraai_provider_core::RequestItem;

const REFRESH_ATTEMPTS: usize = 3;

pub(super) struct ModelContext {
    pub(super) request: ProviderRequest,
    pub(super) compaction: Option<ContextCompaction>,
    pub(super) compact_first: bool,
    pub(super) notifications: Vec<String>,
    pub(super) saved: SavedContext,
}

pub(super) struct ModelTarget<'a> {
    pub(super) selection: &'a kraai_types::ModelSelection,
    pub(super) providers: &'a ProviderManager,
}

#[derive(Default)]
pub(super) struct ModelHistory {
    pub(super) messages: Vec<HistoryMessage>,
    pub(super) after_checkpoint: usize,
    pub(super) checkpoint: Option<CompactionCheckpoint>,
}

#[derive(Clone, Copy)]
struct RefreshInput<'a> {
    session_id: &'a SessionId,
    history: &'a Arc<[HistoryMessage]>,
    previous: Option<&'a CompactionCheckpoint>,
    pinned_user: Option<&'a ConversationItem>,
    latest: &'a MessageId,
    prompt: &'a prompts::TurnSystemPrompt,
    script_tool: Option<&'a ScriptToolDefinition>,
    compaction_point: Option<usize>,
    selection: &'a kraai_types::ModelSelection,
    providers: &'a ProviderManager,
    provider_type: Option<&'static str>,
}

impl ModelContext {
    #[cfg(test)]
    pub(super) fn due_compaction(self) -> Option<ContextCompaction> {
        self.compaction.filter(|_| self.compact_first)
    }
}

impl AgentManager {
    pub(super) fn provider_type(&self, provider_id: &ProviderId) -> Option<&'static str> {
        read(&self.providers).provider_type(provider_id).ok()
    }

    pub(super) async fn get_model_history(
        &self,
        session_id: &SessionId,
        from: &MessageId,
        identity: (&ProviderId, &ModelId),
        provider_type: Option<&str>,
        latest_user_pending: bool,
    ) -> AgentResult<ModelHistory> {
        let store = self.persistence.compactions();
        let known = self.turn_history(session_id);
        let mut cursor = HistoryCursor::new(self.message_store.as_ref(), Some(from.clone()));
        let mut walked: Vec<HistoryMessage> = Vec::new();
        let mut checkpoint = None;
        let mut covered_user = None;
        let mut found_user = latest_user_pending;
        let mut passed_known = false;
        while (checkpoint.is_none() || !found_user)
            && let Some(next) = cursor.next_id()
        {
            if checkpoint.is_some()
                && let Some(user) = known.latest_user_from(next)
            {
                covered_user = Some(user.clone());
                break;
            }
            let page: Vec<HistoryMessage> =
                if !passed_known && let Some(messages) = known.through(next) {
                    passed_known = true;
                    cursor.pass(messages.iter().rev().map(|message| &**message))?;
                    messages.iter().rev().cloned().collect()
                } else {
                    let page = cursor.next_page().await?.unwrap_or_default();
                    page.into_iter()
                        .map(|message| {
                            let same = (!passed_known).then(|| known.get(&message.id)).flatten();
                            passed_known |= known.starts_at(&message.id);
                            same.cloned().unwrap_or_else(|| message.into())
                        })
                        .collect()
                };
            let mut boundaries = if checkpoint.is_some() {
                HashMap::new()
            } else {
                store
                    .compatible_checkpoints(
                        session_id,
                        page.iter().map(|message| &message.id),
                        identity.0,
                        provider_type,
                        identity.1,
                    )
                    .await?
            };
            for message in page {
                if checkpoint.is_none() {
                    checkpoint = boundaries.remove(&message.id);
                    found_user |= message.is_user();
                    walked.push(message);
                } else if message.is_user() {
                    found_user = true;
                    covered_user = Some(message);
                }
                if checkpoint.is_some() && found_user {
                    break;
                }
            }
        }
        self.remember_turn_history(
            session_id,
            TurnHistory::new(from, &walked, covered_user.clone()),
        );
        let after_checkpoint = checkpoint
            .as_ref()
            .map_or(0, |_| 1 + usize::from(covered_user.is_some()));
        walked.extend(covered_user);
        walked.reverse();
        Ok(ModelHistory {
            messages: walked,
            after_checkpoint,
            checkpoint,
        })
    }

    pub(super) async fn retained_history(
        &self,
        session_id: &SessionId,
        from: &MessageId,
        identity: (&ProviderId, &ModelId),
    ) -> AgentResult<Vec<HistoryMessage>> {
        let ModelHistory {
            mut messages,
            after_checkpoint,
            ..
        } = self
            .get_model_history(
                session_id,
                from,
                identity,
                self.provider_type(identity.0),
                false,
            )
            .await?;
        Ok(messages.split_off(after_checkpoint))
    }

    pub(super) async fn build_model_context(
        &self,
        session_id: &SessionId,
        history: ModelHistory,
        prompt: &prompts::TurnSystemPrompt,
        script_tool: Option<ScriptToolDefinition>,
        compaction_point: Option<usize>,
        target: ModelTarget<'_>,
    ) -> AgentResult<ModelContext> {
        let ModelTarget {
            selection,
            providers,
        } = target;
        let provider_type = providers.provider_type(&selection.provider_id).ok();
        let ModelHistory {
            messages: history,
            after_checkpoint: start,
            checkpoint: previous,
        } = history;
        let latest_user = history
            .iter()
            .enumerate()
            .rev()
            .find(|(_, message)| message.is_user());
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
        let history: Arc<[HistoryMessage]> = history.into_iter().skip(start).collect();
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
            providers,
            provider_type,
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
            providers,
            provider_type,
        } = *input;
        let (provider_id, model_id) = (&selection.provider_id, &selection.model_id);
        let context_store = self.context_state_store.as_ref();
        let document = context_store.load(session_id).await?;
        let sequence = document.sequence.saturating_add(1);
        let layouts = document.layouts(provider_id, model_id).cloned();
        let submitted = layouts
            .as_ref()
            .and_then(|layouts| layouts.submitted.as_ref());
        let opened = document.open_files();
        let update =
            if opened.is_empty() && prompt.instructions.is_empty() && document.entries.is_empty() {
                crate::context_state::EntryUpdate {
                    entries: Vec::new(),
                    shown: Vec::new(),
                    mutations: Vec::new(),
                    file_notifications: Vec::new(),
                    sections: Vec::new(),
                }
            } else {
                let workspace = prompt.workspace_dir.clone();
                let instructions = prompt.instructions.clone();
                let retained = Arc::clone(history);
                let compacted = previous.is_some();
                tokio::task::spawn_blocking(move || {
                    let files = crate::context_state::read_open_files(opened, &workspace);
                    crate::context_state::update_entries(
                        document.entries,
                        files,
                        instructions,
                        &retained,
                        compacted,
                        sequence,
                        &workspace,
                    )
                })
                .await?
            };

        let observation = self
            .cache_observation(session_id, history, submitted, selection)
            .await;
        let cache_expired = submitted
            .zip(cache_lifetime_secs(history, selection))
            .is_some_and(|(layout, lifetime)| {
                layout.cache_expired(lifetime, current_unix_timestamp())
            });

        let base = AssemblyBase {
            prefix: &prompt.prefix,
            previous,
            pinned_user,
            tool: script_tool,
            options: &selection.options,
            image_limits: providers.image_limits(provider_id, model_id).await,
        };
        let mut candidate = assemble(&base, &update.entries, history, &document.dropped);
        let hashes = context_plan::request_hashes(&candidate.request);
        let candidate_digests = context_plan::prefix_digests(&hashes);
        let measurements = Measurements::new(
            history,
            previous,
            selection,
            layouts.as_ref(),
            (&candidate, &candidate_digests),
        );
        candidate.request.measured = measurements.measured(&candidate.request, &candidate.indices);
        let reusable = context_plan::reusable_items(&hashes, submitted);
        let tokens: Vec<_> = candidate
            .request
            .messages
            .iter()
            .map(RequestItem::estimated_tokens)
            .collect();
        let pressure = compaction_point.map(|compaction_point| Pressure {
            compaction_point,
            projected: candidate.request.input_tokens(),
        });
        let output_tokens = last_output_tokens(history, selection);
        let own_opaque_reasoning = |message: &Message| -> Vec<u64> {
            let ConversationItem::Assistant { items } = &message.content else {
                return Vec::new();
            };
            if message.generation.as_ref().is_some_and(|generation| {
                generation.provider_id != *provider_id || generation.model_id != *model_id
            }) {
                return Vec::new();
            }
            items
                .iter()
                .filter_map(|item| {
                    let kraai_types::AssistantItem::Reasoning {
                        provider_id: source,
                        provider_type: source_type,
                        payload,
                    } = item
                    else {
                        return None;
                    };
                    (source == provider_id && Some(source_type.as_str()) == provider_type)
                        .then(|| providers.opaque_reasoning(provider_id, payload))?
                })
                .collect()
        };
        let changed_image = candidate
            .without_images
            .contains(&reusable)
            .then_some(reusable);
        let replayed = |index: usize| {
            candidate
                .indices
                .get(index)
                .is_some_and(|position| changed_image.is_none_or(|changed| *position < changed))
        };
        let live = LiveReasoning::find(history, selection, own_opaque_reasoning, replayed);
        let opaque_reasoning = live
            .last
            .and_then(|index| candidate.indices.get(index).copied());
        let (drops, savings) = drop_open_reads(
            history,
            &candidate,
            &tokens,
            opaque_reasoning,
            &update.shown,
        );
        drop(update.shown);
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
            cache_expired,
            output_tokens,
            if live.newly_dropped {
                requests_per_turn(history)
            } else {
                1
            },
        );
        let plan = context_plan::plan(
            &context_plan::Candidate {
                tokens: &tokens,
                slots: &candidate.slots,
                entries: &update.entries,
                drops: &savings,
                reusable,
                opaque_reasoning,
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
        let (mut entries, changed) = context_plan::rebuild(
            update.entries,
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
        let dropped: Vec<_> = drops
            .into_iter()
            .filter(|(position, _)| *position >= plan.cut)
            .map(|(_, drop)| drop)
            .collect();
        let all_dropped: Vec<_> = document.dropped.iter().chain(&dropped).cloned().collect();
        let (mut request, mut items, mut digests, indices, mut slots) =
            if !changed && dropped.is_empty() {
                (
                    candidate.request,
                    hashes,
                    candidate_digests,
                    candidate.indices,
                    candidate.slots,
                )
            } else {
                let assembled = assemble(&base, &entries, history, &all_dropped);
                let items = context_plan::request_hashes(&assembled.request);
                let digests = context_plan::prefix_digests(&items);
                (
                    assembled.request,
                    items,
                    digests,
                    assembled.indices,
                    assembled.slots,
                )
            };
        request.measured = measurements.measured(&request, &indices);
        if !plan.compact
            && let Some(entry) = compaction_point.and_then(|compaction_point| {
                crate::context_state::usage_entry(
                    request.input_tokens(),
                    compaction_point,
                    history.last().map(|message| message.id.clone()),
                    sequence,
                )
            })
        {
            let item = RequestItem::from(ConversationItem::FileContext {
                text: entry.text.clone(),
            });
            items.push(context_plan::item_hash(&item));
            digests = context_plan::prefix_digests(&items);
            request.messages.push(item);
            slots.push(Some(entries.len()));
            entries.push(entry);
        }
        let measured_through = measurements.measured_through(&request, &indices, &digests);
        let Some(saved) = context_store
            .save_refresh(
                session_id,
                document.generation,
                ContextRefresh {
                    entries,
                    sequence,
                    mutations: update.mutations,
                    dropped,
                },
                &history.iter().map(|message| message.id.clone()).collect(),
            )
            .await?
        else {
            return Ok(None);
        };
        let sent = context_plan::reusable_items(&items, submitted);
        let positions = context_plan::entry_positions(&slots, saved.entries.len());
        let unsent = |index: usize| {
            positions
                .get(index)
                .copied()
                .flatten()
                .is_some_and(|position| position >= sent)
        };
        let kept: HashSet<_> = history
            .get(measurements.tail_start..)
            .unwrap_or_default()
            .iter()
            .map(|message| &message.id)
            .collect();
        let compaction = (!history.is_empty()).then(|| ContextCompaction {
            store: self.persistence.compactions().clone(),
            usage_store: self.usage_store.clone(),
            context_store: self.context_state_store.clone(),
            session_id: session_id.clone(),
            prompt_cache_key: session_id.to_string(),
            prefix: prompt.prefix.clone(),
            entries: context_plan::compacted(
                saved.entries,
                &unsent,
                &kept,
                &instruction_order,
                sequence,
            ),
            dropped: all_dropped,
            generation: saved.generation,
            history: Arc::clone(history),
            message_indices: indices,
            measured_through,
            tail_start: measurements.tail_start,
            image_limits: base.image_limits,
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
            ),
            saved: SavedContext {
                generation: saved.generation,
                latest: latest.clone(),
            },
        }))
    }

    /// Records the usage reported for the last sent request, if not yet recorded, and returns
    /// what the model's reported usage showed about prompt caching. Failing to record it only
    /// leaves it for a later request to record.
    async fn cache_observation(
        &self,
        session_id: &SessionId,
        history: &[HistoryMessage],
        submitted: Option<&RequestLayout>,
        selection: &kraai_types::ModelSelection,
    ) -> Option<CacheObservation> {
        let store = self.context_state_store.as_ref();
        let (provider_id, model_id) = (&selection.provider_id, &selection.model_id);
        let reply = unrecorded_reply(history, submitted, selection);
        let recorded = match &reply {
            Some(reply) => store.record_reply(session_id, reply).await,
            None => store.cache_observation(provider_id, model_id).await,
        };
        let error = match recorded {
            Ok(observation) => return observation,
            Err(error) => error,
        };
        tracing::warn!(%error, "Failed to record prompt cache observations");
        let mut observation = store
            .cache_observation(provider_id, model_id)
            .await
            .ok()
            .flatten();
        if let Some(reply) = reply {
            observation
                .get_or_insert_with(CacheObservation::default)
                .record(&reply.layout.layout, &reply.usage);
        }
        observation
    }
}

/// The usage reported for the last sent request, unless it was already recorded.
fn unrecorded_reply(
    history: &[HistoryMessage],
    submitted: Option<&RequestLayout>,
    selection: &kraai_types::ModelSelection,
) -> Option<ReplyUsage> {
    let layout = submitted.filter(|layout| !layout.observed)?;
    let digest = context_plan::request_digest(&layout.items);
    let (reply, usage) = history.iter().find_map(|message| {
        let generation = message.generation.as_ref()?;
        (message.parent_id.as_ref() == Some(&layout.latest)
            && generation.provider_id == selection.provider_id
            && generation.model_id == selection.model_id
            && generation.request_digest == Some(digest))
        .then_some((
            message.id.clone(),
            snapshot::message_context_usage(message)?.usage,
        ))
    })?;
    Some(ReplyUsage {
        layout: ModelLayout {
            provider_id: selection.provider_id.clone(),
            model_id: selection.model_id.clone(),
            layout: layout.clone(),
        },
        reply,
        usage,
    })
}

/// Provider-reported request sizes from the replies in the history.
struct Measurements {
    reported: Option<Reported>,
    /// The size of a request that ends with each history message, from the reply after it.
    measured_through: Vec<Option<Sample>>,
    /// Compaction keeps the history from here on verbatim.
    tail_start: usize,
}

#[derive(Clone, Copy)]
struct Sample {
    tokens: usize,
    /// The digest of the request the reply answered.
    digest: Option<u64>,
}

impl Sample {
    /// Whether the reply answered the items of a request before `item`, given the
    /// [`context_plan::prefix_digests`] of that request.
    fn answered(self, digests: &[u64], item: usize) -> bool {
        self.digest
            .is_some_and(|digest| digests.get(item) == Some(&digest))
    }
}

/// The latest reported usage whose request is known.
struct Reported {
    /// The history index of the reply that carries it.
    reply: usize,
    tokens: usize,
    /// The estimated size of the request the reply answered.
    request_tokens: usize,
}

impl Measurements {
    /// `candidate` is the request being built, with the prefix digests of its items.
    fn new(
        history: &[HistoryMessage],
        previous: Option<&CompactionCheckpoint>,
        selection: &kraai_types::ModelSelection,
        layouts: Option<&ModelLayouts>,
        (candidate, digests): (&crate::compaction::Assembled, &[u64]),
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
                .map(|context| {
                    let digest = message
                        .generation
                        .as_ref()
                        .and_then(|generation| generation.request_digest);
                    (context.usage, digest)
                })
        };
        let measured = layouts.and_then(|layouts| layouts.measured.as_ref());
        let submitted = layouts
            .and_then(|layouts| layouts.submitted.as_ref())
            .map(|layout| (layout, context_plan::request_digest(&layout.items)));
        let reported = history
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, message)| Some((index, message, usage(message)?)))
            .find_map(|(reply, message, (usage, digest))| {
                let item = candidate.indices.get(reply).copied()?;
                let sample = Sample {
                    tokens: usage.used_context_tokens(),
                    digest,
                };
                let request_tokens = if sample.answered(digests, item) {
                    prefix_tokens(&candidate.request, item)
                } else if let Some(measured) =
                    measured.filter(|measured| measured.reply == message.id)
                {
                    measured.estimated_tokens
                } else if let Some((submitted, _)) =
                    submitted.filter(|(_, submitted)| digest == Some(*submitted))
                {
                    submitted.estimated_tokens
                } else {
                    return None;
                };
                Some(Reported {
                    reply,
                    tokens: sample.tokens,
                    request_tokens,
                })
            });
        let measured_through = history
            .iter()
            .skip(1)
            .map(|message| {
                usage(message).map(|(usage, digest)| Sample {
                    tokens: usage.prompt_tokens(),
                    digest,
                })
            })
            .chain([None])
            .collect();
        let tail_start = history
            .iter()
            .rposition(|message| snapshot::message_context_usage(message).is_some())
            .filter(|index| *index > 0)
            .or_else(|| {
                history
                    .iter()
                    .rposition(|message| {
                        matches!(message.content, ConversationItem::Assistant { .. })
                    })
                    .filter(|index| *index > 0)
            })
            .unwrap_or(history.len());
        Self {
            reported,
            measured_through,
            tail_start,
        }
    }

    /// The reported size of `request` up to and including the reply, with the items before the
    /// reply that differ from the measured request counted at their estimate. `indices` holds
    /// the request item of each history message.
    fn measured(
        &self,
        request: &ProviderRequest,
        indices: &[usize],
    ) -> Option<kraai_provider_core::MeasuredInput> {
        let reported = self.reported.as_ref()?;
        let item = *indices.get(reported.reply)?;
        Some(kraai_provider_core::MeasuredInput {
            items: item + 1,
            tokens: reported.corrected(reported.tokens, request, item),
        })
    }

    /// The reported size of the request that ends with each history message of `request`, given
    /// the [`context_plan::prefix_digests`] of `request`. The latest known one is corrected the
    /// way [`Self::measured`] is; the others count only where `request` repeats the exact items
    /// they measured.
    fn measured_through(
        &self,
        request: &ProviderRequest,
        indices: &[usize],
        digests: &[u64],
    ) -> Vec<Option<usize>> {
        self.measured_through
            .iter()
            .zip(indices.iter().skip(1))
            .enumerate()
            .map(|(index, (sample, item))| {
                let sample = (*sample)?;
                match &self.reported {
                    Some(reported) if reported.reply == index + 1 => {
                        Some(reported.corrected(sample.tokens, request, *item))
                    }
                    _ => sample.answered(digests, *item).then_some(sample.tokens),
                }
            })
            .chain([None])
            .collect()
    }
}

impl Reported {
    /// `tokens` reported for the items before `item` of the measured request, with the items
    /// before `item` of `request` counted instead at their estimate where they differ.
    fn corrected(&self, tokens: usize, request: &ProviderRequest, item: usize) -> usize {
        tokens
            .saturating_add(prefix_tokens(request, item))
            .saturating_sub(self.request_tokens)
    }
}

fn prefix_tokens(request: &ProviderRequest, items: usize) -> usize {
    request
        .messages
        .iter()
        .take(items)
        .map(RequestItem::estimated_tokens)
        .fold(0, usize::saturating_add)
}

/// How long the provider keeps what this session last wrote to its cache, if it says so.
fn cache_lifetime_secs(
    history: &[HistoryMessage],
    selection: &kraai_types::ModelSelection,
) -> Option<u32> {
    history.iter().rev().find_map(|message| {
        let generation = message.generation.as_ref()?;
        (generation.provider_id == selection.provider_id
            && generation.model_id == selection.model_id)
            .then(|| generation.usage.as_ref()?.cache_lifetime_secs)?
    })
}

fn last_output_tokens(
    history: &[HistoryMessage],
    selection: &kraai_types::ModelSelection,
) -> usize {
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
    previous: Option<&CompactionCheckpoint>,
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
        .filter(|(item, _)| matches!(***item, ConversationItem::User { .. }))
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
        .filter(|entry| entry.state.is_current())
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

/// The drop each history item would get, by request position, and the tokens each item would
/// shed. Nothing before reasoning the provider may discard is dropped.
fn drop_open_reads(
    history: &[HistoryMessage],
    candidate: &Assembled,
    tokens: &[usize],
    opaque_reasoning: Option<usize>,
    shown: &[OpenText],
) -> (Vec<(usize, DroppedRead)>, Vec<usize>) {
    let mut savings = vec![0; tokens.len()];
    let mut drops = Vec::new();
    if shown.is_empty() {
        return (drops, savings);
    }
    let open = std::cell::LazyCell::new(|| rereads::drops::index(shown));
    for (message, &position) in history.iter().zip(&candidate.indices) {
        if opaque_reasoning.is_some_and(|reasoning| position <= reasoning) {
            continue;
        }
        let Some(item) = candidate.request.messages.get(position) else {
            continue;
        };
        let Some(stdout) = rereads::drops::eligible_stdout(item) else {
            continue;
        };
        let Some(drop) = rereads::drops::drop_open_reads(&message.id, stdout, &open) else {
            continue;
        };
        let after =
            rereads::drops::apply(ConversationItem::clone(item), &[&drop]).estimated_tokens();
        if let (Some(saved), Some(before)) = (savings.get_mut(position), tokens.get(position)) {
            *saved = before.saturating_sub(after);
        }
        drops.push((position, drop));
    }
    (drops, savings)
}
