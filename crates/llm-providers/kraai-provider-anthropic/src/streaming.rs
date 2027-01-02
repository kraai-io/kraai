use std::collections::{BTreeMap, VecDeque};

use color_eyre::eyre::{Result, ensure, eyre};
use futures::stream::BoxStream;
use kraai_provider_core::{
    ProviderError, ProviderStreamEvent, SseEvent, StopReason, StreamStatus, adapt_provider_stream,
    script_call,
};
use kraai_types::{AssistantPhase, TokenUsage};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::request::ThinkingDrops;

const INTERRUPTED: &str = "Anthropic message stream ended before message_stop";
const MAX_TOOL_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct StreamEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    message: Option<Value>,
    #[serde(default)]
    content_block: Option<Map<String, Value>>,
    #[serde(default)]
    delta: Option<Map<String, Value>>,
    #[serde(default)]
    usage: Option<Map<String, Value>>,
    #[serde(default)]
    error: Option<Value>,
}

enum Block {
    Text {
        item_id: String,
    },
    Thinking {
        item_id: String,
        payload: Map<String, Value>,
        thinking: String,
        signature: Option<String>,
    },
    Opaque(Map<String, Value>),
    ToolUse {
        id: String,
        name: String,
        arguments: String,
    },
    Ignored,
}

pub(crate) fn adapt_messages_stream(
    source: BoxStream<'static, Result<SseEvent>>,
    tool_name: Option<String>,
    compact: bool,
    drops: ThinkingDrops,
) -> BoxStream<'static, Result<ProviderStreamEvent>> {
    let mut message = Message {
        compact,
        tool_name,
        drops,
        ..Message::default()
    };
    adapt_provider_stream(source, INTERRUPTED, move |event, pending| match event {
        Some(SseEvent::Data(payload)) => message.ingest(serde_json::from_str(&payload)?, pending),
        Some(SseEvent::Done) => Err(ProviderError::StreamInterrupted(INTERRUPTED.into()).into()),
        None => Ok(StreamStatus::Continue),
    })
}

#[derive(Default)]
struct Message {
    compact: bool,
    tool_name: Option<String>,
    drops: ThinkingDrops,
    dropped: Vec<u64>,
    id: String,
    blocks: BTreeMap<usize, Block>,
    calls: Vec<(String, String, String)>,
    usage: Map<String, Value>,
    stop_reason: Option<String>,
    stop_details: Option<Value>,
}

