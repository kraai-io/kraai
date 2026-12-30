use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use color_eyre::eyre::{Result, eyre};
use kraai_persistence::{
    CompactionCheckpoint, ContextEntry, ContextStateStore, DroppedRead, RequestUsageStore,
    SqliteCompactionStore,
};
use kraai_provider_core::{MeasuredInput, ProviderManager, ProviderRequest, RequestItem};
use kraai_types::{
    ContentPart, ConversationItem, MessageContent, MessageId, MessageStatus, ModelId, ProviderId,
    RequestUsage, SessionId,
};

use crate::turn_history::HistoryMessage;

mod summary;
#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct ContextCompaction {
    pub(crate) store: SqliteCompactionStore,
    pub(crate) usage_store: Arc<dyn RequestUsageStore>,
    pub(crate) context_store: Arc<dyn ContextStateStore>,
    pub(crate) session_id: SessionId,
    pub(crate) prompt_cache_key: String,
    pub(crate) prefix: String,
    /// The entries the compacted request keeps, from [`crate::context_plan::compacted`].
    pub(crate) entries: Vec<ContextEntry>,
    pub(crate) dropped: Vec<DroppedRead>,
    /// The context generation `entries` were saved at.
    pub(crate) generation: u64,
    pub(crate) history: Arc<[HistoryMessage]>,
    pub(crate) message_indices: Vec<usize>,
    /// The provider-reported size of a request that ends with each history message, taken from
    /// the usage of the response that followed it.
    pub(crate) measured_through: Vec<Option<usize>>,
    pub(crate) tail_start: usize,
    pub(crate) previous_boundary: Option<MessageId>,
    pub(crate) on_usage: Option<Arc<dyn Fn(RequestUsage) + Send + Sync>>,
    pub(crate) image_resolver: Option<Arc<dyn kraai_provider_core::ImageResolver>>,
    pub(crate) usage_barrier: Option<Arc<tokio::sync::RwLock<()>>>,
}

impl std::fmt::Debug for ContextCompaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextCompaction")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

pub struct CompactionOutcome {
    pub request: ProviderRequest,
    pub requests: Vec<RequestUsage>,
    /// What `request` was built from, or `None` when its entries could not be saved.
    pub saved: Option<SavedContext>,
}

/// The saved file context a request was built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedContext {
    pub(crate) generation: u64,
    /// The message the reply follows.
    pub(crate) latest: MessageId,
}

pub(crate) struct Assembled {
    pub(crate) request: ProviderRequest,
    /// The context entry behind each request item.
    pub(crate) slots: Vec<Option<usize>>,
    /// Items before the first context entry or conversation message.
    pub(crate) leading: usize,
    /// The request item of each history message.
    pub(crate) indices: Vec<usize>,
}

pub(crate) struct AssemblyBase<'a> {
    pub(crate) prefix: &'a str,
    pub(crate) previous: Option<&'a CompactionCheckpoint>,
    pub(crate) pinned_user: Option<&'a ConversationItem>,
    pub(crate) tool: Option<&'a kraai_provider_core::ScriptToolDefinition>,
    pub(crate) options: &'a kraai_types::ModelOptionValues,
}

