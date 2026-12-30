use kraai_types::{AssistantItem, ConversationItem, MessageId, ModelId, ProviderId, SessionId};
use serde_json::json;

use super::{CompactionCheckpoint, SqliteCompactionStore};

#[test]
fn replacement_reasoning_must_come_from_the_current_provider_type() {
    let checkpoint = CompactionCheckpoint {
        covered_through: MessageId::new("boundary"),
        superseded_usage: Vec::new(),
        context_tokens: None,
        max_context: None,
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
    let session = SessionId::new("session");
    for (boundary, model) in [
        ("b", "model"),
        ("c", "model"),
        ("d", "other"),
        ("e", "model"),
    ] {
        store
            .save(
                &session,
                &CompactionCheckpoint {
                    covered_through: MessageId::new(boundary),
                    superseded_usage: Vec::new(),
                    context_tokens: None,
                    max_context: None,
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
                },
            )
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
            .compatible_checkpoints(&session, &boundaries, &provider, Some("type"), &model)
            .await
            .unwrap();
        let mut found: Vec<_> = found.keys().map(MessageId::as_str).collect();
        found.sort_unstable();
        assert_eq!(found, expected);
    }
}

#[tokio::test]
async fn upgrading_keeps_the_checkpoints_of_each_session() {
    let checkpoint = CompactionCheckpoint {
        covered_through: MessageId::new("boundary"),
        superseded_usage: Vec::new(),
        context_tokens: None,
        max_context: None,
        previous_boundary: None,
        replacement: vec![ConversationItem::User {
            content: "summary".into(),
        }],
        model_id: ModelId::new("model"),
        provider_id: ProviderId::new("provider"),
        prompt_version: 1,
        usage: None,
    };
    for (owner, found) in [
        ("session", vec!["session", "other"]),
        ("undone", vec!["session", "other", "undone"]),
        ("deleted", vec!["session", "other"]),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let connection =
            rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        connection
            .execute_batch(
                "INSERT INTO sessions(id, data, tip_id) VALUES
                     ('session', '{}', 'boundary'), ('other', '{}', 'reply'), ('undone', '{}', 'root');
                 INSERT INTO records(kind, id, data) VALUES
                     ('message', 'root', '{}'),
                     ('message', 'boundary', '{\"parent_id\":\"root\"}'),
                     ('message', 'reply', '{\"parent_id\":\"boundary\"}');",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO records(kind, id, session_id, data)
                 VALUES ('compaction', 'boundary', ?1, ?2)",
                [owner, &serde_json::to_string(&checkpoint).unwrap()],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 11).unwrap();
        drop(connection);

        for _ in 0..2 {
            let store = SqliteCompactionStore::new(directory.path());
            for session in ["session", "other", "undone", "deleted"] {
                let saved = store
                    .get(&SessionId::new(session), &checkpoint.covered_through)
                    .await
                    .unwrap();
                let expected = found.contains(&session).then_some(&checkpoint);
                assert_eq!(saved.as_ref(), expected, "{owner} {session}");
            }
        }
    }
}
