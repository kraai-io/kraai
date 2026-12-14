use color_eyre::eyre::{Result, eyre};
use reqwest::Url;

use crate::{DynamicConfig, DynamicValue, FieldDefinition, FieldValueKind, ValidationError};

const BASE_URL_ERROR: &str =
    "Base URL must be an http or https URL with a host and without a query or a fragment";

pub fn base_url_field(default: &str) -> FieldDefinition {
    FieldDefinition {
        key: String::from("base_url"),
        label: String::from("Base URL"),
        value_kind: FieldValueKind::Url,
        required: false,
        secret: false,
        help_text: Some(format!(
            "API base URL including version path, for example {default}"
        )),
        default_value: Some(DynamicValue::from(default)),
    }
}

/// The configured `base_url` without a trailing slash, or `default` when it is unset or blank.
pub fn base_url(config: &DynamicConfig, default: &str) -> String {
    config
        .get("base_url")
        .and_then(DynamicValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default)
        .trim_end_matches('/')
        .to_string()
}

pub fn checked_base_url(config: &DynamicConfig, default: &str) -> Result<String> {
    let url = base_url(config, default);
    valid_base_url(&url)
        .map(|_| url)
        .ok_or_else(|| eyre!(BASE_URL_ERROR))
}

pub fn validate_base_url(config: &DynamicConfig) -> Vec<ValidationError> {
    let valid = config.get("base_url").is_none_or(|value| {
        value
            .as_str()
            .is_some_and(|url| url.trim().is_empty() || valid_base_url(url).is_some())
    });
    if valid {
        Vec::new()
    } else {
        vec![ValidationError {
            field: String::from("base_url"),
            message: String::from(BASE_URL_ERROR),
        }]
    }
}

fn valid_base_url(value: &str) -> Option<Url> {
    Url::parse(value.trim()).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}
