use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hasher};
use std::sync::{Arc, PoisonError, RwLock};

use color_eyre::eyre::{Result, eyre};
use kraai_execution_types::image::ImageBounds;
use kraai_provider_core::{
    Model, ProviderError, ProviderRequest, ProviderRequestContext, ResolvedImages,
    ScriptToolDefinition, reasoning_id,
};
use kraai_types::ProviderId;
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};
use tracing::{error, info, warn};

use crate::messages::normalize_conversation;

pub(crate) const API_VERSION: &str = "2026-10-21";
pub(crate) const COMPACTION_BETA: &str = "compact-2026-09-04";
pub(crate) const BETA_HEADER: &str = "anthropic-beta";
pub(crate) const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// A request with more than 20 images may not hold any over 3,000 pixels, and every image is limited
/// to 10 MB of base64. Claude scales images down further itself, so this loses no detail.
pub(crate) const IMAGE_BOUNDS: ImageBounds = ImageBounds {
    side: 3000,
    bytes: 10_000_000 / 4 * 3,
};

pub(crate) struct Prepared {
    pub body: Value,
    pub headers: BTreeMap<String, String>,
    pub tool_name: Option<String>,
}

pub(crate) async fn prepare(
    provider_id: &ProviderId,
    model: &Model,
    request: ProviderRequest,
    context: &ProviderRequestContext,
    compact: bool,
) -> Result<Prepared> {
    kraai_types::validate_model_options(&model.options, &request.options)
        .map_err(|errors| eyre!("Invalid model options: {errors:?}"))?;
    kraai_provider_core::validate_model_option_effects(&model.options, &request.options)?;
    let input_tokens = request.input_tokens();
    let max_tokens = match (
        model.output_limit(&request),
        model.context_limit(&request.options),
    ) {
        (Some(tokens), _) => tokens,
        (None, Some(context)) => {
            return Err(ProviderError::ContextWindowExceeded(format!(
                "about {input_tokens} input tokens leave no room for output in the {context}-token context of model '{}'",
                model.id
            ))
            .into());
        }
        (None, None) => {
            return Err(eyre!(
                "Anthropic needs an output limit for model '{}'. Set max_output on the model",
                model.id
            ));
        }
    };
    let images = ResolvedImages::for_model(
        &request.messages,
        &model.id,
        model.supports_images,
        Some(IMAGE_BOUNDS),
        context,
    )
    .await?;
    let conversation = normalize_conversation(&request.messages, provider_id, &images)?;
    let tool_name = request.script_tool.as_ref().map(|tool| tool.name.clone());
    let (tool, choice) = match request.script_tool {
        Some(tool) => (
            Some(tool),
            json!({"type": "auto", "disable_parallel_tool_use": true}),
        ),
        None if conversation.has_tool_history => (
            Some(ScriptToolDefinition::nushell()),
            json!({"type": "none"}),
        ),
        None => (None, Value::Null),
    };
    let mut body = json!({
        "model": model.id,
        "max_tokens": max_tokens,
        "messages": null,
        "stream": true,
        "cache_control": {"type": "ephemeral"},
    });
    let object = body
        .as_object_mut()
        .ok_or_else(|| eyre!("Anthropic request is not an object"))?;
    object.insert("messages".into(), Value::Array(conversation.messages));
    if !conversation.system.is_empty() {
        object.insert("system".into(), Value::Array(conversation.system));
    }
    if let Some(tool) = tool {
        object.insert(
            "tools".into(),
            json!([{
                "name": tool.name,
                "description": tool.description,
                "input_schema": ScriptToolDefinition::input_schema(),
            }]),
        );
        object.insert("tool_choice".into(), choice);
    }
    if compact {
        object.insert("compaction".into(), json!({"type": "summarize"}));
    }
    let mut headers =
        kraai_provider_core::apply_model_options(&model.options, &request.options, &mut body)?;
    if compact || conversation.has_compaction {
        add_beta(&mut headers, COMPACTION_BETA);
    }
    if let Some(thinking) = body
        .get_mut("thinking")
        .and_then(Value::as_object_mut)
        .filter(|thinking| thinking.get("type").and_then(Value::as_str) == Some("adaptive"))
    {
        thinking.insert(
            "block_binding".into(),
            json!({"prefix_mismatch_behavior": "drop_block"}),
        );
        add_beta(&mut headers, THINKING_BINDING_BETA);
    }
    Ok(Prepared {
        body,
        headers,
        tool_name,
    })
}

