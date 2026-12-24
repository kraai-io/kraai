use std::borrow::Cow;

use color_eyre::Result;
use kraai_provider_core::ResolvedImages;
use kraai_types::{ContentPart, ConversationItem, MessageContent, ScriptCall};
use serde::Deserialize;

use crate::wire::{ImageUrl, RequestContent, RequestContentPart, RequestMessage};

pub fn normalize_chat_messages<'a>(
    history: &'a [Cow<'_, ConversationItem>],
    images: &'a ResolvedImages,
) -> Result<Vec<RequestMessage<'a>>> {
    let mut normalized = Vec::new();
    for message in history {
        match message.as_ref() {
            ConversationItem::Compaction { .. } => {}
            ConversationItem::System { text } => normalized.push(RequestMessage::System {
                content: RequestContent::Text(text.into()),
            }),
            ConversationItem::FileContext { text } => normalized.push(RequestMessage::User {
                content: RequestContent::Text(text.into()),
            }),
            ConversationItem::User { content } => normalized.push(RequestMessage::User {
                content: content_parts(content, images)?,
            }),
            ConversationItem::Assistant { items } => {
                let mut text: Vec<&str> = Vec::new();
                let mut reasoning = crate::reasoning::Reasoning::default();
                let mut tool_calls = Vec::new();
                for item in items {
                    match item {
                        kraai_types::AssistantItem::Reasoning { payload, .. } => {
                            reasoning.append(Deserialize::deserialize(payload)?)?;
                        }
                        kraai_types::AssistantItem::Text { text: value, .. } => text.push(value),
                        kraai_types::AssistantItem::ScriptCall(ScriptCall {
                            call_id,
                            name,
                            input,
                            arguments_error,
                            ..
                        }) => {
                            // Providers reject a request whose call arguments are not a JSON
                            // object, so a cut off or malformed call keeps its text as the input.
                            let replays_as_sent =
                                arguments_error.is_some()
                                    && serde_json::from_str::<
                                        serde_json::Map<String, serde_json::Value>,
                                    >(input)
                                    .is_ok();
                            let arguments = if replays_as_sent {
                                input.into()
                            } else {
                                serde_json::to_string(&kraai_provider_core::ScriptArguments {
                                    input: input.clone(),
                                })?
                                .into()
                            };
                            tool_calls.push(crate::wire::FunctionCall {
                                id: call_id,
                                kind: "function",
                                function: crate::wire::FunctionArguments { name, arguments },
                            });
                        }
                    }
                }
                if !text.is_empty() || !tool_calls.is_empty() {
                    normalized.push(RequestMessage::Assistant {
                        reasoning,
                        content: match text.as_slice() {
                            [] => None,
                            [text] => Some((*text).into()),
                            texts => Some(texts.join("\n\n").into()),
                        },
                        tool_calls,
                    });
                }
            }
            ConversationItem::ScriptResult {
                call_id, output, ..
            } => {
                normalized.push(RequestMessage::Tool {
                    tool_call_id: call_id,
                    content: RequestContent::Text(output.display_text()),
                });
            }
        }
    }
    Ok(normalized)
}

fn content_parts<'a>(
    content: &'a MessageContent,
    images: &'a ResolvedImages,
) -> Result<RequestContent<'a>> {
    if !content.has_images() {
        return Ok(RequestContent::Text(content.display_text()));
    }
    Ok(RequestContent::Parts(
        content
            .parts()
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => Ok(RequestContentPart::Text {
                    text: text.into(),
                    cache_control: None,
                }),
                ContentPart::Image { image } => Ok(RequestContentPart::ImageUrl {
                    image_url: ImageUrl {
                        url: images.data_url(image)?,
                    },
                }),
            })
            .collect::<Result<Vec<_>>>()?,
    ))
}

#[cfg(test)]
mod tests;
