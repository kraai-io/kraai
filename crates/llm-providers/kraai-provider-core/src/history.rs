use std::borrow::{Borrow, Cow};

use kraai_types::{AssistantItem, ConversationItem, ProviderId};

use crate::images::script_result_images;

pub fn prepare_history<'a, T: Borrow<ConversationItem> + 'a>(
    messages: impl IntoIterator<Item = &'a T>,
    provider_id: &ProviderId,
    provider_type: &'static str,
) -> impl Iterator<Item = Cow<'a, ConversationItem>> {
    let provider_id = provider_id.clone();
    messages
        .into_iter()
        .flat_map(move |message| {
            let message = message.borrow();
            let foreign = |source: &ProviderId, source_type: &str| {
                *source != provider_id || source_type != provider_type
            };
            match message {
                ConversationItem::Compaction {
                    provider_id: source,
                    provider_type: source_type,
                    ..
                } if foreign(source, source_type) => [None, None],
                ConversationItem::Assistant { items } => {
                    let replayed = |item: &AssistantItem| match item {
                        AssistantItem::Reasoning {
                            provider_id: source,
                            provider_type: source_type,
                            ..
                        } => !foreign(source, source_type),
                        AssistantItem::Text { .. } | AssistantItem::ScriptCall(_) => true,
                    };
                    let message = if items.iter().all(replayed) {
                        Cow::Borrowed(message)
                    } else {
                        Cow::Owned(ConversationItem::Assistant {
                            items: items
                                .iter()
                                .filter(|item| replayed(item))
                                .cloned()
                                .collect(),
                        })
                    };
                    [Some(message), None]
                }
                ConversationItem::ScriptResult {
                    call_id,
                    output,
                    outcome,
                    abridged,
                } if output.has_images() => {
                    let result = ConversationItem::ScriptResult {
                        call_id: call_id.clone(),
                        output: output.display_text().into_owned().into(),
                        outcome: *outcome,
                        abridged: abridged.clone(),
                    };
                    let images = script_result_images(output.clone(), call_id)
                        .map(|content| Cow::Owned(ConversationItem::User { content }));
                    [Some(Cow::Owned(result)), images]
                }
                ConversationItem::FileContext { .. }
                | ConversationItem::Compaction { .. }
                | ConversationItem::System { .. }
                | ConversationItem::User { .. }
                | ConversationItem::ScriptResult { .. } => [Some(Cow::Borrowed(message)), None],
            }
        })
        .flatten()
}

#[cfg(test)]
mod tests;