fn add_beta(headers: &mut BTreeMap<String, String>, beta: &str) {
    let value = headers.entry(BETA_HEADER.into()).or_default();
    if !value.split(',').any(|existing| existing.trim() == beta) {
        if !value.is_empty() {
            value.push(',');
        }
        value.push_str(beta);
    }
}

fn thinking_signature(block: &Value) -> Option<&str> {
    let field = match block.get("type").and_then(Value::as_str) {
        Some("thinking") => "signature",
        Some("redacted_thinking") => "data",
        _ => return None,
    };
    Some(block.get(field).and_then(Value::as_str).unwrap_or_default())
}

pub(crate) fn opaque_reasoning(payload: &Value) -> Option<u64> {
    thinking_signature(payload)
        .filter(|signature| !signature.is_empty())
        .map(reasoning_id)
}

/// A replayed thinking block, identified by its signature and a digest of the system prompt,
/// tools and non-thinking content before it. Thinking blocks stay out of the digest so that
/// removing one leaves the digests of the blocks after it unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BoundThinking {
    id: u64,
    prefix: u64,
}

struct Digest(DefaultHasher);

impl std::io::Write for Digest {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.write(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Digest {
    fn add(&mut self, value: Option<&Value>) {
        self.0.write_u8(u8::from(value.is_some()));
        if let Some(value) = value {
            serde_json::to_writer(&mut *self, value).unwrap_or_default();
        }
    }
}

/// Every thinking block in the request, with its message and content index.
fn thinking_blocks(body: &Value) -> Vec<(usize, usize, BoundThinking)> {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return Vec::new();
    };
    let Some(last) = messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| {
            let content = message.get("content")?.as_array()?;
            let position = content
                .iter()
                .rposition(|block| thinking_signature(block).is_some())?;
            Some((index, position))
        })
    else {
        return Vec::new();
    };
    let mut digest = Digest(DefaultHasher::new());
    digest.add(body.get("system"));
    digest.add(body.get("tools"));
    let mut blocks = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let role = message.get("role");
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            digest.add(role);
            digest.add(message.get("content"));
            continue;
        };
        for (position, block) in content.iter().enumerate() {
            match thinking_signature(block) {
                Some(signature) => blocks.push((
                    index,
                    position,
                    BoundThinking {
                        id: reasoning_id(signature),
                        prefix: digest.0.finish(),
                    },
                )),
                None => {
                    digest.add(role);
                    digest.add(Some(block));
                }
            }
            if (index, position) == last {
                return blocks;
            }
        }
    }
    blocks
}

/// Removes the content blocks at the given message and content indexes, then the messages
/// left without content.
fn remove_blocks(body: &mut Value, positions: &HashSet<(usize, usize)>) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for (index, message) in messages.iter_mut().enumerate() {
        if let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) {
            let mut position = 0;
            content.retain(|_| {
                position += 1;
                !positions.contains(&(index, position - 1))
            });
        }
    }
    messages.retain(|message| {
        message
            .get("content")
            .and_then(Value::as_array)
            .is_none_or(|content| !content.is_empty())
    });
}

const STALE_THINKING_CAPACITY: usize = 4096;

#[derive(Default)]
struct ThinkingCache {
    blocks: HashSet<BoundThinking>,
    order: VecDeque<BoundThinking>,
}

/// Thinking blocks Anthropic discarded, which stay out of requests that put the same content
/// before them.
#[derive(Clone, Default)]
pub(crate) struct StaleThinking(Arc<RwLock<ThinkingCache>>);

