use std::borrow::Borrow;

use color_eyre::eyre::{Result, eyre};
use kraai_provider_core::{ResolvedImages, ScriptArguments};
use kraai_types::{AssistantItem, ContentPart, ConversationItem, MessageContent, ProviderId};
use serde_json::{Map, Value, json};

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Conversation {
    pub system: Vec<Value>,
    pub messages: Vec<Value>,
    pub has_compaction: bool,
    pub has_tool_history: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
    System,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
        }
    }
}

pub(crate) fn normalize_conversation(
    items: &[impl Borrow<ConversationItem>],
    provider_id: &ProviderId,
    images: &ResolvedImages,
) -> Result<Conversation> {
    let mut conversation = Conversation::default();
    let mut compactions = Vec::new();
    let mut turns: Vec<(Role, Vec<Value>)> = Vec::new();
    let mut leading = true;
    for item in kraai_provider_core::prepare_history(
        items,
        provider_id,
        <crate::AnthropicFactory as kraai_provider_core::ProviderFactory>::TYPE_ID,
    ) {
        let item = item.as_ref();
        if leading && let ConversationItem::System { text } = item {
            conversation.system.push(text_block(text));
            continue;
        }
        leading = false;
        match item {
            ConversationItem::Compaction { payload, .. } => compactions.push(payload.clone()),
            ConversationItem::System { text } => turns.push((Role::System, vec![text_block(text)])),
            ConversationItem::FileContext { text } => {
                push(&mut turns, Role::User, [text_block(text)]);
            }
            ConversationItem::User { content } => {
                push(&mut turns, Role::User, content_blocks(content, images)?);
            }
            ConversationItem::Assistant { items } => {
                let mut blocks = Vec::new();
                for item in items {
                    match item {
                        AssistantItem::Reasoning { payload, .. } => blocks.push(payload.clone()),
                        AssistantItem::Text { text, .. } if text.is_empty() => {}
                        AssistantItem::Text { text, .. } => blocks.push(text_block(text)),
                        AssistantItem::ScriptCall(call) => {
                            conversation.has_tool_history = true;
                            let input =
                                replayed_input(call.input.clone(), call.arguments_error.is_some())?;
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": call.call_id,
                                "name": call.name,
                                "input": input,
                            }));
                        }
                    }
                }
                push(&mut turns, Role::Assistant, blocks);
            }
            ConversationItem::ScriptResult {
                call_id, output, ..
            } => {
                conversation.has_tool_history = true;
                push(
                    &mut turns,
                    Role::User,
                    [json!({
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": output.display_text(),
                    })],
                );
            }
        }
    }
    conversation.has_compaction = !compactions.is_empty();
    if !compactions.is_empty() {
        turns.insert(0, (Role::Assistant, compactions));
    }
    conversation.messages = turns
        .into_iter()
        .map(|(role, mut content)| {
            let content = match role {
                Role::System => Value::String(
                    content
                        .iter()
                        .filter_map(|block| block.get("text").and_then(Value::as_str))
                        .collect(),
                ),
                Role::User => {
                    content.sort_by_key(|block| {
                        block.get("type").and_then(Value::as_str) != Some("tool_result")
                    });
                    Value::Array(content)
                }
                Role::Assistant => Value::Array(content),
            };
            Value::Object(Map::from_iter([
                ("role".into(), Value::from(role.name())),
                ("content".into(), content),
            ]))
        })
        .collect();
    Ok(conversation)
}

fn push(turns: &mut Vec<(Role, Vec<Value>)>, role: Role, blocks: impl IntoIterator<Item = Value>) {
    let mut blocks = blocks.into_iter().peekable();
    if blocks.peek().is_none() {
        return;
    }
    match turns.last_mut() {
        Some((last, content)) if *last == role && role != Role::System => content.extend(blocks),
        _ => turns.push((role, blocks.collect())),
    }
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn content_blocks(content: &MessageContent, images: &ResolvedImages) -> Result<Vec<Value>> {
    content
        .parts()
        .iter()
        .filter(|part| !matches!(part, ContentPart::Text { text } if text.is_empty()))
        .map(|part| match part {
            ContentPart::Text { text } => Ok(text_block(text)),
            ContentPart::Image { image } => {
                let url = images.data_url(image)?;
                let (media_type, data) = url
                    .strip_prefix("data:")
                    .and_then(|rest| rest.split_once(";base64,"))
                    .ok_or_else(|| {
                        eyre!("Image attachment {} is not a base64 data URL", image.id)
                    })?;
                Ok(json!({
                    "type": "image",
                    "source": {"type": "base64", "media_type": media_type, "data": data},
                }))
            }
        })
        .collect()
}

/// The API rejects a `tool_use` whose input is not an object, so a malformed call that is still a
/// JSON object replays as sent and anything else replays as the script text.
fn replayed_input(input: String, malformed: bool) -> Result<Value> {
    if malformed && let Ok(object) = serde_json::from_str::<Map<String, Value>>(&input) {
        return Ok(Value::Object(object));
    }
    Ok(serde_json::to_value(ScriptArguments { input })?)
}

#[cfg(test)]
mod tests;
