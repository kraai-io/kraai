use kraai_io::http::{LazyClient, build_streaming_http_client, finite_request};
use std::collections::BTreeMap;
use std::sync::Arc;

use color_eyre::eyre::{Result, eyre};
use futures::stream::BoxStream;
use kraai_provider_core::{
    ConfiguredImageLimits, ConfiguredModelMetadata, DEFAULT_HTTP_RETRY_POLICY, DynamicConfig,
    DynamicValue, FieldDefinition, FieldValueKind, ImageLimits, Model, ModelConfig, Provider,
    ProviderDefinition, ProviderPricingPolicy, ProviderRequest, ProviderRequestContext,
    ProviderStreamEvent, ValidationError, send_with_retry as send_http_with_retry,
};
use kraai_provider_openai_responses::{Responses, ResponsesTransport};
use kraai_types::{ModelId, ProviderId};
use reqwest::header::{ACCEPT, HeaderValue};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use tokio::sync::RwLock;
use tracing::warn;

use crate::auth::{OpenAiCodexAuthController, OpenAiCodexRequestAuth};
use crate::models::DiscoveredModels;
use crate::wire::ListModelsResponse;

const DEFAULT_CHATGPT_BACKEND_URL: &str = "https://chatgpt.com/backend-api";
const CODEX_CLIENT_VERSION: &str = "0.159.2";
const BACKEND_URL_ERROR: &str = "OpenAI Codex backend URL must be an http or https URL with a host and without a query or a fragment";

#[cfg(test)]
mod tests;