impl StaleThinking {
    /// Returns the ids of the blocks it removed.
    pub fn remove_from(&self, body: &mut Value) -> Vec<u64> {
        let stale = self.0.read().unwrap_or_else(PoisonError::into_inner);
        if stale.blocks.is_empty() {
            return Vec::new();
        }
        let blocks: Vec<_> = thinking_blocks(body)
            .into_iter()
            .filter(|(.., block)| stale.blocks.contains(block))
            .collect();
        drop(stale);
        let positions = blocks
            .iter()
            .map(|(index, position, _)| (*index, *position))
            .collect();
        remove_blocks(body, &positions);
        blocks.into_iter().map(|(.., block)| block.id).collect()
    }

    /// Removes every thinking block, marks each one stale and returns their ids.
    pub fn reject_all(&self, body: &mut Value) -> Vec<u64> {
        let blocks = thinking_blocks(body);
        let positions = blocks
            .iter()
            .map(|(index, position, _)| (*index, *position))
            .collect();
        remove_blocks(body, &positions);
        self.extend(blocks.iter().map(|(.., block)| *block));
        blocks.into_iter().map(|(.., block)| block.id).collect()
    }

    fn extend(&self, blocks: impl IntoIterator<Item = BoundThinking>) {
        let mut stale = self.0.write().unwrap_or_else(PoisonError::into_inner);
        for block in blocks {
            if stale.blocks.insert(block) {
                stale.order.push_back(block);
                if stale.order.len() > STALE_THINKING_CAPACITY
                    && let Some(oldest) = stale.order.pop_front()
                {
                    stale.blocks.remove(&oldest);
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct ThinkingDrops {
    sent: HashMap<String, BoundThinking>,
    removed: Vec<u64>,
    stale: StaleThinking,
}

impl ThinkingDrops {
    /// `removed` holds the ids of the blocks left out of `body`.
    pub fn new(body: &Value, removed: Vec<u64>, stale: StaleThinking) -> Self {
        let sent = thinking_blocks(body)
            .into_iter()
            .map(|(index, position, block)| (format!("messages.{index}.content.{position}"), block))
            .collect();
        Self {
            sent,
            removed,
            stale,
        }
    }

    /// Returns the ids of every thinking block of the history the model did not read.
    pub fn record(&self, transformations: Option<&Value>) -> Vec<u64> {
        let mut ids = self.removed.clone();
        let mut mismatched = Vec::new();
        for entry in transformations
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let field = |name| entry.get(name).and_then(Value::as_str);
            if field("type") != Some("thinking_dropped") {
                continue;
            }
            let Some(block) = field("path").and_then(|path| self.sent.get(path)) else {
                continue;
            };
            ids.push(block.id);
            if field("reason") == Some("prefix_binding_mismatch") {
                mismatched.push(*block);
            }
        }
        if !mismatched.is_empty() {
            info!(
                count = mismatched.len(),
                "Anthropic dropped replayed thinking blocks that no longer match the history"
            );
            self.stale.extend(mismatched);
        }
        ids
    }
}

#[derive(Debug)]
pub(crate) struct RejectedThinking(String);

impl std::fmt::Display for RejectedThinking {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Anthropic rejected thinking history: {}", self.0)
    }
}

impl std::error::Error for RejectedThinking {}

pub(crate) fn log_thinking_retry() {
    warn!("Anthropic rejected replayed thinking blocks; retrying once without thinking history");
}

pub(crate) async fn ensure_success_response(
    label: &str,
    operation: &str,
    response: Response,
) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let url = response.url().to_string();
    let headers = response.headers().clone();
    let body = kraai_provider_core::read_error_body(response).await;
    error!(operation, %status, url, body, "{label} request failed");
    let message = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_default();
    let description = format!("{label} {operation} failed with status {status} at {url}: {body}");
    if status == StatusCode::BAD_REQUEST {
        if message.contains("`signature` in `thinking` block") {
            return Err(RejectedThinking(body).into());
        }
        if crate::streaming::is_context_overflow(&message) {
            return Err(ProviderError::ContextWindowExceeded(description).into());
        }
    }
    Err(ProviderError::from_body(status, &headers, &body, description).into())
}

#[cfg(test)]
mod tests;
