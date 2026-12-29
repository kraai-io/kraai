use color_eyre::eyre::{Result, eyre};
use reqwest::RequestBuilder;
use reqwest::header::HeaderValue;

use crate::{DynamicConfig, DynamicValue, FieldDefinition, FieldValueKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiKeyHeader {
    Bearer,
    XApiKey,
}

#[derive(Clone)]
pub struct ApiKeyAuth {
    api_key: Option<String>,
    header: ApiKeyHeader,
}

impl ApiKeyAuth {
    pub fn resolve(config: &DynamicConfig, header: ApiKeyHeader) -> Result<Self> {
        let setting = |key: &str| {
            config
                .get(key)
                .and_then(DynamicValue::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let api_key = match (setting("api_key"), setting("env_var_api_key")) {
            (Some(key), _) => Some(key.to_owned()),
            (None, Some(name)) => Some(
                std::env::var(name)
                    .ok()
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| {
                        eyre!(
                            "API key environment variable {name} is not set. Set it, or clear the Env Var field if the server needs no auth"
                        )
                    })?,
            ),
            (None, None) => None,
        };
        Ok(Self { api_key, header })
    }

    pub fn fields(default_env_var: &str) -> [FieldDefinition; 2] {
        [
            FieldDefinition {
                key: String::from("api_key"),
                label: String::from("Inline API Key"),
                value_kind: FieldValueKind::SecretString,
                required: false,
                secret: true,
                help_text: Some(String::from("Inline API key")),
                default_value: None,
            },
            FieldDefinition {
                key: String::from("env_var_api_key"),
                label: String::from("Env Var"),
                value_kind: FieldValueKind::String,
                required: false,
                secret: false,
                help_text: Some(String::from(
                    "Environment variable that stores the API key. Clear it for servers that need no auth",
                )),
                default_value: Some(DynamicValue::from(default_env_var)),
            },
        ]
    }

    pub fn model_list_source(
        &self,
        provider_type: &str,
        base_url: &str,
        workspace: Option<&HeaderValue>,
    ) -> String {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest, Sha256};

        let mut digest = Sha256::new();
        digest.update(b"kraai-model-list-v1");
        for field in [
            provider_type.as_bytes(),
            base_url.as_bytes(),
            workspace.map_or(&[][..], HeaderValue::as_bytes),
            self.api_key.as_deref().unwrap_or_default().as_bytes(),
        ] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field);
        }
        URL_SAFE_NO_PAD.encode(digest.finalize())
    }

    pub fn apply(&self, request: RequestBuilder) -> RequestBuilder {
        match (&self.api_key, self.header) {
            (Some(api_key), ApiKeyHeader::Bearer) => request.bearer_auth(api_key),
            (Some(api_key), ApiKeyHeader::XApiKey) => match HeaderValue::from_str(api_key) {
                Ok(mut value) => {
                    value.set_sensitive(true);
                    request.header("x-api-key", value)
                }
                Err(_) => request.header("x-api-key", api_key),
            },
            (None, _) => request,
        }
    }
}

#[cfg(test)]
mod tests;
