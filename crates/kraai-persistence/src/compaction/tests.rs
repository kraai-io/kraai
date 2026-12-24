use kraai_types::{AssistantItem, ConversationItem, MessageId, ModelId, ProviderId};
use serde_json::json;

use super::{CompactionCheckpoint, SqliteCompactionStore};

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

#[tokio::test]
async fn only_checkpoints_of_the_given_boundaries_are_found() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteCompactionStore::new(directory.path());
    let (provider, model) = (ProviderId::new("provider"), ModelId::new("model"));
    for (boundary, model) in [
        ("b", "model"),
        ("c", "model"),
        ("d", "other"),
        ("e", "model"),
    ] {
        store
            .save(&CompactionCheckpoint {
                covered_through: MessageId::new(boundary),
                superseded_usage: Vec::new(),
                previous_boundary: None,
                replacement: vec![ConversationItem::Compaction {
                    provider_id: provider.clone(),
                    provider_type: "type".into(),
                    payload: json!({}),
                }],
                model_id: ModelId::new(model),
                provider_id: provider.clone(),
                prompt_version: 1,
                usage: None,
            })
            .await
            .unwrap();
    }
    for (boundaries, expected) in [
        (vec!["e", "d", "b", "a"], vec!["b", "e"]),
        (vec!["f", "d", "a"], vec![]),
        (vec!["c"], vec!["c"]),
        (vec![], vec![]),
    ] {
        let boundaries: Vec<_> = boundaries.into_iter().map(MessageId::new).collect();
        let found = store
            .compatible_checkpoints(&boundaries, &provider, Some("type"), &model)
            .await
            .unwrap();
        let mut found: Vec<_> = found.keys().map(MessageId::as_str).collect();
        found.sort_unstable();
        assert_eq!(found, expected);
    }
}
