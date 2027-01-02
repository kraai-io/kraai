use crate::AuxiliaryUsageRecorder;
use color_eyre::eyre::eyre;
use futures::StreamExt;
use kraai_provider_core::{ProviderError, ProviderRequestContext, ProviderStreamEvent};
use kraai_types::{AssistantItem, AssistantPhase};

use super::*;

const SUMMARY_PROMPT: &str = "Summarize this conversation. The summary will replace it, and you will continue the task from it. Include:
- the user's goal and any constraints or preferences they stated
- what is done, and the decisions made with their reasons
- what remains, starting with the next step
- exact details needed to continue, such as file paths, commands, identifiers, and error messages
- what any image that still matters showed, with its attachment ID; `kraai-view-image --attachment <id>` shows it again

Opened files and instruction sections stay in context, so leave their contents out. Do not call tools.";
const SUMMARY_PREFIX: &str =
    "Summary of the earlier conversation, which was removed to free context:\n\n";

impl ContextCompaction {
    pub(super) async fn summarize(
        &self,
        original: &ProviderRequest,
        providers: &ProviderManager,
        provider_id: &ProviderId,
        model_id: &ModelId,
        native: bool,
        requests: &mut Vec<RequestUsage>,
    ) -> Result<ConversationItem> {
        // Matching the pending request lets the provider reuse its prompt cache.
        let mut request = original.clone();
        if !native {
            request.messages.push(
                ConversationItem::User {
                    content: SUMMARY_PROMPT.into(),
                }
                .into(),
            );
        }
        let mut retries = 0;
        loop {
            let observer = AuxiliaryUsageRecorder {
                store: self.usage_store.clone(),
                session_id: self.session_id.clone(),
                on_usage: self.on_usage.clone(),
                barrier: self.usage_barrier.clone(),
            }
            .start(providers, provider_id, model_id, "compaction")
            .await?;
            requests.push(observer.snapshot().await);
            let mut context = ProviderRequestContext::with_retry_observer_and_prompt_cache_key(
                observer.clone(),
                self.prompt_cache_key.clone(),
            );
            if let Some(resolver) = &self.image_resolver {
                context = context.with_image_resolver(resolver.clone());
            }
            let result = async {
                let mut stream = if native {
                    providers
                        .compact_stream(provider_id, model_id, request.clone(), context)
                        .await?
                } else {
                    providers
                        .generate_reply_stream(
                            provider_id.clone(),
                            model_id,
                            request.clone(),
                            context,
                        )
                        .await?
                };
                let mut text = String::new();
                let mut compactions = Vec::new();
                while let Some(event) = stream.next().await {
                    match event? {
                        ProviderStreamEvent::Compaction { payload } => compactions.push(payload),
                        ProviderStreamEvent::TextDelta {
                            phase: AssistantPhase::FinalAnswer,
                            delta,
                            ..
                        } => text.push_str(&delta),
                        ProviderStreamEvent::Usage(usage) => observer.save_usage(usage).await?,
                        ProviderStreamEvent::ScriptCall(_) if native => {
                            return Err(ProviderError::NativeCompactionUnsupported(
                                "the compaction request was answered with a tool call".into(),
                            )
                            .into());
                        }
                        ProviderStreamEvent::ScriptCall(_) => {
                            return Err(UnexpectedToolCall.into());
                        }
                        ProviderStreamEvent::Finished {
                            stop_reason: kraai_provider_core::StopReason::MaxOutputTokens,
                        } => {
                            return Err(ProviderError::ContextWindowExceeded(
                                "Compaction stopped at the output token limit".into(),
                            )
                            .into());
                        }
                        ProviderStreamEvent::Reasoning { .. }
                        | ProviderStreamEvent::ReasoningDelta { .. }
                        | ProviderStreamEvent::ReasoningDropped(_)
                        | ProviderStreamEvent::TextDelta { .. }
                        | ProviderStreamEvent::Finished { .. } => {}
                    }
                }
                if native {
                    if compactions.is_empty() {
                        return Err(ProviderError::NativeCompactionUnsupported(
                            "the response contained no compaction item".into(),
                        )
                        .into());
                    }
                    if compactions.len() != 1 {
                        return Err(eyre!(
                            "Native compaction expected exactly one compaction item, received {}",
                            compactions.len()
                        ));
                    }
                    Ok(ConversationItem::Compaction {
                        provider_id: provider_id.clone(),
                        provider_type: providers.provider_type(provider_id)?.to_owned(),
                        payload: compactions
                            .pop()
                            .ok_or_else(|| eyre!("Missing compaction item"))?,
                    })
                } else {
                    if text.trim().is_empty() {
                        return Err(eyre!("Compaction returned an empty summary"));
                    }
                    Ok(ConversationItem::Assistant {
                        items: vec![AssistantItem::Text {
                            phase: AssistantPhase::FinalAnswer,
                            text: format!("{SUMMARY_PREFIX}{text}"),
                        }],
                    })
                }
            }
            .await;
            if let Some(request) = requests.last_mut() {
                *request = observer.snapshot().await;
            }
            match result {
                Ok(summary) => return Ok(summary),
                Err(error)
                    if request.script_tool.is_some()
                        && error.downcast_ref::<UnexpectedToolCall>().is_some() =>
                {
                    tracing::warn!("Compaction called a tool; retrying without the tool");
                    request.script_tool = None;
                    retries = 0;
                }
                Err(error)
                    if matches!(
                        error.downcast_ref::<ProviderError>(),
                        Some(ProviderError::StreamInterrupted(_))
                    ) && retries < 2 =>
                {
                    retries += 1;
                    tracing::warn!(retry = retries, error = %error, "Retrying interrupted compaction stream");
                    tokio::time::sleep(std::time::Duration::from_secs(retries)).await;
                }
                Err(error) => return Err(error.wrap_err("Context compaction failed")),
            }
        }
    }
}

#[derive(Debug)]
struct UnexpectedToolCall;

impl std::fmt::Display for UnexpectedToolCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compaction returned an unexpected tool call")
    }
}

impl std::error::Error for UnexpectedToolCall {}
