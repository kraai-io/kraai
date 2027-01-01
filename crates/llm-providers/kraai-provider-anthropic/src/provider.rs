use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, PoisonError, RwLock};

use color_eyre::eyre::{Result, WrapErr, eyre};
use futures::stream::BoxStream;
use kraai_io::http::{HttpTimeouts, LazyClient, client_builder, finite_request};
use kraai_provider_core::{
    ApiKeyAuth, ApiKeyHeader, ConfiguredImageLimits, ConfiguredModelMetadata,
    DEFAULT_HTTP_RETRY_POLICY, DynamicConfig, FieldDefinition, FieldValueKind, ImageLimits, Model,
    ModelCatalog, ModelConfig, ModelMetadataCache, Provider, ProviderDefinition, ProviderFactory,
    ProviderPricingCatalog, ProviderPricingPolicy, ProviderRequest, ProviderRequestContext,
    ProviderStreamEvent, ValidationError, base_url, base_url_field, checked_base_url,
    send_with_retry, stream_sse_data, validate_base_url,
};
use kraai_types::{ModelId, ProviderId};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{RequestBuilder, Response};
use serde_json::Value;

use crate::models::{CATALOG_PROVIDER, ModelInfo, ModelList, Resolver};
use crate::request::{
    API_VERSION, BETA_HEADER, COMPACTION_BETA, RejectedThinking, StaleThinking, ThinkingDrops,
    ensure_success_response, log_thinking_retry, prepare,
};
use crate::streaming::adapt_messages_stream;

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";
const LABEL: &str = "Anthropic";
const MODEL_PAGE_LIMIT: &str = "1000";
const MAX_MODEL_PAGES: usize = 20;
const MAX_REDIRECTS: usize = 10;
const WORKSPACE_FIELD: &str = "workspace_id";
const REQUEST_MEGABYTES: u64 = 128;
const SMALL_CONTEXT: usize = 200_000;

#[cfg(test)]
mod tests;

pub struct AnthropicFactory;

impl ProviderFactory for AnthropicFactory {
    const TYPE_ID: &'static str = "anthropic-messages";

    fn definition() -> ProviderDefinition {
        ProviderDefinition {
            type_id: String::new(),
            display_name: String::from(LABEL),
            protocol_family: String::from("anthropic-messages"),
            description: String::from("Anthropic API provider using the Messages API"),
            provider_fields: [base_url_field(DEFAULT_BASE_URL), workspace_field()]
                .into_iter()
                .chain(ApiKeyAuth::fields("ANTHROPIC_API_KEY"))
                .chain(ConfiguredImageLimits::fields())
                .collect(),
            model_fields: ConfiguredModelMetadata::fields(),
            supports_model_discovery: true,
            default_provider_id_prefix: String::from("anthropic"),
        }
    }

    fn pricing_policy() -> ProviderPricingPolicy {
        ProviderPricingPolicy {
            subscription: false,
            catalog: pricing_catalog,
        }
    }

    fn create(id: ProviderId, config: DynamicConfig) -> Result<Box<dyn Provider>> {
        Ok(Box::new(AnthropicProvider::new(id, &config)?))
    }

    fn validate_provider_config(config: &DynamicConfig) -> Vec<ValidationError> {
        let mut errors = validate_base_url(config);
        if let Err(error) = workspace_id(config) {
            errors.push(ValidationError {
                field: String::from(WORKSPACE_FIELD),
                message: error.to_string(),
            });
        }
        errors.extend(ConfiguredImageLimits::validate(config));
        errors
    }

    fn validate_model_config(config: &DynamicConfig) -> Vec<ValidationError> {
        ConfiguredModelMetadata::validate(config)
    }
}

fn workspace_field() -> FieldDefinition {
    FieldDefinition {
        key: String::from(WORKSPACE_FIELD),
        label: String::from("Workspace ID"),
        value_kind: FieldValueKind::String,
        required: false,
        secret: false,
        help_text: Some(String::from(
            "Workspace to bill, for example wrkspc_01... Required when the API key is not scoped to one workspace",
        )),
        default_value: None,
    }
}

fn workspace_id(config: &DynamicConfig) -> Result<Option<HeaderValue>> {
    let Some(value) = config.get(WORKSPACE_FIELD) else {
        return Ok(None);
    };
    let id = value
        .as_str()
        .ok_or_else(|| eyre!("Workspace ID must be a string"))?
        .trim();
    if id.is_empty() {
        return Ok(None);
    }
    Ok(Some(HeaderValue::from_str(id).wrap_err(
        "Workspace ID contains characters a header cannot carry",
    )?))
}

