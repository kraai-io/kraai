use std::collections::BTreeMap;

use kraai_provider_core::{
    CatalogModelMetadata, ConfiguredModelMetadata, DiscoveredModelOptions, Model, ModelCatalogView,
    ModelOptionsProtocol, THINKING_OFF,
};
use kraai_types::{
    ModelId, ModelOptionDefinition, ModelOptionKind, ModelRequestPatch, REASONING_EFFORT_OPTION_ID,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const CATALOG_PROVIDER: &str = "anthropic";
const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct ModelList {
    pub data: Vec<ModelInfo>,
    #[serde(default, skip_serializing)]
    pub has_more: bool,
    #[serde(default, skip_serializing)]
    pub last_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct ModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Value>,
}

impl ModelInfo {
    fn supports(&self, path: &str) -> Option<bool> {
        self.capabilities
            .as_ref()?
            .pointer(&format!("{path}/supported"))?
            .as_bool()
    }

    pub fn native_compaction(&self) -> Option<bool> {
        self.supports("/context_management/compact_20260112")
    }

    fn thinking_types(&self) -> Option<ThinkingTypes> {
        self.capabilities.as_ref()?.pointer("/thinking/types")?;
        let supported =
            |kind: &str| self.supports(&format!("/thinking/types/{kind}")) == Some(true);
        Some(ThinkingTypes {
            adaptive: supported("adaptive"),
            off: ["disabled", "between_tools"]
                .into_iter()
                .find(|kind| supported(kind)),
        })
    }

    fn effort_levels(&self) -> Vec<String> {
        EFFORT_LEVELS
            .into_iter()
            .filter(|level| self.supports(&format!("/effort/{level}")) == Some(true))
            .map(String::from)
            .collect()
    }
}

struct ThinkingTypes {
    adaptive: bool,
    off: Option<&'static str>,
}

impl ThinkingTypes {
    fn restrict(&self, options: &mut Vec<ModelOptionDefinition>) {
        if !self.adaptive {
            options.retain(|option| option.id != REASONING_EFFORT_OPTION_ID);
        }
        for option in options
            .iter_mut()
            .filter(|option| option.id == REASONING_EFFORT_OPTION_ID)
        {
            let ModelOptionKind::Choice { choices } = &mut option.kind else {
                continue;
            };
            match self.off {
                Some(kind) => {
                    for choice in choices
                        .iter_mut()
                        .filter(|choice| choice.id == THINKING_OFF)
                    {
                        choice.patch = ModelRequestPatch {
                            body: [("thinking".into(), json!({"type": kind}))].into(),
                            headers: BTreeMap::new(),
                        };
                    }
                }
                None => choices.retain(|choice| choice.id != THINKING_OFF),
            }
        }
    }
}

pub(crate) struct Resolver<'a> {
    pub configs: &'a BTreeMap<ModelId, ConfiguredModelMetadata>,
    pub api: &'a str,
}

impl Resolver<'_> {
    pub fn resolve(
        &self,
        listed: &[ModelInfo],
        catalog: Option<&ModelCatalogView<'_>>,
    ) -> BTreeMap<ModelId, Model> {
        let mut models = BTreeMap::new();
        for info in listed {
            let (mut metadata, options) = self.lookup(&info.id, catalog);
            let positive = |tokens: Option<usize>| tokens.filter(|tokens| *tokens > 0);
            metadata.name = info.display_name.clone().or(metadata.name);
            metadata.max_context = positive(info.max_input_tokens).or(metadata.max_context);
            metadata.max_output = positive(info.max_tokens).or(metadata.max_output);
            metadata.supports_images = info.supports("/image_input").or(metadata.supports_images);
            metadata.options = DiscoveredModelOptions::default().definitions_with_fallback(
                ModelOptionsProtocol::AnthropicMessages,
                info.effort_levels(),
                &options,
            );
            if let Some(types) = info.thinking_types() {
                types.restrict(&mut metadata.options);
            }
            let id = ModelId::new(info.id.clone());
            models.insert(id.clone(), self.configured(id, metadata));
        }
        for id in self.configs.keys() {
            if !models.contains_key(id) {
                let (mut metadata, options) = self.lookup(id.as_str(), catalog);
                metadata.options = options.definitions(ModelOptionsProtocol::AnthropicMessages);
                models.insert(id.clone(), self.configured(id.clone(), metadata));
            }
        }
        models
    }

    fn lookup(
        &self,
        id: &str,
        catalog: Option<&ModelCatalogView<'_>>,
    ) -> (CatalogModelMetadata, DiscoveredModelOptions) {
        catalog
            .and_then(|catalog| {
                catalog.metadata_with_discovery(Some(CATALOG_PROVIDER), Some(self.api), id, None)
            })
            .unwrap_or_default()
    }

    fn configured(&self, id: ModelId, metadata: CatalogModelMetadata) -> Model {
        let fallback = ConfiguredModelMetadata::default();
        self.configs
            .get(&id)
            .unwrap_or(&fallback)
            .resolve(id, Some(metadata))
    }
}

#[cfg(test)]
mod tests;