/// `entries` must be in request order: unanchored ones first, then by anchor position.
pub(crate) fn assemble(
    base: &AssemblyBase<'_>,
    entries: &[ContextEntry],
    history: &[HistoryMessage],
    dropped: &[DroppedRead],
) -> Assembled {
    let mut messages: Vec<RequestItem> = vec![
        ConversationItem::System {
            text: base.prefix.to_string(),
        }
        .into(),
    ];
    messages.extend(base.pinned_user.cloned().map(Into::into));
    if let Some(checkpoint) = base.previous {
        messages.extend(checkpoint.replacement.iter().cloned().map(Into::into));
    }
    let leading = messages.len();
    let mut slots = vec![None; leading];
    let retained: HashSet<_> = history.iter().map(|message| &message.id).collect();
    let mut anchored: HashMap<_, Vec<_>> = HashMap::new();
    let rendered = crate::context_state::render_entries(entries);
    for (index, (entry, text)) in entries.iter().zip(rendered).enumerate() {
        let Some(text) = text else {
            continue;
        };
        match entry
            .anchor
            .as_ref()
            .filter(|anchor| retained.contains(anchor))
        {
            Some(anchor) => anchored
                .entry(anchor.clone())
                .or_default()
                .push((index, text)),
            None => {
                messages.push(ConversationItem::FileContext { text }.into());
                slots.push(Some(index));
            }
        }
    }
    messages.reserve(history.len());
    let mut indices = Vec::with_capacity(history.len());
    let dropped = crate::rereads::drops::by_message(dropped);
    for message in history {
        indices.push(messages.len());
        messages.push(crate::rereads::request_item(message, &retained, &dropped));
        slots.push(None);
        for (index, text) in anchored.remove(&message.id).into_iter().flatten() {
            messages.push(ConversationItem::FileContext { text }.into());
            slots.push(Some(index));
        }
    }
    let mut request = ProviderRequest {
        messages,
        script_tool: base.tool.cloned(),
        options: base.options.clone(),
        measured: None,
    };
    limit_request_images(&mut request);
    Assembled {
        request,
        slots,
        leading,
        indices,
    }
}

impl ContextCompaction {
    pub fn with_image_resolver(
        mut self,
        resolver: Arc<dyn kraai_provider_core::ImageResolver>,
    ) -> Self {
        self.image_resolver = Some(resolver);
        self
    }

    pub(crate) fn with_prompt_cache_key(mut self, key: String) -> Self {
        self.prompt_cache_key = key;
        self
    }

    /// Whether more than the reply that would stay verbatim happened since the last compaction.
    pub(crate) fn is_worthwhile(&self) -> bool {
        self.history
            .iter()
            .filter(|message| matches!(message.content, ConversationItem::Assistant { .. }))
            .nth(1)
            .is_some()
    }

    pub fn observe_usage(
        mut self,
        barrier: Arc<tokio::sync::RwLock<()>>,
        observer: Arc<dyn Fn(RequestUsage) + Send + Sync>,
    ) -> Self {
        self.on_usage = Some(observer);
        self.usage_barrier = Some(barrier);
        self
    }

    pub(crate) fn covered_through(&self) -> Option<&MessageId> {
        self.tail_start
            .checked_sub(1)
            .and_then(|index| self.history.get(index))
            .map(|message| &message.id)
    }

    fn measured_until(&self, end: usize) -> Option<usize> {
        end.checked_sub(1)
            .and_then(|index| self.measured_through.get(index))
            .copied()
            .flatten()
    }

