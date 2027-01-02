use kraai_io::http::{LazyClient, build_streaming_http_client, finite_request};
use std::collections::BTreeMap;
use std::marker::PhantomData;

use color_eyre::eyre::{Result, eyre};
use futures::stream::BoxStream;
use kraai_provider_core::{
    ApiKeyAuth, ApiKeyHeader, ConfiguredImageLimits, ConfiguredModelMetadata,
    DEFAULT_HTTP_RETRY_POLICY, DynamicConfig, DynamicValue, ImageLimits, Model, ModelConfig,
    ModelListing, ModelMetadataCache, ModelResolver, OpenAiModelEntry, OpenAiModelList, Provider,
    ProviderFactory, ProviderPricingPolicy, ProviderRequest, ProviderRequestContext,
    ProviderStreamEvent, ResolvedImages, ScriptToolDefinition, encode_request_body,
    prepare_history, send_with_retry, stream_sse_data,
};
use kraai_types::{ModelId, ProviderId};
use reqwest::Response;

use crate::cache::{CacheHints, mark_breakpoints};
use crate::messages::normalize_chat_messages;
use crate::profile::{ChatCompletionsProfile, GenericChatCompletionsProfile};
use crate::streaming::adapt_chat_completion_stream;
use crate::wire::{ChatCompletionRequest, ChatCompletionStreamOptions, RequestMessage};

pub struct ChatCompletionsProvider<P> {
    id: ProviderId,
    client: LazyClient,
    base_url: String,
    auth: ApiKeyAuth,
    only_listed_models: bool,
    cache_hints: CacheHints,
    image_limits: ConfiguredImageLimits,
    cached_models: ModelMetadataCache<Vec<OpenAiModelEntry>>,
    model_configs: BTreeMap<ModelId, ConfiguredModelMetadata>,
    model_catalog: Option<std::sync::Arc<kraai_provider_core::ModelCatalog>>,
    catalog_provider: Option<String>,
    _profile: PhantomData<P>,
}

struct PreparedRequest {
    body: bytes::Bytes,
    headers: BTreeMap<String, String>,
    tool_name: Option<String>,
}

impl<P> ChatCompletionsProvider<P>
where
    P: ChatCompletionsProfile,
{
    fn build_endpoint(&self, path: &str) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), path)
    }

    fn model_resolver(&self) -> ModelResolver<'_> {
        ModelResolver {
            configs: &self.model_configs,
            listing: if self.only_listed_models {
                ModelListing::Configured
            } else {
                ModelListing::Discovered
            },
            provider: self.catalog_provider.as_deref(),
            api: &self.base_url,
            protocol: self.options_protocol(),
        }
    }

    async fn send_chat_completion_request(
        &self,
        operation: &'static str,
        body: &bytes::Bytes,
        headers: &BTreeMap<String, String>,
        request_context: &ProviderRequestContext,
    ) -> Result<Response> {
        let client = self.client.get().await?;
        let response = send_with_retry(
            operation,
            &DEFAULT_HTTP_RETRY_POLICY,
            request_context,
            || {
                let mut builder = self
                    .auth
                    .apply(client.post(self.build_endpoint("chat/completions")))
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body.clone());
                for (name, value) in headers {
                    builder = builder.header(name, value);
                }
                builder.send()
            },
        )
        .await?;

        ensure_success_response(operation, response).await
    }

    async fn prepare_request(
        &self,
        model_id: &ModelId,
        provider_request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<PreparedRequest> {
        let model = self.get_model(model_id).await;
        let definitions = model
            .as_ref()
            .map(|model| model.options.as_slice())
            .unwrap_or_default();
        kraai_types::validate_model_options(definitions, &provider_request.options)
            .map_err(|errors| eyre!("Invalid model options: {errors:?}"))?;
        kraai_provider_core::validate_model_option_effects(definitions, &provider_request.options)?;
        let max_completion_tokens = model
            .as_ref()
            .and_then(|model| model.output_limit(&provider_request));
        let options = provider_request.options;
        let supports_images = self
            .model_configs
            .get(model_id)
            .and_then(|metadata| metadata.supports_images)
            .unwrap_or(model.as_ref().is_some_and(|model| model.supports_images));
        let images = ResolvedImages::for_model(
            &provider_request.messages,
            model_id,
            supports_images,
            None,
            request_context,
        )
        .await?;
        let tool_name = provider_request
            .script_tool
            .as_ref()
            .map(|tool| tool.name.clone());
        let history: Vec<_> =
            prepare_history(&provider_request.messages, &self.id, P::TYPE_ID).collect();
        let mut messages = normalize_chat_messages(&history, &images)?;
        if self.cache_hints.breakpoints {
            mark_breakpoints(&mut messages);
        }
        let has_tool_history = messages.iter().any(|message| match message {
            RequestMessage::Assistant { tool_calls, .. } => !tool_calls.is_empty(),
            RequestMessage::Tool { .. } => true,
            RequestMessage::System { .. } | RequestMessage::User { .. } => false,
        });
        let tools = provider_request
            .script_tool
            .or_else(|| has_tool_history.then(ScriptToolDefinition::nushell))
            .map(|tool| vec![tool.into()]);
        let request = ChatCompletionRequest {
            tool_choice: tools
                .as_ref()
                .map(|_| if tool_name.is_some() { "auto" } else { "none" }),
            tools,
            max_completion_tokens,
            parallel_tool_calls: tool_name.as_ref().map(|_| false),
            model: model_id.to_string(),
            messages: Vec::new(),
            stream: true,
            stream_options: Some(ChatCompletionStreamOptions {
                include_usage: true,
            }),
            prompt_cache_key: request_context
                .prompt_cache_key()
                .filter(|_| self.cache_hints.prompt_cache_key)
                .map(ToString::to_string),
        };

        let mut body = serde_json::to_value(request)?;
        let headers = kraai_provider_core::apply_model_options(definitions, &options, &mut body)?;
        let body = body
            .as_object()
            .ok_or_else(|| eyre!("Chat completions request is not an object"))?;
        Ok(PreparedRequest {
            body: encode_request_body(body, "messages", &messages)?,
            headers,
            tool_name,
        })
    }

    fn options_protocol(&self) -> kraai_provider_core::ModelOptionsProtocol {
        options_protocol(self.catalog_provider.as_deref(), &self.base_url)
    }
}

