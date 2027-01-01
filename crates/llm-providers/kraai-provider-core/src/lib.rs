mod api_key;
pub use api_key::{ApiKeyAuth, ApiKeyHeader};
mod auth;
pub use auth::{
    LoginMethod, PendingBrowserLogin, PendingDeviceCodeLogin, ProviderAuth, ProviderAuthStatus,
    ProviderLoginState, ProviderSet, ProviderSetup,
};

mod base_url;
pub use base_url::{base_url, base_url_field, checked_base_url, validate_base_url};
mod config;
mod definition;
mod error;
mod history;
mod http_body;
pub use http_body::read_error_body;
mod http_retry;
pub use history::prepare_history;
mod context_budget;
pub use context_budget::MeasuredInput;
mod image_limits;
mod images;
mod manager;
pub use image_limits::{ConfiguredImageLimits, ImageLimits};
pub use images::{ImageResolver, ResolvedImages, validate_image_support};
mod model_discovery;
mod model_metadata;
mod model_metadata_cache;
mod model_options;
mod openai_models;
pub use openai_models::{
    ModelListing, ModelResolver, OpenAiModelEntry, OpenAiModelList, ReasoningLevel,
};
mod pricing;
pub use pricing::{PriceQuote, Pricing, ProviderPricingCatalog, ProviderPricingPolicy};
mod provider;
mod rate_limit;
mod reasoning_id;
pub use reasoning_id::reasoning_id;
mod registry;
mod request_body;
mod request_context;
mod request_item;
mod sse;
mod stream;

#[cfg(test)]
mod test_support;

pub use config::{DynamicConfig, DynamicValue, ModelConfig, ProviderConfig, ProviderManagerConfig};
pub use definition::{FieldDefinition, FieldValueKind, ProviderDefinition, ValidationError};
pub use error::{
    ProviderError, ProviderModelCacheRefreshError, is_context_overflow_error,
    is_native_compaction_unsupported, is_overload_error, is_transient_error, retry_delay,
};
pub use rate_limit::embedded_retry_after;

pub use http_retry::{
    DEFAULT_HTTP_RETRY_POLICY, HttpRetryPolicy, ProviderCooldown, send_with_checked_retry,
    send_with_retry,
};
pub use manager::ProviderManager;
pub use model_discovery::DiscoveredModelOptions;
pub use model_metadata::ConfiguredModelMetadata;
pub use model_metadata_cache::ModelMetadataCache;
pub use model_options::{
    ModelOptionsProtocol, apply_model_options, optional_reasoning_options, reasoning_budget_option,
    reasoning_effort_option, reasoning_toggle_option, service_tier_option,
    validate_model_option_effects,
};
pub use provider::{Model, Provider, ProviderRequest};
mod script_tool;
pub use registry::{ProviderFactory, ProviderRegistry};
pub use request_body::encode_request_body;
pub use request_context::{ProviderRequestContext, ProviderRetryEvent, ProviderRetryObserver};
pub use request_item::RequestItem;
pub use script_tool::{ScriptArguments, ScriptToolDefinition, script_call};
pub use sse::{MAX_SSE_EVENT_BYTES, SseEvent, stream_sse_data};
pub use stream::{ProviderStreamEvent, StopReason, StreamStatus, adapt_provider_stream};

mod model_catalog;
pub use model_catalog::{CatalogCost, CatalogModelMetadata, ModelCatalog, ModelCatalogView};