impl Message {
    fn ingest(
        &mut self,
        event: StreamEvent,
        pending: &mut VecDeque<ProviderStreamEvent>,
    ) -> Result<StreamStatus> {
        match event.kind.as_str() {
            "message_start" => {
                let message = event
                    .message
                    .ok_or_else(|| eyre!("Anthropic message_start omitted the message"))?;
                self.id = message
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("message")
                    .to_string();
                self.merge_usage(message.get("usage").and_then(Value::as_object));
                self.dropped = self.drops.record(message.get("input_transformations"));
            }
            "content_block_start" => {
                let index = event
                    .index
                    .ok_or_else(|| eyre!("Anthropic content block omitted its index"))?;
                let block = event
                    .content_block
                    .ok_or_else(|| eyre!("Anthropic content_block_start omitted the block"))?;
                self.start_block(index, block, pending)?;
            }
            "content_block_delta" => {
                let index = event
                    .index
                    .ok_or_else(|| eyre!("Anthropic content block omitted its index"))?;
                let delta = event
                    .delta
                    .ok_or_else(|| eyre!("Anthropic content_block_delta omitted the delta"))?;
                self.apply_delta(index, &delta, pending)?;
            }
            "content_block_stop" => {
                let index = event
                    .index
                    .ok_or_else(|| eyre!("Anthropic content block omitted its index"))?;
                self.stop_block(index, pending)?;
            }
            "message_delta" => {
                if let Some(delta) = event.delta {
                    if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
                        self.stop_reason = Some(reason.to_string());
                    }
                    if let Some(details) =
                        delta.get("stop_details").filter(|value| !value.is_null())
                    {
                        self.stop_details = Some(details.clone());
                    }
                }
                self.merge_usage(event.usage.as_ref());
            }
            "message_stop" => return self.finish(pending),
            "error" => {
                return Err(stream_error(event.error.as_ref().unwrap_or(&Value::Null)).into());
            }
            _ => {}
        }
        Ok(StreamStatus::Continue)
    }

    fn start_block(
        &mut self,
        index: usize,
        block: Map<String, Value>,
        pending: &mut VecDeque<ProviderStreamEvent>,
    ) -> Result<()> {
        let kind = block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if self.compact && kind != "compaction" {
            return Err(ProviderError::NativeCompactionUnsupported(format!(
                "the compaction request was answered with a {kind} block"
            ))
            .into());
        }
        let item_id = format!("{}:{index}", self.id);
        let block = match kind {
            "text" => {
                if let Some(text) = block
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    pending.push_back(ProviderStreamEvent::TextDelta {
                        item_id: item_id.clone(),
                        phase: AssistantPhase::FinalAnswer,
                        delta: text.to_string(),
                    });
                }
                Block::Text { item_id }
            }
            "thinking" => {
                let thinking = block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if !thinking.is_empty() {
                    pending.push_back(ProviderStreamEvent::ReasoningDelta {
                        item_id: item_id.clone(),
                        delta: thinking.clone(),
                    });
                }
                Block::Thinking {
                    item_id,
                    signature: block
                        .get("signature")
                        .and_then(Value::as_str)
                        .filter(|signature| !signature.is_empty())
                        .map(ToString::to_string),
                    payload: block,
                    thinking,
                }
            }
            "redacted_thinking" | "compaction" => Block::Opaque(block),
            "tool_use" => Block::ToolUse {
                id: string_field(&block, "id")?,
                name: string_field(&block, "name")?,
                arguments: String::new(),
            },
            _ => Block::Ignored,
        };
        ensure!(
            self.blocks.insert(index, block).is_none(),
            "Anthropic reused content block index {index}"
        );
        Ok(())
    }

    fn apply_delta(
        &mut self,
        index: usize,
        delta: &Map<String, Value>,
        pending: &mut VecDeque<ProviderStreamEvent>,
    ) -> Result<()> {
        let block = self
            .blocks
            .get_mut(&index)
            .ok_or_else(|| eyre!("Anthropic sent a delta for unknown block {index}"))?;
        let field = |name| delta.get(name).and_then(Value::as_str);
        match (block, field("type").unwrap_or_default()) {
            (Block::Text { item_id }, "text_delta") => {
                if let Some(text) = field("text").filter(|text| !text.is_empty()) {
                    pending.push_back(ProviderStreamEvent::TextDelta {
                        item_id: item_id.clone(),
                        phase: AssistantPhase::FinalAnswer,
                        delta: text.to_string(),
                    });
                }
            }
            (
                Block::Thinking {
                    item_id, thinking, ..
                },
                "thinking_delta",
            ) => {
                if let Some(text) = field("thinking").filter(|text| !text.is_empty()) {
                    thinking.push_str(text);
                    pending.push_back(ProviderStreamEvent::ReasoningDelta {
                        item_id: item_id.clone(),
                        delta: text.to_string(),
                    });
                }
            }
            (Block::Thinking { signature, .. }, "signature_delta") => {
                if let Some(text) = field("signature") {
                    signature.get_or_insert_default().push_str(text);
                }
            }
            (Block::ToolUse { arguments, .. }, "input_json_delta") => {
                let fragment = field("partial_json").unwrap_or_default();
                ensure!(
                    arguments.len().saturating_add(fragment.len()) <= MAX_TOOL_BYTES,
                    "Tool call exceeds size limit"
                );
                arguments.push_str(fragment);
            }
            _ => {}
        }
        Ok(())
    }

    fn stop_block(
        &mut self,
        index: usize,
        pending: &mut VecDeque<ProviderStreamEvent>,
    ) -> Result<()> {
        let block = self
            .blocks
            .get_mut(&index)
            .ok_or_else(|| eyre!("Anthropic stopped unknown block {index}"))?;
        match std::mem::replace(block, Block::Ignored) {
            Block::Thinking {
                mut payload,
                thinking,
                signature,
                ..
            } => {
                payload.insert("thinking".into(), Value::String(thinking));
                match signature {
                    Some(signature) => {
                        payload.insert("signature".into(), Value::String(signature));
                    }
                    None => {
                        payload.remove("signature");
                    }
                }
                pending.push_back(ProviderStreamEvent::Reasoning {
                    payload: Value::Object(payload),
                });
            }
            Block::Opaque(payload)
                if payload.get("type").and_then(Value::as_str) == Some("compaction") =>
            {
                pending.push_back(ProviderStreamEvent::Compaction {
                    payload: Value::Object(payload),
                });
            }
            Block::Opaque(payload) => pending.push_back(ProviderStreamEvent::Reasoning {
                payload: Value::Object(payload),
            }),
            Block::ToolUse {
                id,
                name,
                arguments,
            } => self.calls.push((id, name, arguments)),
            Block::Text { .. } | Block::Ignored => {}
        }
        Ok(())
    }

    fn merge_usage(&mut self, usage: Option<&Map<String, Value>>) {
        if let Some(usage) = usage {
            self.usage.extend(
                usage
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(name, value)| (name.clone(), value.clone())),
            );
        }
    }

    fn finish(&mut self, pending: &mut VecDeque<ProviderStreamEvent>) -> Result<StreamStatus> {
        let reason = self
            .stop_reason
            .take()
            .ok_or_else(|| eyre!("Anthropic message ended without a stop reason"))?;
        let stop_reason = match reason.as_str() {
            "tool_use" => StopReason::ToolCall,
            "end_turn" | "stop_sequence" | "compaction" if !self.calls.is_empty() => {
                StopReason::ToolCall
            }
            "end_turn" | "stop_sequence" | "compaction" => StopReason::EndTurn,
            "max_tokens" | "model_context_window_exceeded" => StopReason::MaxOutputTokens,
            "refusal" => return Err(refusal(self.stop_details.as_ref())),
            reason => {
                return Err(eyre!(
                    "Anthropic response did not complete successfully: {reason}"
                ));
            }
        };
        let truncated = stop_reason == StopReason::MaxOutputTokens;
        for (id, name, arguments) in std::mem::take(&mut self.calls) {
            let call = script_call(id, name, arguments, self.tool_name.as_deref(), truncated)?;
            pending.push_back(ProviderStreamEvent::ScriptCall(call));
        }
        if !self.dropped.is_empty() {
            pending.push_back(ProviderStreamEvent::ReasoningDropped(std::mem::take(
                &mut self.dropped,
            )));
        }
        if let Some(usage) = normalize_usage(&self.usage) {
            pending.push_back(ProviderStreamEvent::Usage(usage));
        }
        pending.push_back(ProviderStreamEvent::Finished { stop_reason });
        Ok(StreamStatus::Complete)
    }
}

