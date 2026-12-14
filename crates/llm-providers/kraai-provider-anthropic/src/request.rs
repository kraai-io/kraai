use std::collections::BTreeMap;

use color_eyre::eyre::{Result, eyre};
use kraai_provider_core::{
    Model, ProviderError, ProviderRequest, ProviderRequestContext, ResolvedImages,
    ScriptToolDefinition,
};
use kraai_types::ProviderId;
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};
use tracing::{error, warn};

use crate::messages::normalize_conversation;

pub(crate) const API_VERSION: &str = "2026-10-21";
pub(crate) const COMPACTION_BETA: &str = "compact-2026-09-04";
pub(crate) const BETA_HEADER: &str = "anthropic-beta";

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
    let max_tokens = match (model.output_limit(input_tokens), model.max_context) {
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
    let images =
        ResolvedImages::for_model(&request.messages, &model.id, model.supports_images, context)
            .await?;
    let conversation = normalize_conversation(request.messages, provider_id, &images)?;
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
        "messages": conversation.messages,
        "stream": true,
        "cache_control": {"type": "ephemeral"},
    });
    let object = body
        .as_object_mut()
        .ok_or_else(|| eyre!("Anthropic request is not an object"))?;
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

/// Removes the thinking blocks whose signature `drop` matches and returns those signatures.
pub(crate) fn remove_thinking(body: &mut Value, drop: impl Fn(&str) -> bool) -> Vec<String> {
    let mut removed = Vec::new();
    for message in body
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) {
            content.retain(|block| {
                let field = match block.get("type").and_then(Value::as_str) {
                    Some("thinking") => "signature",
                    Some("redacted_thinking") => "data",
                    _ => return true,
                };
                let signature = block.get(field).and_then(Value::as_str).unwrap_or_default();
                if !drop(signature) {
                    return true;
                }
                removed.push(signature.to_owned());
                false
            });
        }
    }
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        messages.retain(|message| {
            message
                .get("content")
                .and_then(Value::as_array)
                .is_none_or(|content| !content.is_empty())
        });
    }
    removed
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
