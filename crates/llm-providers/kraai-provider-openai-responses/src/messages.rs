use std::borrow::Cow;

use color_eyre::Result;
use kraai_provider_core::ResolvedImages;
use kraai_types::{
    AssistantItem, AssistantPhase, ContentPart, ConversationItem, MessageContent, ScriptCall,
    ToolCallId,
};
use serde::Serialize;

#[derive(Serialize)]
#[serde(untagged)]
pub enum ResponsesRequestItem<'a> {
    Reasoning(&'a serde_json::Value),
    Compaction(&'a serde_json::Value),
    Message(ResponsesRequestMessage<'a>),
    CustomToolCall(ResponsesCustomToolCall<'a>),
    CustomToolCallOutput(ResponsesCustomToolCallOutput<'a>),
}

#[derive(Serialize)]
pub struct ResponsesRequestMessage<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    role: &'static str,
    content: Vec<MessageContentItem<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum MessageContentItem<'a> {
    #[serde(rename = "input_text")]
    InputText { text: &'a str },
    #[serde(rename = "output_text")]
    OutputText { text: &'a str },
    #[serde(rename = "input_image")]
    Image { image_url: &'a str },
}

#[derive(Serialize)]
pub struct ResponsesCustomToolCall<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    call_id: &'a ToolCallId,
    name: &'a str,
    input: &'a str,
}

#[derive(Serialize)]
pub struct ResponsesCustomToolCallOutput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    call_id: &'a ToolCallId,
    output: Cow<'a, str>,
}

pub fn normalize_conversation<'a>(
    history: &'a [Cow<'_, ConversationItem>],
    images: &'a ResolvedImages,
) -> Result<Vec<ResponsesRequestItem<'a>>> {
    let mut input = Vec::new();

    for message in history {
        match message.as_ref() {
            ConversationItem::Compaction { payload, .. } => {
                input.push(ResponsesRequestItem::Compaction(payload));
            }
            ConversationItem::System { text } => {
                input.push(ResponsesRequestItem::Message(text_message(
                    "developer",
                    "input_text",
                    text,
                    None,
                )));
            }
            ConversationItem::FileContext { text } => {
                input.push(ResponsesRequestItem::Message(text_message(
                    "user",
                    "input_text",
                    text,
                    None,
                )));
            }
            ConversationItem::User { content } => {
                input.push(ResponsesRequestItem::Message(content_message(
                    content, images,
                )?));
            }
            ConversationItem::Assistant { items } => {
                for item in items {
                    match item {
                        AssistantItem::Reasoning { payload, .. } => {
                            input.push(ResponsesRequestItem::Reasoning(payload));
                        }
                        AssistantItem::Text { phase, text } => {
                            input.push(ResponsesRequestItem::Message(text_message(
                                "assistant",
                                "output_text",
                                text,
                                Some(phase_to_wire(*phase)),
                            )));
                        }
                        AssistantItem::ScriptCall(ScriptCall {
                            call_id,
                            name,
                            input: tool_input,
                            ..
                        }) => input.push(ResponsesRequestItem::CustomToolCall(
                            ResponsesCustomToolCall {
                                kind: "custom_tool_call",
                                call_id,
                                name,
                                input: tool_input,
                            },
                        )),
                    }
                }
            }
            ConversationItem::ScriptResult {
                call_id, output, ..
            } => {
                input.push(ResponsesRequestItem::CustomToolCallOutput(
                    ResponsesCustomToolCallOutput {
                        kind: "custom_tool_call_output",
                        call_id,
                        output: output.display_text(),
                    },
                ));
            }
        }
    }

    Ok(input)
}

fn text_message<'a>(
    role: &'static str,
    content_kind: &'static str,
    text: &'a str,
    phase: Option<&'static str>,
) -> ResponsesRequestMessage<'a> {
    ResponsesRequestMessage {
        kind: "message",
        role,
        content: vec![if content_kind == "output_text" {
            MessageContentItem::OutputText { text }
        } else {
            MessageContentItem::InputText { text }
        }],
        phase,
    }
}

fn content_message<'a>(
    content: &'a MessageContent,
    images: &'a ResolvedImages,
) -> Result<ResponsesRequestMessage<'a>> {
    let parts = content
        .parts()
        .iter()
        .map(|part| match part {
            ContentPart::Text { text } => Ok(MessageContentItem::InputText { text }),
            ContentPart::Image { image } => Ok(MessageContentItem::Image {
                image_url: images.data_url(image)?,
            }),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(ResponsesRequestMessage {
        kind: "message",
        role: "user",
        content: parts,
        phase: None,
    })
}

fn phase_to_wire(phase: AssistantPhase) -> &'static str {
    match phase {
        AssistantPhase::Commentary => "commentary",
        AssistantPhase::FinalAnswer => "final_answer",
    }
}

#[cfg(test)]
mod tests;
