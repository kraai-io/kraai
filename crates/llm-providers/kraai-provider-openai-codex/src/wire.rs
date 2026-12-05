use serde::Deserialize;

#[derive(Deserialize)]
pub struct ListModelsResponse {
    pub models: Vec<ListModelEntry>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ListModelEntry {
    pub slug: String,
    pub display_name: String,
    pub visibility: ModelVisibility,
    pub context_window: Option<usize>,
    #[serde(default)]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub supported_reasoning_levels: Vec<ReasoningLevel>,
    #[serde(default)]
    pub service_tiers: Vec<ModelServiceTier>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelVisibility {
    List,
    Hide,
    None,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ReasoningLevel {
    pub effort: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModelServiceTier {
    pub id: String,
    pub name: String,
}
