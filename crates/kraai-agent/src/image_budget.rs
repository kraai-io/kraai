use std::collections::{BTreeMap, VecDeque};

use kraai_provider_core::{ImageLimits, ProviderRequest};
use kraai_types::{ContentPart, ConversationItem, MessageContent};

struct Shown {
    item: usize,
    part: usize,
    bytes: u64,
}

/// Replaces the oldest images with references once the request goes over `limits`, down to half
/// of them so the provider's prompt cache breaks once per batch and not on every new image.
/// Returns the items it changed.
///
/// What goes depends only on the images up to that point, so later requests repeat it exactly.
pub(crate) fn omit_old_images(request: &mut ProviderRequest, limits: ImageLimits) -> Vec<usize> {
    let mut shown = VecDeque::new();
    let mut bytes = 0_u64;
    let mut omitted = BTreeMap::<usize, Vec<usize>>::new();
    for (item, message) in request.messages.iter().enumerate() {
        let parts = image_content(message).map_or(&[][..], MessageContent::parts);
        for (part, content) in parts.iter().enumerate() {
            let ContentPart::Image { image } = content else {
                continue;
            };
            let added = limits.sent_bytes(image);
            if added > limits.bytes {
                omitted.entry(item).or_default().push(part);
                continue;
            }
            if shown.len() >= limits.count || bytes.saturating_add(added) > limits.bytes {
                while (shown.len() > limits.count / 2
                    || bytes > limits.bytes / 2
                    || bytes.saturating_add(added) > limits.bytes)
                    && let Some(Shown {
                        item,
                        part,
                        bytes: removed,
                    }) = shown.pop_front()
                {
                    bytes = bytes.saturating_sub(removed);
                    omitted.entry(item).or_default().push(part);
                }
            }
            bytes = bytes.saturating_add(added);
            shown.push_back(Shown {
                item,
                part,
                bytes: added,
            });
        }
    }
    for (&index, parts) in &omitted {
        let Some(message) = request.messages.get_mut(index) else {
            continue;
        };
        let mut item = ConversationItem::clone(message);
        if let ConversationItem::User { content }
        | ConversationItem::ScriptResult {
            output: content, ..
        } = &mut item
        {
            for part in parts {
                if let Some(part) = content.0.get_mut(*part)
                    && let ContentPart::Image { image } = part
                {
                    *part = ContentPart::omitted_image(image);
                }
            }
        }
        *message = item.into();
    }
    omitted.into_keys().collect()
}

fn image_content(item: &ConversationItem) -> Option<&MessageContent> {
    match item {
        ConversationItem::User { content } => Some(content),
        ConversationItem::ScriptResult { output, .. } => Some(output),
        ConversationItem::FileContext { .. }
        | ConversationItem::Compaction { .. }
        | ConversationItem::System { .. }
        | ConversationItem::Assistant { .. } => None,
    }
}

#[cfg(test)]
mod tests;
