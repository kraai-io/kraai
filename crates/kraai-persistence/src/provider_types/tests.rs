use kraai_types::{AssistantItem, ConversationItem, Message};
use rusqlite::params;
use serde_json::{Value, json};

use crate::database::{Database, SCHEMA_VERSION};
use crate::{CompactionCheckpoint, StreamDelta};

fn assistant(id: &str, provider: &str, payload: Value) -> Value {
    json!({
        "id": id,
        "parent_id": null,
        "content": {"type": "assistant", "items": [
            {"type": "reasoning", "provider_id": provider, "payload": payload},
            {"type": "text", "phase": "final_answer", "text": "done"},
        ]},
        "status": "Complete",
    })
}

fn checkpoint(boundary: &str, provider: &str) -> Value {
    json!({
        "covered_through": boundary,
        "previous_boundary": null,
        "replacement": [
            {"type": "user", "content": [{"type": "text", "text": "task"}]},
            {"type": "compaction", "provider_id": provider,
                "payload": {"type": "compaction", "encrypted_content": "e"}},
        ],
        "model_id": "model",
        "provider_id": provider,
        "prompt_version": 1,
        "usage": null,
    })
}

fn version_6_database(root: &std::path::Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
    connection
        .execute_batch(include_str!("../schema.sql"))
        .unwrap();
    connection.pragma_update(None, "user_version", 6).unwrap();
    let records = [
        (
            "message",
            "chat",
            assistant("chat", "gateway", json!({"reasoning_content": "thinking"})),
        ),
        (
            "message",
            "codex",
            assistant(
                "codex",
                "openai",
                json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "e"}),
            ),
        ),
        (
            "message",
            "responses",
            assistant(
                "responses",
                "openai",
                json!({"type": "reasoning", "id": "rs_2", "encrypted_content": "e"}),
            ),
        ),
        (
            "message",
            "claude",
            assistant(
                "claude",
                "anthropic",
                json!({"type": "thinking", "thinking": "t", "signature": "s"}),
            ),
        ),
        (
            "usage",
            "codex",
            json!({"message_id": "codex", "provider_id": "openai", "subscription": true}),
        ),
        (
            "usage",
            "responses",
            json!({"message_id": "responses", "provider_id": "openai", "subscription": false}),
        ),
        (
            "usage",
            "subscribed",
            json!({"message_id": "subscribed", "provider_id": "subscribed", "subscription": true}),
        ),
        ("compaction", "codex", checkpoint("codex", "openai")),
        (
            "compaction",
            "subscribed",
            checkpoint("subscribed", "subscribed"),
        ),
        (
            "compaction",
            "reasoning",
            json!({
                "covered_through": "chat",
                "previous_boundary": null,
                "replacement": [assistant("chat", "gateway", json!({"reasoning_content": "thinking"}))["content"]],
                "model_id": "model",
                "provider_id": "gateway",
                "prompt_version": 1,
                "usage": null,
            }),
        ),
    ];
    connection
        .execute(
            "INSERT INTO sessions(id, data) VALUES ('session', '{}')",
            [],
        )
        .unwrap();
    for (kind, id, data) in records {
        connection
            .execute(
                "INSERT INTO records(kind, id, session_id, data) VALUES (?1, ?2, 'session', ?3)",
                params![kind, id, data.to_string()],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO stream_deltas(message_id, sequence, data) VALUES ('streaming', 0, ?1)",
            [
                json!({"type": "item", "item": {"type": "reasoning", "provider_id": "claude",
                "payload": {"type": "redacted_thinking", "data": "d"}}})
                .to_string(),
            ],
        )
        .unwrap();
    connection
}

fn reasoning_type(item: &AssistantItem) -> &str {
    let AssistantItem::Reasoning { provider_type, .. } = item else {
        panic!("expected reasoning, got {item:?}");
    };
    provider_type
}

#[tokio::test]
async fn version_6_items_are_tagged_with_the_api_that_wrote_them() {
    let directory = tempfile::tempdir().unwrap();
    let connection = version_6_database(directory.path());
    Database::new(directory.path())
        .run(|_, _| Ok(()))
        .await
        .unwrap();

    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let record = |kind: &str, id: &str| -> String {
        connection
            .query_row(
                "SELECT data FROM records WHERE kind = ?1 AND id = ?2",
                [kind, id],
                |row| row.get(0),
            )
            .unwrap()
    };
    for (id, expected) in [
        ("chat", "openai-chat-completions"),
        ("codex", "openai-codex"),
        ("responses", "openai-responses"),
        ("claude", "anthropic-messages"),
    ] {
        let message: Message = serde_json::from_str(&record("message", id)).unwrap();
        let ConversationItem::Assistant { items } = &message.content else {
            panic!("expected an assistant message");
        };
        assert_eq!(reasoning_type(&items[0]), expected, "message {id}");
    }

    for (id, expected) in [("codex", "unknown"), ("subscribed", "openai-codex")] {
        let checkpoint: CompactionCheckpoint =
            serde_json::from_str(&record("compaction", &format!("session:{id}"))).unwrap();
        let Some(ConversationItem::Compaction { provider_type, .. }) =
            checkpoint.replacement.last()
        else {
            panic!("expected a compaction item");
        };
        assert_eq!(provider_type, expected, "checkpoint {id}");
    }

    let checkpoint: CompactionCheckpoint =
        serde_json::from_str(&record("compaction", "session:reasoning")).unwrap();
    let Some(ConversationItem::Assistant { items }) = checkpoint.replacement.first() else {
        panic!("expected an assistant item");
    };
    assert_eq!(reasoning_type(&items[0]), "openai-chat-completions");

    let delta: String = connection
        .query_row("SELECT data FROM stream_deltas", [], |row| row.get(0))
        .unwrap();
    let StreamDelta::Item { item } = serde_json::from_str(&delta).unwrap() else {
        panic!("expected an item delta");
    };
    assert_eq!(reasoning_type(&item), "anthropic-messages");
}
