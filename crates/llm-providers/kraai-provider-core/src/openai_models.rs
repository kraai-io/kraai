use std::collections::BTreeMap;

use kraai_types::ModelId;
use serde::Deserialize;

use crate::{
    CatalogModelMetadata, ConfiguredModelMetadata, DiscoveredModelOptions, Model, ModelCatalogView,
    ModelOptionsProtocol,
};

#[cfg(test)]
mod tests;

#[derive(Debug, Deserialize)]
pub struct OpenAiModelList {
    pub data: Vec<OpenAiModelEntry>,
}

#[derive(Debug, Deserialize)]
pub struct OpenAiModelEntry {
    pub id: String,
    pub owned_by: Option<String>,
    #[serde(flatten)]
    pub options: DiscoveredModelOptions,
    #[serde(default)]
    pub supported_reasoning_levels: Vec<ReasoningLevel>,
}

#[derive(Debug, Deserialize)]
pub struct ReasoningLevel {
    pub effort: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelListing {
    Discovered,
    Configured,
    ToolCapable,
}

pub struct ModelResolver<'a> {
    pub configs: &'a BTreeMap<ModelId, ConfiguredModelMetadata>,
    pub listing: ModelListing,
    pub provider: Option<&'a str>,
    pub api: &'a str,
    pub protocol: ModelOptionsProtocol,
}

type CatalogEntry = (CatalogModelMetadata, DiscoveredModelOptions);

impl ModelResolver<'_> {
    pub fn resolve(
        &self,
        native: &[OpenAiModelEntry],
        catalog: Option<&ModelCatalogView<'_>>,
    ) -> BTreeMap<ModelId, Model> {
        let mut models = BTreeMap::new();
        for entry in native {
            let id = ModelId::new(entry.id.clone());
            let configured = self.configs.contains_key(&id);
            let catalog_entry = match self.listing {
                ModelListing::Discovered => Some(self.lookup(&entry.id, Some(entry), catalog)),
                ModelListing::Configured => {
                    configured.then(|| self.lookup(&entry.id, Some(entry), catalog))
                }
                ModelListing::ToolCapable => {
                    let found = self.lookup(&entry.id, Some(entry), catalog);
                    (configured
                        || found.as_ref().is_some_and(|(metadata, _)| {
                            metadata.supports_tools == Some(true)
                                && matches!(metadata.model_type.as_deref(), None | Some("chat"))
                        }))
                    .then_some(found)
                }
            };
            if let Some(catalog_entry) = catalog_entry {
                let model = self.resolve_model(id.clone(), Some(entry), catalog_entry);
                models.insert(id, model);
            }
        }
        for id in self.configs.keys() {
            if !models.contains_key(id) {
                let catalog_entry = self.lookup(id.as_str(), None, catalog);
                models.insert(
                    id.clone(),
                    self.resolve_model(id.clone(), None, catalog_entry),
                );
            }
        }
        models
    }

    fn lookup(
        &self,
        id: &str,
        native: Option<&OpenAiModelEntry>,
        catalog: Option<&ModelCatalogView<'_>>,
    ) -> Option<CatalogEntry> {
        catalog.and_then(|catalog| {
            catalog.metadata_with_discovery(
                self.provider,
                Some(self.api),
                id,
                native.and_then(|entry| entry.owned_by.as_deref()),
            )
        })
    }

    fn resolve_model(
        &self,
        id: ModelId,
        native: Option<&OpenAiModelEntry>,
        catalog_entry: Option<CatalogEntry>,
    ) -> Model {
        let (mut metadata, options) = catalog_entry.unwrap_or_default();
        metadata.options = match native {
            Some(entry) => entry.options.definitions_with_fallback(
                self.protocol,
                entry
                    .supported_reasoning_levels
                    .iter()
                    .map(|level| level.effort.clone()),
                &options,
            ),
            None => options.definitions(self.protocol),
        };
        let fallback = ConfiguredModelMetadata::default();
        self.configs
            .get(&id)
            .unwrap_or(&fallback)
            .resolve(id, Some(metadata))
    }
}
