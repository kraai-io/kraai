use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use color_eyre::eyre::{Result, eyre};
use kraai_persistence::{CompactionCheckpoint, RequestUsageStore, SqliteCompactionStore};
use kraai_provider_core::{MeasuredInput, ProviderManager, ProviderRequest};
use kraai_types::{
    ConversationItem, Message, MessageId, ModelId, ProviderId, RequestUsage, SessionId,
};

use crate::context_state::RefreshedContextState;

mod summary;
#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct ContextCompaction {
    pub(crate) store: SqliteCompactionStore,
    pub(crate) usage_store: Arc<dyn RequestUsageStore>,
    pub(crate) session_id: SessionId,
    pub(crate) prefix: String,
    pub(crate) context: RefreshedContextState,
    pub(crate) history: Arc<[Message]>,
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
    pub notification: String,
    pub requests: Vec<RequestUsage>,
}

pub(crate) fn assemble(
    prefix: &str,
    context: &RefreshedContextState,
    previous: Option<&CompactionCheckpoint>,
    history: &[Message],
    tool: Option<kraai_provider_core::ScriptToolDefinition>,
    options: &kraai_types::ModelOptionValues,
) -> (ProviderRequest, Vec<usize>) {
    let mut messages = vec![ConversationItem::System {
        text: prefix.to_string(),
    }];
    if let Some(checkpoint) = previous {
        messages.extend(checkpoint.replacement.clone());
    }
    let retained: HashSet<_> = history.iter().map(|message| &message.id).collect();
    let mut anchored: HashMap<_, Vec<_>> = HashMap::new();
    for instruction in &context.instructions {
        let item = ConversationItem::FileContext {
            text: instruction.text.clone(),
        };
        match instruction
            .anchor
            .as_ref()
            .filter(|anchor| retained.contains(anchor))
        {
            Some(anchor) => anchored.entry(anchor).or_default().push(item),
            None => messages.push(item),
        }
    }
    for snapshot in &context.snapshots {
        let item = ConversationItem::FileContext {
            text: snapshot.text.clone(),
        };
        if retained.contains(&snapshot.anchor) {
            anchored.entry(&snapshot.anchor).or_default().push(item);
        } else {
            messages.push(item);
        }
    }
    let mut indices = Vec::with_capacity(history.len());
    for message in history {
        indices.push(messages.len());
        messages.push(crate::rereads::model_item(&message.content, &retained));
        if let Some(files) = anchored.remove(&message.id) {
            messages.extend(files);
        }
    }
    let mut request = ProviderRequest {
        messages,
        script_tool: tool,
        options: options.clone(),
        measured: None,
    };
    limit_request_images(&mut request);
    (request, indices)
}

impl ContextCompaction {
    pub fn with_image_resolver(
        mut self,
        resolver: Arc<dyn kraai_provider_core::ImageResolver>,
    ) -> Self {
        self.image_resolver = Some(resolver);
        self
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
        let budget = match providers.get_provider(provider_id) {
            Some(provider) => provider
                .get_model(model_id)
                .await
                .and_then(|model| model.compaction_point()),
            None => None,
        };
        let mut requests = Vec::new();
        let mut previous_boundary = self.previous_boundary.clone();
        let mut rebuilt: Option<(ProviderRequest, Vec<usize>)> = None;
        let mut start = 0;
        let mut end = self.tail_start;
        let mut removed = 0;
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
                    let cut = budget.and_then(|budget| {
                        (start + 1..end).rev().find(|cut| {
                            self.measured_until(*cut)
                                .is_some_and(|tokens| tokens.saturating_sub(removed) <= budget)
                        })
                    });
                    let Some(cut) = cut else {
                        return Err(error);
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
            let checkpoint = CompactionCheckpoint {
                covered_through: covered.id.clone(),
                superseded_usage: self
                    .history
                    .get(end..)
                    .unwrap_or_default()
                    .iter()
                    .map(|message| message.id.clone())
                    .collect(),
                previous_boundary: previous_boundary.clone(),
                replacement,
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                prompt_version: 1,
                usage: requests.last().and_then(|request| request.usage.clone()),
            };
            if let Some(barrier) = &self.usage_barrier {
                self.store
                    .save_with_barrier(&checkpoint, barrier.clone())
                    .await?;
            } else {
                self.store.save(&checkpoint).await?;
            }
            let kept_until = if last {
                self.history.len()
            } else {
                self.tail_start
            };
            let (mut request, indices) = assemble(
                &self.prefix,
                &self.context,
                Some(&checkpoint),
                self.history.get(end..kept_until).unwrap_or_default(),
                original.script_tool.clone(),
                &original.options,
            );
            if last {
                crate::context_state::append_notifications(
                    &mut request,
                    &self.context.notifications,
                );
                return Ok(CompactionOutcome {
                    request,
                    notification: "Conversation context compacted.".into(),
                    requests,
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
            rebuilt = Some((request, indices));
            start = end;
            end = self.tail_start;
        }
    }
}

fn retained_users(messages: &[ConversationItem], token_budget: usize) -> Vec<ConversationItem> {
    let mut remaining = token_budget.saturating_mul(kraai_types::BYTES_PER_TOKEN);
    let mut retained = Vec::new();
    for item in messages.iter().rev() {
        let ConversationItem::User { content } = item else {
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
        let content = match message {
            ConversationItem::User { content } => content,
            ConversationItem::ScriptResult { output, .. } => output,
            ConversationItem::FileContext { .. }
            | ConversationItem::Compaction { .. }
            | ConversationItem::System { .. }
            | ConversationItem::Assistant { .. } => continue,
        };
        for part in content.0.iter_mut().rev() {
            if let kraai_types::ContentPart::Image { image } = part {
                if count < kraai_execution_types::image::MAX_REQUEST_IMAGES
                    && bytes.saturating_add(image.byte_length)
                        <= kraai_execution_types::image::MAX_REQUEST_IMAGE_BYTES
                {
                    count += 1;
                    bytes += image.byte_length;
                } else {
                    *part = kraai_types::ContentPart::omitted_image(image);
                }
            }
        }
    }
}
