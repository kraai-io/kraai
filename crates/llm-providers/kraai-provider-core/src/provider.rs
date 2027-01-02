use color_eyre::Result;
use futures::stream::BoxStream;
use kraai_types::{ModelId, ProviderId};
use serde::{Deserialize, Serialize};

use crate::config::ModelConfig;
use crate::request_context::ProviderRequestContext;
use crate::stream::ProviderStreamEvent;

#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    fn get_provider_id(&self) -> ProviderId;

    fn provider_type(&self) -> &'static str;

    async fn list_models(&self) -> Vec<Model>;

    async fn get_model(&self, model_id: &ModelId) -> Option<Model> {
        self.list_models()
            .await
            .into_iter()
            .find(|model| model.id == *model_id)
    }

    fn set_model_catalog(&mut self, _catalog: std::sync::Arc<crate::ModelCatalog>) {}

    fn model_list_source(&self) -> Option<String> {
        None
    }

    async fn fetch_model_list(&self) -> Result<serde_json::Value> {
        color_eyre::eyre::bail!("Provider does not discover models")
    }

    async fn install_model_list(&self, _list: serde_json::Value) -> Result<()> {
        Ok(())
    }

    async fn refresh_model_list(&self) -> Result<()> {
        let list = self.fetch_model_list().await?;
        self.install_model_list(list).await
    }

    async fn register_model(&mut self, model: ModelConfig) -> Result<()>;

    fn supports_native_compaction(&self, _model_id: &ModelId) -> bool {
        false
    }

    async fn image_limits(&self, _model_id: &ModelId) -> crate::ImageLimits {
        crate::ImageLimits::OPENAI
    }

    /// The [`crate::reasoning_id`] of replayed reasoning with content kraai cannot read, which
    /// the provider may discard once anything before it in the conversation changes.
    fn opaque_reasoning(&self, _payload: &serde_json::Value) -> Option<u64> {
        None
    }

    async fn compact_stream(
        &self,
        _model_id: &ModelId,
        _request: ProviderRequest,
        _request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        color_eyre::eyre::bail!("Provider does not support native compaction")
    }

    async fn generate_reply_stream(
        &self,
        model_id: &ModelId,
        request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>>;
}

#[derive(Debug, Clone)]
pub struct ProviderRequest {
    pub messages: Vec<crate::RequestItem>,
    pub script_tool: Option<crate::ScriptToolDefinition>,
    pub options: kraai_types::ModelOptionValues,
    pub measured: Option<crate::MeasuredInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    pub id: ModelId,
    pub name: String,
    pub max_context: Option<usize>,
    #[serde(default)]
    pub max_output: Option<usize>,
    #[serde(default)]
    pub price: Option<String>,
    pub supports_images: bool,
    #[serde(default)]
    pub options: Vec<kraai_types::ModelOptionDefinition>,
}