fn valid_backend_url(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

#[derive(Clone)]
enum RequestAuthentication {
    Subscription(OpenAiCodexRequestAuth),
    ProxyToken(String),
}

impl RequestAuthentication {
    fn apply(&self, builder: RequestBuilder) -> RequestBuilder {
        match self {
            Self::Subscription(auth) => auth.apply_chatgpt_headers(builder),
            Self::ProxyToken(token) => builder.bearer_auth(token),
        }
    }
}

pub struct OpenAiCodexFactory {
    auth: Arc<OpenAiCodexAuthController>,
}

impl OpenAiCodexFactory {
    pub const TYPE_ID: &'static str = "openai-codex";

    pub fn new(auth: Arc<OpenAiCodexAuthController>) -> Self {
        Self { auth }
    }

    pub fn pricing_policy() -> ProviderPricingPolicy {
        crate::pricing::pricing_policy()
    }

    pub fn definition() -> ProviderDefinition {
        ProviderDefinition {
            type_id: String::new(),
            display_name: "OpenAI Codex".to_string(),
            protocol_family: "openai-responses".to_string(),
            description: "OpenAI Codex provider using ChatGPT/Codex subscription auth".to_string(),
            provider_fields: [
                FieldDefinition {
                    key: "base_url".to_string(),
                    label: "Backend URL".to_string(),
                    value_kind: FieldValueKind::Url,
                    required: false,
                    secret: false,
                    help_text: Some("ChatGPT backend URL, or a proxy for it".to_string()),
                    default_value: Some(DynamicValue::String(
                        DEFAULT_CHATGPT_BACKEND_URL.to_string(),
                    )),
                },
                FieldDefinition {
                    key: "proxy_token_env".to_string(),
                    label: "Proxy Token Env Var".to_string(),
                    value_kind: FieldValueKind::String,
                    required: false,
                    secret: false,
                    help_text: Some(
                        "Environment variable holding a bearer token sent in place of the ChatGPT sign-in"
                            .to_string(),
                    ),
                    default_value: None,
                },
            ]
            .into_iter()
            .chain(ConfiguredImageLimits::fields())
            .collect(),
            model_fields: ConfiguredModelMetadata::fields(),
            supports_model_discovery: true,
            default_provider_id_prefix: "openai-codex".to_string(),
        }
    }

    pub fn validate_provider_config(config: &DynamicConfig) -> Vec<ValidationError> {
        let mut errors = match config.get("base_url") {
            None => Vec::new(),
            Some(value)
                if value
                    .as_str()
                    .is_some_and(|url| valid_backend_url(url.trim())) =>
            {
                Vec::new()
            }
            Some(_) => vec![ValidationError {
                field: "base_url".to_string(),
                message: BACKEND_URL_ERROR.to_string(),
            }],
        };
        if let Some(value) = config.get("proxy_token_env")
            && value.as_str().is_none_or(|name| name.trim().is_empty())
        {
            errors.push(ValidationError {
                field: "proxy_token_env".to_string(),
                message: "Proxy token environment variable name must not be empty".to_string(),
            });
        }
        errors.extend(ConfiguredImageLimits::validate(config));
        errors
    }

    pub fn validate_model_config(config: &DynamicConfig) -> Vec<ValidationError> {
        ConfiguredModelMetadata::validate(config)
    }

    pub fn create(&self, id: ProviderId, config: DynamicConfig) -> Result<Box<dyn Provider>> {
        let base_url = config
            .get("base_url")
            .and_then(DynamicValue::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_CHATGPT_BACKEND_URL)
            .trim_end_matches('/')
            .to_string();
        let proxy_token = config
            .get("proxy_token_env")
            .and_then(DynamicValue::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|name| {
                std::env::var(name).map_err(|error| {
                    eyre!("OpenAI Codex proxy token environment variable is missing: {error}")
                })
            })
            .transpose()?;
        if !valid_backend_url(&base_url) {
            return Err(eyre!(BACKEND_URL_ERROR));
        }
        Ok(Box::new(OpenAiCodexProvider {
            responses: Responses::new(id.clone(), OpenAiCodexFactory::TYPE_ID)
                .with_all_turns_reasoning(),
            id,
            auth: self.auth.clone(),
            client: LazyClient::new(build_streaming_http_client),
            models: RwLock::new(DiscoveredModels::default()),
            model_configs: BTreeMap::new(),
            base_url,
            proxy_token,
            image_limits: ConfiguredImageLimits::from_config(&config)?,
        }))
    }
}

pub struct OpenAiCodexProvider {
    id: ProviderId,
    auth: Arc<OpenAiCodexAuthController>,
    client: LazyClient,
    models: RwLock<DiscoveredModels>,
    responses: Responses,
    model_configs: BTreeMap<ModelId, ConfiguredModelMetadata>,
    base_url: String,
    proxy_token: Option<String>,
    image_limits: ConfiguredImageLimits,
}

#[async_trait::async_trait]
impl Provider for OpenAiCodexProvider {
    fn get_provider_id(&self) -> ProviderId {
        self.id.clone()
    }

    fn provider_type(&self) -> &'static str {
        OpenAiCodexFactory::TYPE_ID
    }

    async fn list_models(&self) -> Vec<Model> {
        self.models.read().await.list(&self.model_configs)
    }

    async fn get_model(&self, model_id: &ModelId) -> Option<Model> {
        self.models.read().await.get(model_id, &self.model_configs)
    }

    fn model_list_source(&self) -> Option<String> {
        Some(self.base_url.clone())
    }

    async fn fetch_model_list(&self) -> Result<serde_json::Value> {
        let mut url = Url::parse(&self.endpoint("codex/models"))?;
        url.query_pairs_mut()
            .append_pair("client_version", CODEX_CLIENT_VERSION);
        let request_context = ProviderRequestContext::default();
        let response = self
            .send_authenticated_request("list models", &request_context, |client, auth| {
                self.authenticated_get(client, url.as_str(), auth)
            })
            .await?;
        let bytes = kraai_io::http::read_response_body(response, 32 * 1024 * 1024).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn install_model_list(&self, list: serde_json::Value) -> Result<()> {
        let response: ListModelsResponse = serde_json::from_value(list)?;
        let models = DiscoveredModels::new(response.models)?;
        for model in models.list(&self.model_configs) {
            kraai_types::validate_model_option_values(&model.options, &Default::default(), false)
                .map_err(|errors| eyre!("Invalid model options for {}: {errors:?}", model.id))?;
        }
        let previous = std::mem::replace(&mut *self.models.write().await, models);
        drop(previous);
        Ok(())
    }

    async fn register_model(&mut self, model: ModelConfig) -> Result<()> {
        let metadata = ConfiguredModelMetadata::from_model_config(&model)?;
        self.model_configs.insert(model.id, metadata);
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
        kraai_provider_openai_responses::opaque_reasoning(payload)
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
impl ResponsesTransport for OpenAiCodexProvider {
    async fn post_responses(
        &self,
        body: &bytes::Bytes,
        headers: &BTreeMap<String, String>,
        request_context: &ProviderRequestContext,
    ) -> Result<Response> {
        self.send_authenticated_request("responses", request_context, |client, auth| {
            let mut builder = self
                .authenticated_post(client, &self.endpoint("codex/responses"), auth)
                .header(ACCEPT, responses_accept_header())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.clone());
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder
        })
        .await
    }
}

impl OpenAiCodexProvider {
    fn endpoint(&self, path: &str) -> String {
        format!("{}/{}", self.base_url, path.trim_start_matches('/'))
    }

    fn authenticated_get(
        &self,
        client: &Client,
        url: &str,
        auth: RequestAuthentication,
    ) -> RequestBuilder {
        finite_request(
            self.apply_chatgpt_headers(client.get(url), auth)
                .header(ACCEPT, HeaderValue::from_static("application/json")),
        )
    }

    fn authenticated_post(
        &self,
        client: &Client,
        url: &str,
        auth: RequestAuthentication,
    ) -> RequestBuilder {
        self.apply_chatgpt_headers(client.post(url), auth)
    }

    fn apply_chatgpt_headers(
        &self,
        builder: RequestBuilder,
        auth: RequestAuthentication,
    ) -> RequestBuilder {
        auth.apply(builder)
    }

    async fn request_model(&self, model_id: &ModelId) -> Result<Model> {
        self.models
            .read()
            .await
            .get(model_id, &self.model_configs)
            .ok_or_else(|| eyre!("OpenAI Codex model '{model_id}' is unavailable"))
    }

    async fn send_subscription_request<F>(
        &self,
        operation: &'static str,
        request_context: &ProviderRequestContext,
        auth: &mut OpenAiCodexRequestAuth,
        build: &F,
    ) -> Result<Response>
    where
        F: Fn(&Client, RequestAuthentication) -> RequestBuilder + Send + Sync,
    {
        let client = self.client.get().await?;
        let attempt = tokio::sync::Mutex::new(auth);
        kraai_provider_core::send_with_checked_retry(
            operation,
            &DEFAULT_HTTP_RETRY_POLICY,
            request_context,
            || async {
                let current = {
                    let mut auth = attempt.lock().await;
                    self.auth.check_attempt(&mut auth).await?;
                    auth.clone()
                };
                Ok(build(client, RequestAuthentication::Subscription(current))
                    .send()
                    .await)
            },
        )
        .await
    }

    async fn send_authenticated_request<F>(
        &self,
        operation: &'static str,
        request_context: &ProviderRequestContext,
        build: F,
    ) -> Result<Response>
    where
        F: Fn(&Client, RequestAuthentication) -> RequestBuilder + Send + Sync,
    {
        if let Some(token) = &self.proxy_token {
            let client = self.client.get().await?;
            let auth = RequestAuthentication::ProxyToken(token.clone());
            let response = send_http_with_retry(
                operation,
                &DEFAULT_HTTP_RETRY_POLICY,
                request_context,
                || build(client, auth.clone()).send(),
            )
            .await?;
            return ensure_success_response(operation, response).await;
        }
        let mut auth = self.auth.get_request_auth().await?;
        let response = self
            .send_subscription_request(operation, request_context, &mut auth, &build)
            .await?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return ensure_success_response(operation, response).await;
        }

        log_retryable_auth_failure(operation, response).await;

        let mut refreshed = self.auth.refresh_request_auth(&auth).await?;
        let response = self
            .send_subscription_request(operation, request_context, &mut refreshed, &build)
            .await?;
        ensure_success_response(operation, response).await
    }
}

fn responses_accept_header() -> HeaderValue {
    HeaderValue::from_static("text/event-stream")
}

async fn log_retryable_auth_failure(operation: &str, response: Response) {
    let url = response.url().to_string();
    let status = response.status();
    let body = kraai_provider_core::read_error_body(response).await;
    warn!(
        operation,
        %status,
        url,
        body,
        "OpenAI Codex request returned unauthorized; attempting token refresh"
    );
}

async fn ensure_success_response(operation: &str, response: Response) -> Result<Response> {
    kraai_provider_openai_responses::ensure_success_response("OpenAI Codex", operation, response)
        .await
}