#[async_trait::async_trait]
impl<P> Provider for ChatCompletionsProvider<P>
where
    P: ChatCompletionsProfile,
{
    fn get_provider_id(&self) -> ProviderId {
        self.id.clone()
    }

    fn provider_type(&self) -> &'static str {
        P::TYPE_ID
    }

    async fn list_models(&self) -> Vec<Model> {
        self.cached_models
            .models(self.model_catalog.as_deref(), |native, catalog| {
                self.model_resolver().resolve(native, catalog)
            })
            .await
            .values()
            .cloned()
            .collect()
    }

    async fn get_model(&self, model_id: &ModelId) -> Option<Model> {
        self.cached_models
            .models(self.model_catalog.as_deref(), |native, catalog| {
                self.model_resolver().resolve(native, catalog)
            })
            .await
            .get(model_id)
            .cloned()
    }

    fn set_model_catalog(&mut self, catalog: std::sync::Arc<kraai_provider_core::ModelCatalog>) {
        self.model_catalog = Some(catalog);
        self.cached_models.invalidate();
    }

    fn model_list_source(&self) -> Option<String> {
        Some(
            self.auth
                .model_list_source(self.provider_type(), &self.base_url, None),
        )
    }

    async fn fetch_model_list(&self) -> Result<serde_json::Value> {
        let client = self.client.get().await?;
        let response = send_with_retry(
            "list models",
            &DEFAULT_HTTP_RETRY_POLICY,
            &ProviderRequestContext::default(),
            || finite_request(self.auth.apply(client.get(self.build_endpoint("models")))).send(),
        )
        .await?;
        let response = ensure_success_response("list models", response).await?;
        let bytes = kraai_io::http::read_response_body(response, 32 * 1024 * 1024).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn install_model_list(&self, list: serde_json::Value) -> Result<()> {
        let models: OpenAiModelList = serde_json::from_value(list)?;
        if let Some(catalog) = &self.model_catalog {
            catalog.initialize().await;
        }
        self.cached_models
            .install(
                self.model_catalog.as_deref(),
                models.data,
                |native, catalog| self.model_resolver().resolve(native, catalog),
            )
            .await;
        Ok(())
    }

    async fn register_model(&mut self, model: ModelConfig) -> Result<()> {
        let metadata = ConfiguredModelMetadata::from_model_config(&model)?;
        self.model_configs.insert(model.id, metadata);
        self.cached_models.invalidate();
        Ok(())
    }

    async fn image_limits(&self, _model_id: &ModelId) -> ImageLimits {
        self.image_limits.or(ImageLimits::OPENAI)
    }

    fn opaque_reasoning(&self, payload: &serde_json::Value) -> Option<u64> {
        crate::reasoning::is_opaque(payload)
            .then(|| kraai_provider_core::reasoning_id(&payload.to_string()))
    }

    async fn generate_reply_stream(
        &self,
        model_id: &ModelId,
        provider_request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        let PreparedRequest {
            body,
            headers,
            tool_name,
        } = self
            .prepare_request(model_id, provider_request, request_context)
            .await?;
        let response = self
            .send_chat_completion_request(
                "chat completions stream",
                &body,
                &headers,
                request_context,
            )
            .await?;
        Ok(adapt_chat_completion_stream(
            stream_sse_data(response),
            tool_name,
            reqwest::Url::parse(&self.base_url)
                .ok()
                .is_some_and(|url| url.host_str() == Some("openrouter.ai")),
        ))
    }
}