fn same_origin_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let origin = attempt.previous().first().map(reqwest::Url::origin);
        if attempt.previous().len() > MAX_REDIRECTS || origin != Some(attempt.url().origin()) {
            attempt.stop()
        } else {
            attempt.follow()
        }
    })
}

fn pricing_catalog(config: &DynamicConfig) -> ProviderPricingCatalog {
    ProviderPricingCatalog {
        api: Some(base_url(config, DEFAULT_BASE_URL)),
        provider: Some(String::from(CATALOG_PROVIDER)),
    }
}

pub struct AnthropicProvider {
    id: ProviderId,
    client: LazyClient,
    base_url: String,
    auth: ApiKeyAuth,
    workspace_id: Option<HeaderValue>,
    image_limits: ConfiguredImageLimits,
    cached_models: ModelMetadataCache<Vec<ModelInfo>>,
    listed_compaction: RwLock<HashMap<ModelId, bool>>,
    stale_thinking: StaleThinking,
    model_configs: BTreeMap<ModelId, ConfiguredModelMetadata>,
    model_catalog: Option<Arc<ModelCatalog>>,
}

impl AnthropicProvider {
    fn new(id: ProviderId, config: &DynamicConfig) -> Result<Self> {
        Ok(Self {
            id,
            client: LazyClient::new(|| {
                client_builder(HttpTimeouts::STREAMING, same_origin_redirects()).build()
            }),
            base_url: checked_base_url(config, DEFAULT_BASE_URL)?,
            auth: ApiKeyAuth::resolve(config, ApiKeyHeader::XApiKey)?,
            workspace_id: workspace_id(config)?,
            image_limits: ConfiguredImageLimits::from_config(config)?,
            cached_models: ModelMetadataCache::default(),
            listed_compaction: RwLock::default(),
            stale_thinking: StaleThinking::default(),
            model_configs: BTreeMap::new(),
            model_catalog: None,
        })
    }

    fn api_request(&self, builder: RequestBuilder) -> RequestBuilder {
        let builder = self
            .auth
            .apply(builder)
            .header("anthropic-version", API_VERSION);
        match &self.workspace_id {
            Some(id) => builder.header("anthropic-workspace-id", id.clone()),
            None => builder,
        }
    }

    fn resolver(&self) -> Resolver<'_> {
        Resolver {
            configs: &self.model_configs,
            api: &self.base_url,
        }
    }

    async fn request_model(&self, model_id: &ModelId) -> Result<Model> {
        self.get_model(model_id)
            .await
            .ok_or_else(|| eyre!("Anthropic model '{model_id}' is unavailable"))
    }

    async fn post_messages(
        &self,
        body: &Value,
        headers: &BTreeMap<String, String>,
        context: &ProviderRequestContext,
    ) -> Result<Response> {
        let client = self.client.get().await?;
        let encoded = bytes::Bytes::from(serde_json::to_vec(body)?);
        let response = send_with_retry("messages", &DEFAULT_HTTP_RETRY_POLICY, context, || {
            let mut builder = self
                .api_request(client.post(format!("{}/messages", self.base_url)))
                .header(ACCEPT, HeaderValue::from_static("text/event-stream"))
                .header(CONTENT_TYPE, "application/json")
                .body(encoded.clone());
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.send()
        })
        .await?;
        ensure_success_response(LABEL, "messages", response).await
    }

    async fn stream(
        &self,
        model_id: &ModelId,
        request: ProviderRequest,
        context: &ProviderRequestContext,
        compact: bool,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        let model = self.request_model(model_id).await?;
        let mut prepared = prepare(&self.id, &model, request, context, compact).await?;
        let mut removed = self.stale_thinking.remove_from(&mut prepared.body);
        let response = match self
            .post_messages(&prepared.body, &prepared.headers, context)
            .await
        {
            Err(error) if error.downcast_ref::<RejectedThinking>().is_some() => {
                let rejected = self.stale_thinking.reject_all(&mut prepared.body);
                if rejected.is_empty() {
                    return Err(error);
                }
                removed.extend(rejected);
                log_thinking_retry();
                self.post_messages(&prepared.body, &prepared.headers, context)
                    .await?
            }
            response => response?,
        };
        Ok(adapt_messages_stream(
            stream_sse_data(response),
            prepared.tool_name,
            compact,
            ThinkingDrops::new(&prepared.body, removed, self.stale_thinking.clone()),
        ))
    }

    fn install_compaction_support(&self, models: &[ModelInfo]) {
        let support = models
            .iter()
            .filter_map(|info| Some((ModelId::new(info.id.clone()), info.native_compaction()?)))
            .collect();
        *self
            .listed_compaction
            .write()
            .unwrap_or_else(PoisonError::into_inner) = support;
    }
}