    /// `original` must be the request this compaction was prepared with.
    pub async fn run(
        &self,
        original: &ProviderRequest,
        providers: &ProviderManager,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> Result<CompactionOutcome> {
        if self.covered_through().is_none() {
            return Err(eyre!("Missing compaction boundary"));
        }
        let mut native = providers.supports_native_compaction(provider_id, model_id)?;
        let model = match providers.get_provider(provider_id) {
            Some(provider) => provider.get_model(model_id).await,
            None => None,
        };
        let mut limit = model
            .as_ref()
            .and_then(kraai_provider_core::Model::compaction_point);
        let mut requests = Vec::new();
        let mut previous_boundary = self.previous_boundary.clone();
        let mut rebuilt: Option<(ProviderRequest, Vec<usize>)> = None;
        let mut start = 0;
        let mut end = self.tail_start;
        let mut removed = 0;
        let mut estimates = None;
        loop {
            let (source, indices) = rebuilt
                .as_ref()
                .map_or((original, &self.message_indices), |(request, indices)| {
                    (request, indices)
                });
            let items = indices
                .get(end - start)
                .copied()
                .unwrap_or(source.messages.len());
            let measured = if items == source.messages.len() {
                source.measured
            } else {
                self.measured_until(end)
                    .filter(|_| start == 0)
                    .map(|tokens| MeasuredInput { items, tokens })
            };
            let request = ProviderRequest {
                messages: source.messages.get(..items).unwrap_or_default().to_vec(),
                script_tool: source.script_tool.clone(),
                options: source.options.clone(),
                measured,
            };
            let summary = match self
                .summarize(
                    &request,
                    providers,
                    provider_id,
                    model_id,
                    native,
                    &mut requests,
                )
                .await
            {
                Ok(summary) => summary,
                Err(error)
                    if native && kraai_provider_core::is_native_compaction_unsupported(&error) =>
                {
                    tracing::warn!(
                        error = %error,
                        "Native compaction is unavailable for this model; summarizing instead"
                    );
                    providers.disable_native_compaction(provider_id, model_id);
                    native = false;
                    continue;
                }
                Err(error) if !native && kraai_provider_core::is_context_overflow_error(&error) => {
                    let mut size = |end: usize| {
                        self.measured_until(end)
                            .map(|tokens| tokens.saturating_sub(removed))
                            .or_else(|| {
                                let items = *indices.get(end - start)?;
                                let prefixes = estimates.get_or_insert_with(|| {
                                    crate::context_plan::token_prefixes(
                                        source.messages.iter().map(RequestItem::estimated_tokens),
                                    )
                                });
                                prefixes.get(items).copied()
                            })
                    };
                    if end < self.tail_start
                        && let Some(tokens) = size(end)
                    {
                        limit = limit.map(|limit| limit.min(tokens / 2));
                    }
                    let cut = limit.and_then(|limit| {
                        (start + 1..end).rev().find(|cut| {
                            self.history.get(*cut).is_some_and(|message| {
                                matches!(message.content, ConversationItem::Assistant { .. })
                            }) && size(*cut).is_some_and(|tokens| tokens <= limit)
                        })
                    });
                    let Some(cut) = cut else {
                        return Err(error.wrap_err(
                            "No earlier turn splits the compaction input to fit the context window",
                        ));
                    };
                    tracing::warn!(
                        "Compaction input exceeded the context window; compacting the older part first"
                    );
                    end = cut;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut replacement =
                retained_users(&request.messages, if native { 64_000 } else { 20_000 });
            replacement.push(summary);
            let last = end == self.tail_start;
            let covered = end
                .checked_sub(1)
                .and_then(|index| self.history.get(index))
                .ok_or_else(|| eyre!("Missing compaction boundary"))?;
            let mut checkpoint = CompactionCheckpoint {
                covered_through: covered.id.clone(),
                superseded_usage: self
                    .history
                    .get(end..)
                    .unwrap_or_default()
                    .iter()
                    .map(|message| message.id.clone())
                    .collect(),
                context_tokens: None,
                max_context: model.as_ref().and_then(|model| model.max_context),
                previous_boundary: previous_boundary.clone(),
                replacement,
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                prompt_version: 1,
                usage: requests.last().and_then(|request| request.usage.clone()),
            };
            let kept_until = if last {
                self.history.len()
            } else {
                self.tail_start
            };
            let kept = self.history.get(end..kept_until).unwrap_or_default();
            let assembled = assemble(
                &AssemblyBase {
                    prefix: &self.prefix,
                    previous: Some(&checkpoint),
                    pinned_user: None,
                    tool: original.script_tool.as_ref(),
                    options: &original.options,
                },
                &self.entries,
                kept,
                &self.dropped,
            );
            checkpoint.context_tokens = last.then(|| answered_tokens(&assembled, kept));
            if let Some(barrier) = &self.usage_barrier {
                self.store
                    .save_with_barrier(&self.session_id, &checkpoint, barrier.clone())
                    .await?;
            } else {
                self.store.save(&self.session_id, &checkpoint).await?;
            }
            if last {
                return Ok(CompactionOutcome {
                    request: assembled.request,
                    requests,
                    saved: self.save_entries().await,
                });
            }
            removed = self.measured_until(end).unwrap_or_default().saturating_sub(
                checkpoint
                    .replacement
                    .iter()
                    .map(ConversationItem::estimated_tokens)
                    .sum(),
            );
            previous_boundary = Some(checkpoint.covered_through);
            rebuilt = Some((assembled.request, assembled.indices));
            estimates = None;
            start = end;
            end = self.tail_start;
        }
    }

    async fn save_entries(&self) -> Option<SavedContext> {
        let latest = self.history.last()?.id.clone();
        match self
            .context_store
            .save_compacted(&self.session_id, self.generation, self.entries.clone())
            .await
        {
            Ok(Some(generation)) => Some(SavedContext { generation, latest }),
            Ok(None) => {
                tracing::warn!(session_id = %self.session_id,
                    "File context changed during compaction; keeping the newer context");
                None
            }
            Err(error) => {
                tracing::warn!(session_id = %self.session_id, %error,
                    "Failed to drop outdated context after compaction");
                None
            }
        }
    }
}

/// The estimated size of the request before the user messages no reply has answered.
fn answered_tokens(assembled: &Assembled, kept: &[HistoryMessage]) -> usize {
    let replied = kept
        .iter()
        .rposition(|message| {
            matches!(message.content, ConversationItem::Assistant { .. })
                && matches!(message.status, MessageStatus::Complete)
        })
        .unwrap_or_default();
    let answered = kept
        .iter()
        .enumerate()
        .skip(replied)
        .find(|(_, message)| message.is_user())
        .map(|(index, _)| index)
        .and_then(|index| assembled.indices.get(index))
        .copied()
        .unwrap_or(assembled.request.messages.len());
    assembled
        .request
        .messages
        .iter()
        .take(answered)
        .map(RequestItem::estimated_tokens)
        .fold(0, usize::saturating_add)
}

fn retained_users(
    messages: &[impl std::borrow::Borrow<ConversationItem>],
    token_budget: usize,
) -> Vec<ConversationItem> {
    let mut remaining = token_budget.saturating_mul(kraai_types::BYTES_PER_TOKEN);
    let mut retained = Vec::new();
    for item in messages.iter().rev() {
        let ConversationItem::User { content } = item.borrow() else {
            continue;
        };
        if remaining == 0 {
            break;
        }
        let content = content.without_images();
        let text = content.display_text();
        let mut end = text.len().min(remaining);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 && !text.is_empty() {
            break;
        }
        retained.push(ConversationItem::User {
            content: text.get(..end).unwrap_or_default().into(),
        });
        remaining = remaining.saturating_sub(end);
    }
    retained.reverse();
    retained
}

pub(crate) fn limit_request_images(request: &mut ProviderRequest) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    for message in request.messages.iter_mut().rev() {
        let Some(content) = image_content(message) else {
            continue;
        };
        let omitted: Vec<_> = content
            .parts()
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, part)| {
                let ContentPart::Image { image } = part else {
                    return None;
                };
                if count < kraai_execution_types::image::MAX_REQUEST_IMAGES
                    && bytes.saturating_add(image.byte_length)
                        <= kraai_execution_types::image::MAX_REQUEST_IMAGE_BYTES
                {
                    count += 1;
                    bytes += image.byte_length;
                    return None;
                }
                Some((index, ContentPart::omitted_image(image)))
            })
            .collect();
        if omitted.is_empty() {
            continue;
        }
        let mut item = ConversationItem::clone(message);
        if let ConversationItem::User { content }
        | ConversationItem::ScriptResult {
            output: content, ..
        } = &mut item
        {
            for (index, part) in omitted {
                if let Some(shown) = content.0.get_mut(index) {
                    *shown = part;
                }
            }
        }
        *message = item.into();
    }
}

fn image_content(item: &ConversationItem) -> Option<&MessageContent> {
    match item {
        ConversationItem::User { content } => Some(content),
        ConversationItem::ScriptResult { output, .. } => Some(output),
        ConversationItem::FileContext { .. }
        | ConversationItem::Compaction { .. }
        | ConversationItem::System { .. }
        | ConversationItem::Assistant { .. } => None,
    }
}
