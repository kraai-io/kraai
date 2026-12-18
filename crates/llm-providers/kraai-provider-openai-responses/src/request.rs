use std::collections::BTreeMap;

use color_eyre::eyre::{Result, eyre};
use futures::stream::BoxStream;
use kraai_provider_core::{
    Model, ProviderRequest, ProviderRequestContext, ProviderStreamEvent, ResolvedImages,
    stream_sse_data,
};
use kraai_types::ProviderId;
use reqwest::{Response, StatusCode};
use tokio::sync::RwLock;
use tracing::{error, warn};

use crate::messages::{ResponsesRequestItem, normalize_conversation};
use crate::rejected_reasoning::RejectedReasoning;
use crate::streaming::adapt_responses_stream;
use crate::wire::{ResponsesCustomTool, ResponsesRequest};

pub fn reasoning_is_opaque(payload: &serde_json::Value) -> bool {
    payload
        .get("encrypted_content")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|content| !content.is_empty())
}

#[async_trait::async_trait]
pub trait ResponsesTransport: Send + Sync {
    async fn post_responses(
        &self,
        body: &serde_json::Value,
        headers: &BTreeMap<String, String>,
        request_context: &ProviderRequestContext,
    ) -> Result<Response>;
}

pub struct Responses {
    provider_id: ProviderId,
    provider_type: &'static str,
    all_turns_reasoning: bool,
    rejected_reasoning: RwLock<RejectedReasoning>,
}

impl Responses {
    pub fn new(provider_id: ProviderId, provider_type: &'static str) -> Self {
        Self {
            provider_id,
            provider_type,
            all_turns_reasoning: false,
            rejected_reasoning: RwLock::default(),
        }
    }

    pub fn with_all_turns_reasoning(mut self) -> Self {
        self.all_turns_reasoning = true;
        self
    }

    pub async fn generate<T: ResponsesTransport + ?Sized>(
        &self,
        transport: &T,
        model: &Model,
        request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        let response = self
            .send(transport, model, request, request_context, false)
            .await?;
        Ok(adapt_responses_stream(stream_sse_data(response)))
    }

    pub async fn compact<T: ResponsesTransport + ?Sized>(
        &self,
        transport: &T,
        model: &Model,
        mut request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        crate::compaction::trim_tool_outputs(&mut request, model.max_context);
        let context = request_context.clone().with_max_attempts(3);
        let response = self.send(transport, model, request, &context, true).await?;
        Ok(adapt_responses_stream(stream_sse_data(response)))
    }

    async fn send<T: ResponsesTransport + ?Sized>(
        &self,
        transport: &T,
        model: &Model,
        provider_request: ProviderRequest,
        request_context: &ProviderRequestContext,
        compact: bool,
    ) -> Result<Response> {
        kraai_types::validate_model_options(&model.options, &provider_request.options)
            .map_err(|errors| eyre!("Invalid model options: {errors:?}"))?;
        kraai_provider_core::validate_model_option_effects(
            &model.options,
            &provider_request.options,
        )?;
        let input_tokens = provider_request.input_tokens();
        let options = provider_request.options;
        let images = ResolvedImages::for_model(
            &provider_request.messages,
            &model.id,
            model.supports_images,
            request_context,
        )
        .await?;
        let has_tool = provider_request.script_tool.is_some();
        let tools = provider_request
            .script_tool
            .into_iter()
            .map(|tool| ResponsesCustomTool {
                kind: "custom",
                name: tool.name,
                description: tool.description,
            })
            .collect();
        let max_output_tokens = (!compact)
            .then(|| model.output_limit(input_tokens))
            .flatten();
        let mut request = ResponsesRequest {
            model: model.id.to_string(),
            input: normalize_conversation(
                provider_request.messages,
                &self.provider_id,
                self.provider_type,
                &images,
            )?,
            tools,
            tool_choice: Some(if has_tool { "auto" } else { "none" }),
            parallel_tool_calls: has_tool.then_some(false),
            max_output_tokens,
            stream: true,
            store: false,
            prompt_cache_key: request_context.prompt_cache_key().map(ToString::to_string),
        };
        let mut body = serde_json::to_value(&request)?;
        let mut headers =
            kraai_provider_core::apply_model_options(&model.options, &options, &mut body)?;
        if let Some(prompt_cache_key) = request_context.prompt_cache_key() {
            for name in ["session-id", "x-client-request-id"] {
                headers
                    .entry(name.into())
                    .or_insert_with(|| prompt_cache_key.into());
            }
        }
        let has_reasoning = body.get("reasoning").is_some();
        if let Some(reasoning) = body
            .get_mut("reasoning")
            .and_then(serde_json::Value::as_object_mut)
        {
            if self.all_turns_reasoning {
                reasoning.insert("context".into(), serde_json::json!("all_turns"));
            }
            body.as_object_mut()
                .ok_or_else(|| eyre!("Responses request is not an object"))?
                .insert(
                    "include".into(),
                    serde_json::json!(["reasoning.encrypted_content"]),
                );
        }

        if !has_reasoning {
            request
                .input
                .retain(|item| !matches!(item, ResponsesRequestItem::Reasoning(_)));
        } else {
            self.rejected_reasoning
                .read()
                .await
                .filter(&mut request.input);
        }
        if compact {
            request
                .input
                .push(ResponsesRequestItem::Compaction(serde_json::json!({
                    "type": "compaction_trigger"
                })));
        }
        set_input(&mut body, &request.input)?;
        let response = transport
            .post_responses(&body, &headers, request_context)
            .await;
        if let Some(error) = response
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<InvalidEncryptedContent>())
            && request
                .input
                .iter()
                .any(|item| matches!(item, ResponsesRequestItem::Reasoning(_)))
        {
            self.rejected_reasoning
                .write()
                .await
                .reject(&request.input, &error.0);
            if compact {
                return response;
            }
            request
                .input
                .retain(|item| !matches!(item, ResponsesRequestItem::Reasoning(_)));
            set_input(&mut body, &request.input)?;
            warn!("Provider rejected encrypted reasoning; retrying once without reasoning history");
            return transport
                .post_responses(&body, &headers, request_context)
                .await;
        }
        response
    }
}

fn set_input(body: &mut serde_json::Value, input: &[ResponsesRequestItem]) -> Result<()> {
    *body
        .get_mut("input")
        .ok_or_else(|| eyre!("Responses request input is missing"))? = serde_json::to_value(input)?;
    Ok(())
}

#[derive(Debug)]
struct InvalidEncryptedContent(String);

impl std::fmt::Display for InvalidEncryptedContent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "OpenAI rejected encrypted reasoning: {}", self.0)
    }
}

impl std::error::Error for InvalidEncryptedContent {}

pub async fn ensure_success_response(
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
    if status == StatusCode::BAD_REQUEST
        && serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .as_ref()
            .and_then(|value| value.pointer("/error/code"))
            .and_then(serde_json::Value::as_str)
            == Some("invalid_encrypted_content")
    {
        return Err(InvalidEncryptedContent(body).into());
    }
    Err(kraai_provider_core::ProviderError::from_body(
        status,
        &headers,
        &body,
        format!("{label} {operation} failed with status {status} at {url}: {body}"),
    )
    .into())
}

#[cfg(test)]
mod tests;
