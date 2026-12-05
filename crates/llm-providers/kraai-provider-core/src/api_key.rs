use color_eyre::eyre::{Result, eyre};
use reqwest::RequestBuilder;

use crate::{DynamicConfig, DynamicValue, FieldDefinition, FieldValueKind};

#[derive(Clone)]
pub struct ApiKeyAuth {
    api_key: Option<String>,
}

impl ApiKeyAuth {
    pub fn resolve(config: &DynamicConfig) -> Result<Self> {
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
        Ok(Self { api_key })
    }

    pub fn fields() -> [FieldDefinition; 2] {
        [
            FieldDefinition {
                key: String::from("api_key"),
                label: String::from("Inline API Key"),
                value_kind: FieldValueKind::SecretString,
                required: false,
                secret: true,
                help_text: Some(String::from("Inline bearer token for API-key auth")),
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
                default_value: Some(DynamicValue::from("OPENAI_API_KEY")),
            },
        ]
    }

    pub fn apply(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.api_key {
            Some(api_key) => request.bearer_auth(api_key),
            None => request,
        }
    }
}

#[cfg(test)]
mod tests;
