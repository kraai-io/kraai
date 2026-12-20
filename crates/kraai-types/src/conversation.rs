use crate::{ChatRole, MessageId, ProviderId, ToolCallId};
use kraai_execution_types::ImageAttachment;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export_to = "types.d.ts"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    Image { image: ImageAttachment },
}

impl ContentPart {
    pub fn omitted_image(image: &ImageAttachment) -> Self {
        Self::Text {
            text: format!(
                "[Image {} omitted from active context. Reopen with kraai-view-image --attachment {}]",
                image.id, image.id
            ),
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export_to = "types.d.ts"))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageContent(pub Vec<ContentPart>);

impl From<String> for MessageContent {
    fn from(text: String) -> Self {
        Self(vec![ContentPart::Text { text }])
    }
}

impl From<&str> for MessageContent {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

fn image_label(image: &ImageAttachment) -> String {
    format!("[Image {}: {}×{}]", image.id, image.width, image.height)
}

impl MessageContent {
    pub fn parts(&self) -> &[ContentPart] {
        &self.0
    }

    pub fn images(&self) -> impl Iterator<Item = &ImageAttachment> {
        self.0.iter().filter_map(|part| match part {
            ContentPart::Image { image } => Some(image),
            ContentPart::Text { .. } => None,
        })
    }

    pub fn image_labels(&self) -> impl Iterator<Item = String> {
        self.images().map(image_label)
    }

    pub fn has_images(&self) -> bool {
        self.images().next().is_some()
    }

    pub fn as_text(&self) -> Option<&str> {
        match self.0.as_slice() {
            [ContentPart::Text { text }] => Some(text),
            [] => Some(""),
            _ => None,
        }
    }

    pub fn display_text(&self) -> Cow<'_, str> {
        if let Some(text) = self.as_text() {
            return Cow::Borrowed(text);
        }
        Cow::Owned(
            self.0
                .iter()
                .map(|part| match part {
                    ContentPart::Text { text } => text.clone(),
                    ContentPart::Image { image } => image_label(image),
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    pub fn text_only(&self) -> Cow<'_, str> {
        if let Some(text) = self.as_text() {
            return Cow::Borrowed(text);
        }
        Cow::Owned(
            self.0
                .iter()
                .filter_map(|part| match part {
                    ContentPart::Text { text } => Some(text.as_str()),
                    ContentPart::Image { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    pub fn without_images(&self) -> Self {
        Self(
            self.0
                .iter()
                .map(|part| match part {
                    ContentPart::Text { .. } => part.clone(),
                    ContentPart::Image { image } => ContentPart::omitted_image(image),
                })
                .collect(),
        )
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export_to = "types.d.ts"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantPhase {
    Commentary,
    FinalAnswer,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export_to = "types.d.ts"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantItem {
    /// Opaque provider data, not display text.
    Reasoning {
        provider_id: ProviderId,
        provider_type: String,
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        payload: serde_json::Value,
    },
    Text {
        phase: AssistantPhase,
        text: String,
    },
    ScriptCall(ScriptCall),
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export_to = "types.d.ts"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptCall {
    pub call_id: ToolCallId,
    pub name: String,
    pub input: String,
    pub arguments_error: Option<String>,
    pub rewrite: Option<ScriptRewrite>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export_to = "types.d.ts"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRewrite {
    pub original: String,
    pub changes: Vec<String>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export_to = "types.d.ts"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConversationItem {
    FileContext {
        text: String,
    },
    Compaction {
        provider_id: ProviderId,
        provider_type: String,
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        payload: serde_json::Value,
    },
    System {
        text: String,
    },
    User {
        content: MessageContent,
    },
    Assistant {
        items: Vec<AssistantItem>,
    },
    ScriptResult {
        call_id: ToolCallId,
        output: MessageContent,
        outcome: kraai_execution_types::ScriptExecutionOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typescript", ts(optional))]
        abridged: Option<AbridgedOutput>,
    },
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export_to = "types.d.ts"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbridgedOutput {
    pub text: String,
    pub references: Vec<MessageId>,
    #[serde(default)]
    pub reminder: bool,
}

impl ConversationItem {
    pub fn role(&self) -> ChatRole {
        match self {
            Self::System { .. } => ChatRole::System,
            Self::User { .. } | Self::FileContext { .. } => ChatRole::User,
            Self::Assistant { .. } | Self::Compaction { .. } => ChatRole::Assistant,
            Self::ScriptResult { .. } => ChatRole::ToolCallResult,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::System { text } | Self::FileContext { text } => Some(text),
            Self::User { content } => content.as_text(),
            Self::Assistant { .. } | Self::ScriptResult { .. } | Self::Compaction { .. } => None,
        }
    }

    pub fn assistant_items(&self) -> Option<&[AssistantItem]> {
        if let Self::Assistant { items } = self {
            Some(items)
        } else {
            None
        }
    }

    pub fn display_text(&self) -> Cow<'_, str> {
        match self {
            Self::Compaction { .. } => Cow::Borrowed(""),
            Self::System { text } | Self::FileContext { text } => Cow::Borrowed(text),
            Self::User { content } => content.display_text(),
            Self::Assistant { items } => render_assistant_items(items),
            Self::ScriptResult { output, .. } => output.display_text(),
        }
    }
}

fn render_assistant_items(items: &[AssistantItem]) -> Cow<'_, str> {
    let mut rendered = Cow::Borrowed("");
    for item in items {
        if matches!(item, AssistantItem::Reasoning { .. })
            || matches!(item, AssistantItem::Text { text, .. } if text.is_empty())
        {
            continue;
        }
        if !rendered.is_empty() {
            rendered.to_mut().push_str("\n\n");
        }
        match item {
            AssistantItem::Reasoning { .. } => {}
            AssistantItem::Text { text, .. } => {
                if rendered.is_empty() {
                    rendered = Cow::Borrowed(text);
                } else {
                    rendered.to_mut().push_str(text);
                }
            }
            AssistantItem::ScriptCall(ScriptCall { input, .. }) => {
                let rendered = rendered.to_mut();
                rendered.push_str("<tool_call>\n");
                rendered.push_str(input);
                rendered.push_str("\n</tool_call>");
            }
        }
    }
    rendered
}

#[cfg(test)]
mod tests;
