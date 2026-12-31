use color_eyre::eyre::{Result, eyre};
use kraai_execution_types::image::{ImageAttachment, ImageBounds};

use crate::{DynamicConfig, DynamicValue, FieldDefinition, FieldValueKind, ValidationError};

const COUNT_KEY: &str = "max_request_images";
const BYTES_KEY: &str = "max_request_image_bytes";
const KEYS: [(&str, &str); 2] = [
    (COUNT_KEY, "Max Request Images"),
    (BYTES_KEY, "Max Request Image Bytes"),
];
const TEXT_MEGABYTES: u64 = 16;

/// The most images one request may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLimits {
    pub count: usize,
    /// Total size of the image files, before base64 encoding.
    pub bytes: u64,
    /// Images outside these bounds are sent as resized copies.
    pub each: Option<ImageBounds>,
}

impl ImageLimits {
    pub const OPENAI: Self = Self::within_request(1500, 512);

    /// Leaves part of the request size for text and allows for base64 growing images by a third.
    pub const fn within_request(count: usize, megabytes: u64) -> Self {
        Self {
            count,
            bytes: megabytes.saturating_sub(TEXT_MEGABYTES) * 1_000_000 / 4 * 3,
            each: None,
        }
    }

    /// The most bytes the image can take up in a request. A resized copy can be larger than the
    /// original, so it counts as the largest copy allowed.
    pub fn sent_bytes(&self, image: &ImageAttachment) -> u64 {
        match self.each {
            Some(bounds) if !bounds.allow(image) => bounds.bytes,
            _ => image.byte_length,
        }
    }
}

/// Limits set in a provider's config, which replace the provider's own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfiguredImageLimits {
    count: Option<usize>,
    bytes: Option<u64>,
}

impl ConfiguredImageLimits {
    pub fn from_config(config: &DynamicConfig) -> Result<Self> {
        if let Some(error) = Self::validate(config).into_iter().next() {
            return Err(eyre!(error.message));
        }
        let limit = |key| config.get(key).and_then(DynamicValue::as_integer);
        Ok(Self {
            count: limit(COUNT_KEY).map(usize::try_from).transpose()?,
            bytes: limit(BYTES_KEY).map(u64::try_from).transpose()?,
        })
    }

    pub fn or(self, limits: ImageLimits) -> ImageLimits {
        ImageLimits {
            count: self.count.unwrap_or(limits.count),
            bytes: self.bytes.unwrap_or(limits.bytes),
            each: limits.each,
        }
    }

    pub fn fields() -> Vec<FieldDefinition> {
        [
            "Optional limit on images per request, replacing the provider's own. Older images are left out once a request reaches it",
            "Optional limit on the total size of a request's images in bytes, before base64 encoding",
        ]
        .into_iter()
        .zip(KEYS)
        .map(|(help, (key, label))| FieldDefinition {
            key: String::from(key),
            label: String::from(label),
            value_kind: FieldValueKind::Integer,
            required: false,
            secret: false,
            help_text: Some(String::from(help)),
            default_value: None,
        })
        .collect()
    }

    pub fn validate(config: &DynamicConfig) -> Vec<ValidationError> {
        KEYS.into_iter()
            .filter_map(|(key, label)| {
                let message = match config.get(key)?.as_integer() {
                    Some(1..) => return None,
                    Some(_) => format!("{label} must be greater than zero"),
                    None => format!("{label} must be an integer"),
                };
                Some(ValidationError {
                    field: String::from(key),
                    message,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
