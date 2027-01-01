use std::collections::BTreeMap;
use std::sync::Arc;

use color_eyre::eyre::{Result, eyre};
use futures::stream::BoxStream;
use kraai_io::http::{LazyClient, build_streaming_http_client, finite_request};
use kraai_provider_core::{
    ApiKeyAuth, ApiKeyHeader, ConfiguredImageLimits, ConfiguredModelMetadata,
    DEFAULT_HTTP_RETRY_POLICY, DynamicConfig, ImageLimits, Model, ModelCatalog, ModelConfig,
    ModelListing, ModelMetadataCache, ModelOptionsProtocol, ModelResolver, OpenAiModelEntry,
    OpenAiModelList, Provider, ProviderDefinition, ProviderFactory, ProviderPricingCatalog,
    ProviderPricingPolicy, ProviderRequest, ProviderRequestContext, ProviderStreamEvent,
    ValidationError, base_url, base_url_field, checked_base_url, send_with_retry,
    validate_base_url,
};
use kraai_types::{ModelId, ProviderId};
use reqwest::Response;
use reqwest::header::{ACCEPT, HeaderValue};

use crate::request::{Responses, ResponsesTransport, ensure_success_response};

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const CATALOG_PROVIDER: &str = "openai";
const LABEL: &str = "OpenAI Responses";

#[cfg(test)]
mod tests;

pub struct OpenAiResponsesFactory;

impl ProviderFactory for OpenAiResponsesFactory {
    const TYPE_ID: &'static str = "openai-responses";

    fn definition() -> ProviderDefinition {
        ProviderDefinition {
            type_id: String::new(),
            display_name: String::from(LABEL),
            protocol_family: String::from("openai-responses"),
            description: String::from("OpenAI API provider using the Responses API"),
            provider_fields: [base_url_field(DEFAULT_BASE_URL)]
                .into_iter()
                .chain(ApiKeyAuth::fields("OPENAI_API_KEY"))
                .chain(ConfiguredImageLimits::fields())
                .collect(),
            model_fields: ConfiguredModelMetadata::fields(),
            supports_model_discovery: true,
            default_provider_id_prefix: String::from("openai"),
        }
    }

    fn pricing_policy() -> ProviderPricingPolicy {
        ProviderPricingPolicy {
            subscription: false,
            catalog: pricing_catalog,
        }
    }

    fn create(id: ProviderId, config: DynamicConfig) -> Result<Box<dyn Provider>> {
        Ok(Box::new(OpenAiResponsesProvider::new(id, &config)?))
    }

    fn validate_provider_config(config: &DynamicConfig) -> Vec<ValidationError> {
        let mut errors = validate_base_url(config);
        errors.extend(ConfiguredImageLimits::validate(config));
        errors
    }

    fn validate_model_config(config: &DynamicConfig) -> Vec<ValidationError> {
        ConfiguredModelMetadata::validate(config)
    }
}

fn pricing_catalog(config: &DynamicConfig) -> ProviderPricingCatalog {
    ProviderPricingCatalog {
        api: Some(base_url(config, DEFAULT_BASE_URL)),
        provider: Some(String::from(CATALOG_PROVIDER)),
    }
}

pub struct OpenAiResponsesProvider {
    id: ProviderId,
    client: LazyClient,
    base_url: String,
    auth: ApiKeyAuth,
    image_limits: ConfiguredImageLimits,
    responses: Responses,
    cached_models: ModelMetadataCache<Vec<OpenAiModelEntry>>,
    model_configs: BTreeMap<ModelId, ConfiguredModelMetadata>,
    model_catalog: Option<Arc<ModelCatalog>>,
}

impl OpenAiResponsesProvider {
    fn new(id: ProviderId, config: &DynamicConfig) -> Result<Self> {
        let base_url = checked_base_url(config, DEFAULT_BASE_URL)?;
        Ok(Self {
            responses: Responses::new(id.clone(), OpenAiResponsesFactory::TYPE_ID),
            id,
            client: LazyClient::new(build_streaming_http_client),
            base_url,
            auth: ApiKeyAuth::resolve(config, ApiKeyHeader::Bearer)?,
            image_limits: ConfiguredImageLimits::from_config(config)?,
            cached_models: ModelMetadataCache::default(),
            model_configs: BTreeMap::new(),
            model_catalog: None,
        })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}/{path}", self.base_url)
    }

    fn model_resolver(&self) -> ModelResolver<'_> {
        ModelResolver {
            configs: &self.model_configs,
            listing: ModelListing::ToolCapable,
            provider: Some(CATALOG_PROVIDER),
            api: &self.base_url,
            protocol: ModelOptionsProtocol::OpenAiResponses,
        }
    }

    async fn request_model(&self, model_id: &ModelId) -> Result<Model> {
        self.get_model(model_id)
            .await
            .ok_or_else(|| eyre!("OpenAI Responses model '{model_id}' is unavailable"))
    }
}

#[async_trait::async_trait]
impl Provider for OpenAiResponsesProvider {
    fn get_provider_id(&self) -> ProviderId {
        self.id.clone()
    }

    fn provider_type(&self) -> &'static str {
        OpenAiResponsesFactory::TYPE_ID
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

    fn set_model_catalog(&mut self, catalog: Arc<ModelCatalog>) {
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
            || finite_request(self.auth.apply(client.get(self.endpoint("models")))).send(),
        )
        .await?;
        let response = ensure_success_response(LABEL, "list models", response).await?;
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

    fn supports_native_compaction(&self, model_id: &ModelId) -> bool {
        self.model_configs
            .get(model_id)
            .and_then(|config| config.native_compaction)
            .unwrap_or(true)
    }

    async fn image_limits(&self, _model_id: &ModelId) -> ImageLimits {
        self.image_limits.or(ImageLimits::OPENAI)
    }

    fn opaque_reasoning(&self, payload: &serde_json::Value) -> Option<u64> {
        crate::request::opaque_reasoning(payload)
    }

    async fn compact_stream(
        &self,
        model_id: &ModelId,
        request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        let model = self.request_model(model_id).await?;
        self.responses
            .compact(self, &model, request, request_context)
            .await
    }

    async fn generate_reply_stream(
        &self,
        model_id: &ModelId,
        request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        let model = self.request_model(model_id).await?;
        self.responses
            .generate(self, &model, request, request_context)
            .await
    }
}

#[async_trait::async_trait]
impl ResponsesTransport for OpenAiResponsesProvider {
    async fn post_responses(
        &self,
        body: &bytes::Bytes,
        headers: &BTreeMap<String, String>,
        request_context: &ProviderRequestContext,
    ) -> Result<Response> {
        let client = self.client.get().await?;
        let response = send_with_retry(
            "responses",
            &DEFAULT_HTTP_RETRY_POLICY,
            request_context,
            || {
                let mut builder = self
                    .auth
                    .apply(client.post(self.endpoint("responses")))
                    .header(ACCEPT, HeaderValue::from_static("text/event-stream"))
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body.clone());
                for (name, value) in headers {
                    builder = builder.header(name, value);
                }
                builder.send()
            },
        )
        .await?;
        ensure_success_response(LABEL, "responses", response).await
    }
}
