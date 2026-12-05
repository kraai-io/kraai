use std::collections::BTreeMap;
use std::sync::Arc;

use color_eyre::eyre::{Result, eyre};
use futures::stream::BoxStream;
use kraai_io::http::{build_streaming_http_client, finite_request};
use kraai_provider_core::{
    ApiKeyAuth, ConfiguredModelMetadata, DEFAULT_HTTP_RETRY_POLICY, DynamicConfig, DynamicValue,
    FieldDefinition, FieldValueKind, Model, ModelCatalog, ModelConfig, ModelListing,
    ModelMetadataCache, ModelOptionsProtocol, ModelResolver, OpenAiModelEntry, OpenAiModelList,
    Provider, ProviderDefinition, ProviderFactory, ProviderPricingCatalog, ProviderPricingPolicy,
    ProviderRequest, ProviderRequestContext, ProviderStreamEvent, ValidationError, send_with_retry,
};
use kraai_types::{ModelId, ProviderId};
use reqwest::header::{ACCEPT, HeaderValue};
use reqwest::{Client, Response, Url};

use crate::request::{Responses, ResponsesTransport, ensure_success_response};

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const CATALOG_PROVIDER: &str = "openai";
const LABEL: &str = "OpenAI Responses";
const BASE_URL_ERROR: &str =
    "Base URL must be an http or https URL with a host and without a query or a fragment";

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
            provider_fields: [FieldDefinition {
                key: String::from("base_url"),
                label: String::from("Base URL"),
                value_kind: FieldValueKind::Url,
                required: false,
                secret: false,
                help_text: Some(String::from(
                    "API base URL including version path, for example https://api.openai.com/v1",
                )),
                default_value: Some(DynamicValue::from(DEFAULT_BASE_URL)),
            }]
            .into_iter()
            .chain(ApiKeyAuth::fields())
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
        let valid = config.get("base_url").is_none_or(|value| {
            value
                .as_str()
                .is_some_and(|url| url.trim().is_empty() || valid_base_url(url).is_some())
        });
        if valid {
            Vec::new()
        } else {
            vec![ValidationError {
                field: String::from("base_url"),
                message: String::from(BASE_URL_ERROR),
            }]
        }
    }

    fn validate_model_config(config: &DynamicConfig) -> Vec<ValidationError> {
        ConfiguredModelMetadata::validate(config)
    }
}

fn pricing_catalog(config: &DynamicConfig) -> ProviderPricingCatalog {
    ProviderPricingCatalog {
        api: Some(base_url(config)),
        provider: Some(String::from(CATALOG_PROVIDER)),
    }
}

fn base_url(config: &DynamicConfig) -> String {
    config
        .get("base_url")
        .and_then(DynamicValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_BASE_URL)
        .trim_end_matches('/')
        .to_string()
}

fn valid_base_url(value: &str) -> Option<Url> {
    Url::parse(value.trim()).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

pub struct OpenAiResponsesProvider {
    id: ProviderId,
    client: Client,
    base_url: String,
    auth: ApiKeyAuth,
    responses: Responses,
    cached_models: ModelMetadataCache<Vec<OpenAiModelEntry>>,
    model_configs: BTreeMap<ModelId, ConfiguredModelMetadata>,
    model_catalog: Option<Arc<ModelCatalog>>,
}

impl OpenAiResponsesProvider {
    fn new(id: ProviderId, config: &DynamicConfig) -> Result<Self> {
        let base_url = base_url(config);
        if valid_base_url(&base_url).is_none() {
            return Err(eyre!(BASE_URL_ERROR));
        }
        Ok(Self {
            responses: Responses::new(id.clone()),
            id,
            client: build_streaming_http_client()?,
            base_url,
            auth: ApiKeyAuth::resolve(config)?,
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
        Some(self.base_url.clone())
    }

    async fn fetch_model_list(&self) -> Result<serde_json::Value> {
        let response = send_with_retry(
            "list models",
            &DEFAULT_HTTP_RETRY_POLICY,
            &ProviderRequestContext::default(),
            || finite_request(self.auth.apply(self.client.get(self.endpoint("models")))).send(),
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

    fn supports_native_compaction(&self, _model_id: &ModelId) -> bool {
        true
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
        body: &serde_json::Value,
        headers: &BTreeMap<String, String>,
        request_context: &ProviderRequestContext,
    ) -> Result<Response> {
        let response = send_with_retry(
            "responses",
            &DEFAULT_HTTP_RETRY_POLICY,
            request_context,
            || {
                let mut builder = self
                    .auth
                    .apply(self.client.post(self.endpoint("responses")))
                    .header(ACCEPT, HeaderValue::from_static("text/event-stream"))
                    .json(body);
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