#[async_trait::async_trait]
impl Provider for AnthropicProvider {
    fn get_provider_id(&self) -> ProviderId {
        self.id.clone()
    }

    fn provider_type(&self) -> &'static str {
        AnthropicFactory::TYPE_ID
    }

    async fn list_models(&self) -> Vec<Model> {
        self.cached_models
            .models(self.model_catalog.as_deref(), |listed, catalog| {
                self.resolver().resolve(listed, catalog)
            })
            .await
            .values()
            .cloned()
            .collect()
    }

    async fn get_model(&self, model_id: &ModelId) -> Option<Model> {
        self.cached_models
            .models(self.model_catalog.as_deref(), |listed, catalog| {
                self.resolver().resolve(listed, catalog)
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
        Some(self.auth.model_list_source(
            self.provider_type(),
            &self.base_url,
            self.workspace_id.as_ref(),
        ))
    }

    async fn fetch_model_list(&self) -> Result<Value> {
        let client = self.client.get().await?;
        let mut models = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_MODEL_PAGES {
            let mut url = reqwest::Url::parse(&format!("{}/models", self.base_url))?;
            url.query_pairs_mut().append_pair("limit", MODEL_PAGE_LIMIT);
            if let Some(after) = after.take() {
                url.query_pairs_mut().append_pair("after_id", &after);
            }
            let response = send_with_retry(
                "list models",
                &DEFAULT_HTTP_RETRY_POLICY,
                &ProviderRequestContext::default(),
                || {
                    finite_request(self.api_request(client.get(url.clone())))
                        .header(BETA_HEADER, COMPACTION_BETA)
                        .send()
                },
            )
            .await?;
            let response = ensure_success_response(LABEL, "list models", response).await?;
            let bytes = kraai_io::http::read_response_body(response, 32 * 1024 * 1024).await?;
            let page: ModelList = serde_json::from_slice(&bytes)?;
            models.extend(page.data);
            match page.last_id.filter(|_| page.has_more) {
                Some(last) => after = Some(last),
                None => {
                    return Ok(serde_json::to_value(ModelList {
                        data: models,
                        ..ModelList::default()
                    })?);
                }
            }
        }
        Err(eyre!(
            "Anthropic model list has more than {MAX_MODEL_PAGES} pages"
        ))
    }

    async fn install_model_list(&self, list: Value) -> Result<()> {
        let list: ModelList = serde_json::from_value(list)?;
        if let Some(catalog) = &self.model_catalog {
            catalog.initialize().await;
        }
        self.install_compaction_support(&list.data);
        self.cached_models
            .install(
                self.model_catalog.as_deref(),
                list.data,
                |listed, catalog| self.resolver().resolve(listed, catalog),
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
            .or_else(|| {
                self.listed_compaction
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(model_id)
                    .copied()
            })
            .unwrap_or(true)
    }

    async fn image_limits(&self, model_id: &ModelId) -> ImageLimits {
        let large_context = self
            .get_model(model_id)
            .await
            .and_then(|model| model.max_context)
            .is_some_and(|context| context > SMALL_CONTEXT);
        let count = if large_context { 600 } else { 100 };
        self.image_limits.or(ImageLimits {
            each: Some(crate::request::IMAGE_BOUNDS),
            ..ImageLimits::within_request(count, REQUEST_MEGABYTES)
        })
    }

    fn opaque_reasoning(&self, payload: &Value) -> Option<u64> {
        crate::request::opaque_reasoning(payload)
    }

    async fn compact_stream(
        &self,
        model_id: &ModelId,
        request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        self.stream(model_id, request, request_context, true).await
    }

    async fn generate_reply_stream(
        &self,
        model_id: &ModelId,
        request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        self.stream(model_id, request, request_context, false).await
    }
}
