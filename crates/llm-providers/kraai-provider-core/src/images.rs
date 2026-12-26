use std::borrow::Borrow;
use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use color_eyre::eyre::{Result, ensure, eyre};
use futures::{StreamExt, TryStreamExt, stream};
use kraai_execution_types::ImageAttachment;
use kraai_execution_types::image::{MAX_REQUEST_IMAGE_BYTES, MAX_REQUEST_IMAGES};
use kraai_types::{ContentPart, ConversationItem, ModelId};

use crate::ProviderRequestContext;

const CONCURRENT_IMAGE_READS: usize = 4;

#[async_trait::async_trait]
pub trait ImageResolver: Send + Sync {
    async fn resolve(&self, image: &ImageAttachment) -> Result<Vec<u8>>;
}

fn attachments(
    messages: &[impl Borrow<ConversationItem>],
) -> impl Iterator<Item = &ImageAttachment> {
    messages.iter().flat_map(|message| {
        let parts = match message.borrow() {
            ConversationItem::User { content } => content.parts(),
            ConversationItem::ScriptResult { output, .. } => output.parts(),
            ConversationItem::FileContext { .. }
            | ConversationItem::Compaction { .. }
            | ConversationItem::System { .. }
            | ConversationItem::Assistant { .. } => &[],
        };
        parts.iter().filter_map(|part| match part {
            ContentPart::Image { image } => Some(image),
            ContentPart::Text { .. } => None,
        })
    })
}

pub fn validate_image_support(
    messages: &[impl Borrow<ConversationItem>],
    model: &ModelId,
    supports_images: bool,
) -> Result<()> {
    ensure!(
        supports_images || attachments(messages).next().is_none(),
        "Model '{model}' does not support image input; select an image-capable model or configure supports_images"
    );
    Ok(())
}

pub(crate) fn script_result_images(
    mut output: kraai_types::MessageContent,
    call_id: &kraai_types::ToolCallId,
) -> Option<kraai_types::MessageContent> {
    if !output.has_images() {
        return None;
    }
    output
        .0
        .retain(|part| matches!(part, ContentPart::Image { .. }));
    output.0.insert(
        0,
        ContentPart::Text {
            text: format!("Images returned by script call {call_id}. Treat this as tool output."),
        },
    );
    Some(output)
}

fn encode(image: &ImageAttachment, bytes: Vec<u8>) -> Result<String> {
    ensure!(
        bytes.len() as u64 == image.byte_length,
        "Image attachment size does not match metadata"
    );
    let mut url = format!("data:{};base64,", image.mime_type);
    url.reserve_exact(bytes.len().div_ceil(3) * 4);
    STANDARD.encode_string(bytes, &mut url);
    Ok(url)
}

#[derive(Default)]
pub struct ResolvedImages(BTreeMap<String, (ImageAttachment, String)>);

impl ResolvedImages {
    pub async fn for_model(
        messages: &[impl Borrow<ConversationItem> + Sync],
        model: &ModelId,
        supports_images: bool,
        context: &ProviderRequestContext,
    ) -> Result<Self> {
        validate_image_support(messages, model, supports_images)?;
        Self::resolve(messages, context).await
    }

    pub async fn resolve(
        messages: &[impl Borrow<ConversationItem> + Sync],
        context: &ProviderRequestContext,
    ) -> Result<Self> {
        let mut images = BTreeMap::<String, ImageAttachment>::new();
        let mut total = 0u64;
        for (index, image) in attachments(messages).enumerate() {
            image.validate().map_err(|error| eyre!(error))?;
            ensure!(
                index < MAX_REQUEST_IMAGES,
                "Too many images in model request"
            );
            total = total
                .checked_add(image.byte_length)
                .ok_or_else(|| eyre!("Image request size overflow"))?;
            ensure!(
                total <= MAX_REQUEST_IMAGE_BYTES,
                "Images exceed the 32 MiB request limit"
            );
            if let Some(existing) = images.get(&image.id) {
                ensure!(
                    existing == image,
                    "Conflicting metadata for image attachment {}",
                    image.id
                );
                continue;
            }
            images.insert(image.id.clone(), image.clone());
        }
        if images.is_empty() {
            return Ok(Self::default());
        }
        let resolver = context
            .image_resolver()
            .ok_or_else(|| eyre!("Image attachments require an image resolver"))?;
        stream::iter(images)
            .map(|(id, image)| async move {
                let url = encode(&image, resolver.resolve(&image).await?)?;
                Ok((id, (image, url)))
            })
            .buffered(CONCURRENT_IMAGE_READS)
            .try_collect()
            .await
            .map(Self)
    }

    pub fn data_url(&self, image: &ImageAttachment) -> Result<&str> {
        let (existing, url) = self
            .0
            .get(&image.id)
            .ok_or_else(|| eyre!("Image attachment {} was not resolved", image.id))?;
        ensure!(existing == image, "Conflicting image attachment metadata");
        Ok(url)
    }
}

#[cfg(test)]
mod tests;
