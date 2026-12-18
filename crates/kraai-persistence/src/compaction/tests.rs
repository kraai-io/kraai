use kraai_types::{AssistantItem, ConversationItem, MessageId, ModelId, ProviderId};
use serde_json::json;

use super::CompactionCheckpoint;

#[test]
fn replacement_reasoning_must_come_from_the_current_provider_type() {
    let checkpoint = CompactionCheckpoint {
        covered_through: MessageId::new("boundary"),
        superseded_usage: Vec::new(),
        previous_boundary: None,
        replacement: vec![ConversationItem::Assistant {
            items: vec![AssistantItem::Reasoning {
                provider_id: ProviderId::new("gateway"),
                provider_type: "openai-chat-completions".into(),
                payload: json!({"reasoning_content": "thinking"}),
            }],
        }],
        model_id: ModelId::new("model"),
        provider_id: ProviderId::new("gateway"),
        prompt_version: 1,
        usage: None,
    };
    let (gateway, model) = (ProviderId::new("gateway"), ModelId::new("other-model"));

    assert!(checkpoint.compatible_with(&gateway, Some("openai-chat-completions"), &model));
    assert!(!checkpoint.compatible_with(&gateway, Some("openai-responses"), &model));
    assert!(!checkpoint.compatible_with(
        &ProviderId::new("other"),
        Some("openai-chat-completions"),
        &model
    ));
}