async fn ensure_success_response(operation: &str, response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    Err(
        kraai_provider_core::ProviderError::from_response("Chat completions", operation, response)
            .await
            .into(),
    )
}

fn create_provider<P>(id: ProviderId, config: DynamicConfig) -> Result<ChatCompletionsProvider<P>>
where
    P: ChatCompletionsProfile,
{
    let base_url = P::base_url(&config)?;
    let auth = ApiKeyAuth::resolve(&config, ApiKeyHeader::Bearer)?;
    let only_listed_models = config
        .get("only_listed_models")
        .and_then(DynamicValue::as_bool)
        .unwrap_or(true);

    let catalog_provider = P::pricing_catalog(&config).provider;
    let cache_hints = resolve_cache_hints::<P>(&config)?;
    Ok(ChatCompletionsProvider::<P> {
        model_catalog: None,
        catalog_provider,
        id,
        client: LazyClient::new(build_streaming_http_client),
        base_url,
        auth,
        only_listed_models,
        cache_hints,
        image_limits: ConfiguredImageLimits::from_config(&config)?,
        cached_models: ModelMetadataCache::default(),
        model_configs: BTreeMap::new(),
        _profile: PhantomData,
    })
}

fn resolve_cache_hints<P: ChatCompletionsProfile>(config: &DynamicConfig) -> Result<CacheHints> {
    let base_url = P::base_url(config)?;
    let catalog_provider = P::pricing_catalog(config).provider;
    Ok(CacheHints::resolve(
        config,
        options_protocol(catalog_provider.as_deref(), &base_url),
        &base_url,
    ))
}

fn options_protocol(
    catalog_provider: Option<&str>,
    base_url: &str,
) -> kraai_provider_core::ModelOptionsProtocol {
    match catalog_provider {
        Some("openrouter") => {
            return kraai_provider_core::ModelOptionsProtocol::OpenRouterChatCompletions;
        }
        Some("deepseek") => {
            return kraai_provider_core::ModelOptionsProtocol::DeepSeekChatCompletions;
        }
        _ => {}
    }
    match reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(ToString::to_string))
        .as_deref()
    {
        Some("openrouter.ai") => {
            kraai_provider_core::ModelOptionsProtocol::OpenRouterChatCompletions
        }
        Some("api.deepseek.com") => {
            kraai_provider_core::ModelOptionsProtocol::DeepSeekChatCompletions
        }
        _ => kraai_provider_core::ModelOptionsProtocol::OpenAiChatCompletions,
    }
}

pub struct OpenAiChatCompletionsFactory;

impl OpenAiChatCompletionsFactory {
    /// Explicit settings keep the hints when `base_url` is replaced, such as by an eval proxy.
    pub fn cache_hint_settings(config: &DynamicConfig) -> Result<DynamicConfig> {
        Ok(resolve_cache_hints::<GenericChatCompletionsProfile>(config)?.settings())
    }
}

impl ProviderFactory for OpenAiChatCompletionsFactory {
    const TYPE_ID: &'static str = GenericChatCompletionsProfile::TYPE_ID;

    fn definition() -> kraai_provider_core::ProviderDefinition {
        GenericChatCompletionsProfile::definition()
    }

    fn pricing_policy() -> ProviderPricingPolicy {
        GenericChatCompletionsProfile::pricing_policy()
    }

    fn create(id: ProviderId, config: DynamicConfig) -> Result<Box<dyn Provider>> {
        Ok(Box::new(create_provider::<GenericChatCompletionsProfile>(
            id, config,
        )?))
    }

    fn validate_provider_config(
        config: &DynamicConfig,
    ) -> Vec<kraai_provider_core::ValidationError> {
        GenericChatCompletionsProfile::validate_provider_config(config)
    }

    fn validate_model_config(config: &DynamicConfig) -> Vec<kraai_provider_core::ValidationError> {
        GenericChatCompletionsProfile::validate_model_config(config)
    }
}

#[cfg(test)]
mod tests;
