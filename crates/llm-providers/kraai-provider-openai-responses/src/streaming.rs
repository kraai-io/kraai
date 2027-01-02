use std::collections::{HashMap, VecDeque};

use color_eyre::eyre::{Result, ensure, eyre};
use futures::stream::BoxStream;
use kraai_provider_core::{
    ProviderError, ProviderStreamEvent, SseEvent, StopReason, StreamStatus, adapt_provider_stream,
    embedded_retry_after,
};
use kraai_types::{AssistantPhase, ScriptCall, ToolCallId};

use crate::wire::{ResponsesCompletedResponse, ResponsesStreamEvent, ResponsesUsage};

pub(crate) fn adapt_responses_stream(
    source: BoxStream<'static, Result<SseEvent>>,
) -> BoxStream<'static, Result<ProviderStreamEvent>> {
    let mut completion = Completion::default();
    adapt_provider_stream(
        source,
        "OpenAI response stream ended before response.completed",
        move |event, pending| {
            let Some(event) = event else {
                return Ok(StreamStatus::Continue);
            };
            let SseEvent::Data(payload) = event else {
                return Err(ProviderError::StreamInterrupted(
                    "OpenAI response stream ended before response.completed".into(),
                )
                .into());
            };
            let event: ResponsesStreamEvent = serde_json::from_str(&payload)?;
            if event.kind == "error" {
                let event: serde_json::Value = serde_json::from_str(&payload)?;
                let error = event
                    .get("error")
                    .filter(|error| error.is_object())
                    .unwrap_or(&event);
                return Err(stream_error(error, &payload).into());
            }
            completion.ingest(event, pending)
        },
    )
}

fn stream_error(error: &serde_json::Value, fallback: &str) -> ProviderError {
    let field = |key| error.get(key).and_then(serde_json::Value::as_str);
    let code = field("code");
    let detail = match (code, field("message")) {
        (Some(code), Some(message)) => format!("{code}: {message}"),
        (None, Some(message)) => message.to_string(),
        (Some(code), None) => code.to_string(),
        (None, None) => fallback.to_string(),
    };
    ProviderError::from_stream_error(
        code,
        embedded_retry_after(error),
        format!("OpenAI response stream failed: {detail}"),
    )
}

#[derive(Default)]
struct Completion {
    phases: HashMap<String, AssistantPhase>,
    called_tool: bool,
}