fn string_field(block: &Map<String, Value>, name: &str) -> Result<String> {
    block
        .get(name)
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| eyre!("Anthropic tool_use block omitted {name}"))
}

fn refusal(details: Option<&Value>) -> color_eyre::Report {
    let field = |name| {
        details
            .and_then(|details| details.get(name))
            .and_then(Value::as_str)
    };
    let category =
        field("category").map_or_else(String::new, |category| format!(" (category: {category})"));
    let explanation = field("explanation").map_or_else(String::new, |text| format!(": {text}"));
    eyre!("Anthropic refused the request{category}{explanation}")
}

pub(crate) fn stream_error(error: &Value) -> ProviderError {
    let field = |name| error.get(name).and_then(Value::as_str);
    let message = field("message").unwrap_or_default();
    let code = match field("type") {
        Some("invalid_request_error") if is_context_overflow(message) => {
            Some("context_length_exceeded")
        }
        Some("rate_limit_error") => Some("rate_limit_exceeded"),
        Some("overloaded_error") => Some("overloaded_error"),
        Some("api_error" | "timeout_error") => Some("server_error"),
        _ => None,
    };
    let detail = match (field("type"), message) {
        (Some(kind), "") => kind.to_string(),
        (Some(kind), message) => format!("{kind}: {message}"),
        (None, "") => error.to_string(),
        (None, message) => message.to_string(),
    };
    ProviderError::from_stream_error(
        code,
        kraai_provider_core::embedded_retry_after(error),
        format!("Anthropic message stream failed: {detail}"),
    )
}

pub(crate) fn is_context_overflow(message: &str) -> bool {
    message.starts_with("prompt is too long")
}

pub fn usage_from_json(usage: &Value) -> Option<TokenUsage> {
    normalize_usage(usage.as_object()?)
}

fn normalize_usage(usage: &Map<String, Value>) -> Option<TokenUsage> {
    count_usage(usage).or_else(|| {
        let iterations = usage.get("iterations")?.as_array()?;
        iterations
            .iter()
            .filter_map(|iteration| count_usage(iteration.as_object()?))
            .reduce(|total, usage| TokenUsage {
                total_tokens: total.total_tokens.saturating_add(usage.total_tokens),
                input_tokens: total.input_tokens.saturating_add(usage.input_tokens),
                output_tokens: total.output_tokens.saturating_add(usage.output_tokens),
                cache_read_tokens: total
                    .cache_read_tokens
                    .saturating_add(usage.cache_read_tokens),
                cache_write_tokens: total
                    .cache_write_tokens
                    .saturating_add(usage.cache_write_tokens),
                cache_lifetime_secs: usage.cache_lifetime_secs.or(total.cache_lifetime_secs),
                ..TokenUsage::default()
            })
    })
}

fn count_usage(usage: &Map<String, Value>) -> Option<TokenUsage> {
    let count = |name: &str| {
        usage
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or_default()
    };
    let input_tokens = count("input_tokens");
    let cache_read_tokens = count("cache_read_input_tokens");
    let cache_write_tokens = count("cache_creation_input_tokens");
    let output_tokens = count("output_tokens");
    let total_tokens = [cache_read_tokens, cache_write_tokens, output_tokens]
        .into_iter()
        .fold(input_tokens, usize::saturating_add);
    (total_tokens > 0).then_some(TokenUsage {
        total_tokens,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        cache_lifetime_secs: cache_lifetime_secs(usage),
        ..TokenUsage::default()
    })
}

/// The longest lifetime among the cache entries the request wrote.
fn cache_lifetime_secs(usage: &Map<String, Value>) -> Option<u32> {
    let written = usage.get("cache_creation")?;
    [
        ("ephemeral_1h_input_tokens", 3600),
        ("ephemeral_5m_input_tokens", 300),
    ]
    .into_iter()
    .find(|(name, _)| {
        written
            .get(name)
            .and_then(Value::as_u64)
            .is_some_and(|tokens| tokens > 0)
    })
    .map(|(_, seconds)| seconds)
}

#[cfg(test)]
mod tests;
