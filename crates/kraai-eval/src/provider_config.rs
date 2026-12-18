use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use color_eyre::eyre::Result;
use kraai_provider_core::{
    DynamicConfig, DynamicValue, ModelConfig, ProviderConfig, ProviderManagerConfig,
};
use kraai_types::{ModelId, ProviderId};
use serde::{Deserialize, Serialize};

use crate::ProxyKind;

const PROVIDER_ID: &str = "eval";
const MAX_CONTEXT_KEY: &str = "max_context";
const EVAL_AGENT_PROFILES: &str = include_str!("eval-agents.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KraaiProviderKind {
    OpenaiResponses,
    OpenaiCodex,
    AnthropicMessages,
}

impl KraaiProviderKind {
    pub fn type_id(self) -> &'static str {
        match self {
            Self::OpenaiResponses => "openai-responses",
            Self::OpenaiCodex => "openai-codex",
            Self::AnthropicMessages => "anthropic-messages",
        }
    }

    pub fn proxy(self) -> ProxyKind {
        match self {
            Self::OpenaiResponses => ProxyKind::Openai,
            Self::OpenaiCodex => ProxyKind::CodexSubscription,
            Self::AnthropicMessages => ProxyKind::Anthropic,
        }
    }

    fn token(self) -> (&'static str, &'static str) {
        match self {
            Self::OpenaiResponses => ("env_var_api_key", "OPENAI_API_KEY"),
            Self::OpenaiCodex => ("proxy_token_env", "KRAAI_EVAL_CODEX_PROXY_TOKEN"),
            Self::AnthropicMessages => ("env_var_api_key", "ANTHROPIC_API_KEY"),
        }
    }

    fn api_path(self) -> &'static str {
        match self {
            Self::OpenaiResponses | Self::OpenaiCodex => "",
            Self::AnthropicMessages => "/v1",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KraaiProviderConfig {
    kind: KraaiProviderKind,
    model_id: String,
}

impl KraaiProviderConfig {
    pub fn new(kind: KraaiProviderKind, model_id: impl Into<String>) -> Self {
        Self {
            kind,
            model_id: model_id.into(),
        }
    }

    pub fn kind(&self) -> KraaiProviderKind {
        self.kind
    }

    pub(crate) fn provider_id(&self) -> &'static str {
        PROVIDER_ID
    }

    pub(crate) fn environment(&self, token: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(self.kind.token().1.to_owned(), token.to_owned())])
    }

    pub(crate) fn digest(&self) -> Result<String> {
        let config = self.config_for_url("http://eval-proxy.invalid", None)?;
        Ok(crate::cache::hash_chunks(&[
            toml::to_string(&config)?.into_bytes(),
            EVAL_AGENT_PROFILES.as_bytes().to_vec(),
        ]))
    }

    pub(crate) fn materialize(
        &self,
        directory: &Path,
        proxy_url: &str,
        max_context: Option<u64>,
    ) -> Result<PathBuf> {
        let config = self.config_for_url(proxy_url, max_context)?;
        let directory = directory.join(".kraai-eval");
        fs::create_dir_all(&directory)?;
        let path = directory.join("providers.toml");
        fs::write(&path, toml::to_string_pretty(&config)?)?;
        fs::write(directory.join("agents.toml"), EVAL_AGENT_PROFILES)?;
        Ok(path)
    }

    fn config_for_url(
        &self,
        proxy_url: &str,
        max_context: Option<u64>,
    ) -> Result<ProviderManagerConfig> {
        let (token_key, token_env) = self.kind.token();
        let mut config = DynamicConfig::new();
        config.insert(
            String::from("base_url"),
            DynamicValue::String(format!(
                "{}{}",
                proxy_url.trim_end_matches('/'),
                self.kind.api_path()
            )),
        );
        config.insert(
            String::from(token_key),
            DynamicValue::String(String::from(token_env)),
        );
        let provider_id = ProviderId::new(PROVIDER_ID);
        let mut model_config = DynamicConfig::new();
        if let Some(max_context) = max_context {
            model_config.insert(
                String::from(MAX_CONTEXT_KEY),
                DynamicValue::Integer(i64::try_from(max_context)?),
            );
        }
        let models = vec![ModelConfig {
            id: ModelId::new(self.model_id.as_str()),
            provider_id: provider_id.clone(),
            options: Vec::new(),
            remove_options: Vec::new(),
            config: model_config,
        }];
        Ok(ProviderManagerConfig {
            providers: vec![ProviderConfig {
                id: provider_id,
                type_id: String::from(self.kind.type_id()),
                config,
            }],
            models,
        })
    }
}

#[cfg(test)]
mod tests;