impl Completion {
    fn ingest(
        &mut self,
        event: ResponsesStreamEvent,
        pending: &mut VecDeque<ProviderStreamEvent>,
    ) -> Result<StreamStatus> {
        match event.kind.as_str() {
            "response.output_item.added" => {
                if let Some(item) = event.item
                    && item.kind == "message"
                    && let Some(item_id) = item.id
                {
                    self.phases
                        .insert(item_id, parse_phase(item.phase.as_deref()));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = event.delta.filter(|delta| !delta.is_empty()) {
                    let item_id = event
                        .item_id
                        .ok_or_else(|| eyre!("OpenAI reasoning delta omitted item_id"))?;
                    pending.push_back(ProviderStreamEvent::ReasoningDelta { item_id, delta });
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = event.delta {
                    let item_id = event
                        .item_id
                        .ok_or_else(|| eyre!("OpenAI output text delta omitted item_id"))?;
                    let phase = self
                        .phases
                        .get(&item_id)
                        .copied()
                        .unwrap_or(AssistantPhase::FinalAnswer);
                    pending.push_back(ProviderStreamEvent::TextDelta {
                        item_id,
                        phase,
                        delta,
                    });
                }
            }
            "response.output_item.done" => {
                if let Some(item) = event.item {
                    match item.kind.as_str() {
                        "compaction" => {
                            ensure!(
                                item.extra
                                    .get("encrypted_content")
                                    .and_then(serde_json::Value::as_str)
                                    .is_some_and(|content| !content.is_empty()),
                                "OpenAI compaction item omitted encrypted content"
                            );
                            pending.push_back(ProviderStreamEvent::Compaction {
                                payload: serde_json::to_value(item)?,
                            });
                        }
                        "reasoning"
                            if item
                                .extra
                                .get("encrypted_content")
                                .is_some_and(|value| !value.is_null()) =>
                        {
                            ensure!(
                                item.id.as_deref().is_some_and(|id| !id.is_empty())
                                    && item
                                        .extra
                                        .get("encrypted_content")
                                        .and_then(serde_json::Value::as_str)
                                        .is_some_and(|content| !content.is_empty()),
                                "OpenAI encrypted reasoning item is missing a valid id or encrypted content"
                            );
                            pending.push_back(ProviderStreamEvent::Reasoning {
                                payload: serde_json::to_value(item)?,
                            });
                        }
                        "custom_tool_call" => {
                            let call_id = item
                                .call_id
                                .ok_or_else(|| eyre!("OpenAI custom tool call omitted call_id"))?;
                            let name = item
                                .name
                                .ok_or_else(|| eyre!("OpenAI custom tool call omitted name"))?;
                            let input = item
                                .input
                                .ok_or_else(|| eyre!("OpenAI custom tool call omitted input"))?;
                            let call_id =
                                ToolCallId::try_new(call_id).map_err(|error| eyre!(error))?;
                            self.called_tool = true;
                            pending.push_back(ProviderStreamEvent::ScriptCall(ScriptCall {
                                call_id,
                                name,
                                input,
                                arguments_error: None,
                                rewrite: None,
                            }));
                        }
                        _ => {}
                    }
                }
            }
            "response.completed" => {
                let response = event.response.unwrap_or_default();
                push_dropped_reasoning(&response, pending);
                let usage = response
                    .usage
                    .and_then(normalize_usage)
                    .ok_or_else(|| eyre!("OpenAI response.completed event omitted usage"))?;
                pending.push_back(ProviderStreamEvent::Usage(usage));
                pending.push_back(ProviderStreamEvent::Finished {
                    stop_reason: if self.called_tool {
                        StopReason::ToolCall
                    } else {
                        StopReason::EndTurn
                    },
                });
                return Ok(StreamStatus::Complete);
            }
            "response.incomplete"
                if event
                    .response
                    .as_ref()
                    .and_then(|response| response.incomplete_details.as_ref())
                    .and_then(|details| details.get("reason"))
                    .and_then(serde_json::Value::as_str)
                    == Some("max_output_tokens") =>
            {
                let response = event.response.unwrap_or_default();
                push_dropped_reasoning(&response, pending);
                if let Some(usage) = response.usage.and_then(normalize_usage) {
                    pending.push_back(ProviderStreamEvent::Usage(usage));
                }
                pending.push_back(ProviderStreamEvent::Finished {
                    stop_reason: StopReason::MaxOutputTokens,
                });
                return Ok(StreamStatus::Complete);
            }
            "response.failed" | "response.incomplete" => {
                let response = event.response.unwrap_or_default();
                let fallback = response.incomplete_details.map_or_else(
                    || String::from("no failure details were provided"),
                    |details| details.to_string(),
                );
                let error = response.error.unwrap_or_default();
                return Err(stream_error(&error, &fallback).into());
            }
            _ => {}
        }
        Ok(StreamStatus::Continue)
    }
}

fn push_dropped_reasoning(
    response: &ResponsesCompletedResponse,
    pending: &mut VecDeque<ProviderStreamEvent>,
) {
    let dropped: Vec<_> = response
        .input_transformations
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let field = |name| entry.get(name).and_then(serde_json::Value::as_str);
            (field("type") == Some("reasoning") && field("action") == Some("removed"))
                .then(|| field("id").map(kraai_provider_core::reasoning_id))?
        })
        .collect();
    if !dropped.is_empty() {
        pending.push_back(ProviderStreamEvent::ReasoningDropped(dropped));
    }
}

fn parse_phase(phase: Option<&str>) -> AssistantPhase {
    match phase {
        Some("commentary") => AssistantPhase::Commentary,
        _ => AssistantPhase::FinalAnswer,
    }
}

pub fn usage_from_json(usage: &serde_json::Value) -> Option<kraai_types::TokenUsage> {
    serde_json::from_value::<ResponsesUsage>(usage.clone())
        .ok()
        .and_then(normalize_usage)
}

fn normalize_usage(usage: ResponsesUsage) -> Option<kraai_types::TokenUsage> {
    let cache_read_tokens = usage
        .input_tokens_details
        .and_then(|details| details.cached_tokens)
        .unwrap_or_default();
    let reasoning_tokens = usage
        .output_tokens_details
        .and_then(|details| details.reasoning_tokens)
        .unwrap_or_default();
    let input_tokens = usage.input_tokens.saturating_sub(cache_read_tokens);
    let output_tokens = usage.output_tokens.saturating_sub(reasoning_tokens);
    let total_tokens = usage.input_tokens.saturating_add(usage.output_tokens);

    if total_tokens == 0
        && input_tokens == 0
        && output_tokens == 0
        && reasoning_tokens == 0
        && cache_read_tokens == 0
    {
        return None;
    }

    Some(kraai_types::TokenUsage {
        total_tokens,
        input_tokens,
        output_tokens,
        reasoning_tokens,
        cache_read_tokens,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests;
