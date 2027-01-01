use std::sync::atomic::Ordering;

use kraai_types::{AssistantPhase, MessageGeneration, ModelId, ProviderId, StreamId, TokenUsage};

use super::*;
use crate::history::HistoryChain;

fn save(connection: &Connection, id: &str, status: MessageStatus) {
    let message = Message {
        id: MessageId::new(id),
        parent_id: None,
        content: ConversationItem::Assistant { items: Vec::new() },
        status,
        agent_profile_id: None,
        generation: Some(MessageGeneration {
            provider_id: ProviderId::new("provider"),
            model_id: ModelId::new("model"),
            options: Default::default(),
            max_context: None,
            usage: None,
            dropped_reasoning: Vec::new(),
            request_digest: None,
        }),
    };
    connection
        .execute(
            "INSERT OR REPLACE INTO records(kind, id, data) VALUES ('message', ?1, ?2)",
            params![id, serde_json::to_string(&message).unwrap()],
        )
        .unwrap();
}

fn text(value: impl Into<String>) -> StreamDelta {
    StreamDelta::Text {
        index: 0,
        phase: AssistantPhase::FinalAnswer,
        text: value.into(),
    }
}

fn write(connection: &Connection, id: &str, sequence: i64, delta: StreamDelta) {
    connection
        .execute(
            "INSERT OR REPLACE INTO stream_deltas(message_id, sequence, data) VALUES (?1, ?2, ?3)",
            params![id, sequence, serde_json::to_string(&delta).unwrap()],
        )
        .unwrap();
}

fn start_without_deltas(connection: &Connection, id: &str) {
    save(
        connection,
        id,
        MessageStatus::Streaming {
            stream_id: StreamId::new(id),
        },
    );
}

fn start(connection: &Connection, id: &str) {
    start_without_deltas(connection, id);
    write(connection, id, 0, text("first"));
}

fn check(connection: &Connection, id: &str, cache: &StreamCache, replayed: usize) {
    let warm = HistoryChain::new(connection, Some(MessageId::new(id)))
        .with_streams(cache)
        .messages(1)
        .unwrap()
        .pop()
        .unwrap();
    let cold = read_message(connection, id, None).unwrap().unwrap();
    assert_eq!(warm.content, cold.content);
    assert_eq!(warm.status, cold.status);
    assert_eq!(warm.generation, cold.generation);
    assert_eq!(cache.replayed.swap(0, Ordering::Relaxed), replayed);
}

#[test]
fn full_and_outline_reads_release_only_finished_prefixes() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(include_str!("../../schema.sql"))
        .unwrap();
    let cache = StreamCache::default();
    for id in ["full", "outline", "other"] {
        start(&connection, id);
        check(&connection, id, &cache, 1);
    }
    save(&connection, "full", MessageStatus::Complete);
    save(&connection, "outline", MessageStatus::Cancelled);
    check(&connection, "full", &cache, 0);
    assert_eq!(cache.lock().len(), 2);
    HistoryChain::new(&connection, Some(MessageId::new("outline")))
        .with_streams(&cache)
        .skip(1)
        .unwrap();
    assert_eq!(cache.lock().len(), 1);
    check(&connection, "other", &cache, 0);
}

#[test]
fn old_snapshots_cannot_reuse_or_replace_a_newer_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("streams.sqlite3");
    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("PRAGMA journal_mode = WAL").unwrap();
    writer
        .execute_batch(include_str!("../../schema.sql"))
        .unwrap();
    start_without_deltas(&writer, "stream");
    let cache = StreamCache::default();
    let mut first_reader = Connection::open(&path).unwrap();
    let unstamped = first_reader.transaction().unwrap();
    check(&unstamped, "stream", &cache, 0);

    write(&writer, "stream", 0, text("first"));
    let mut second_reader = Connection::open(path).unwrap();
    let old = second_reader.transaction().unwrap();
    check(&old, "stream", &cache, 1);
    check(&unstamped, "stream", &cache, 0);

    write(&writer, "stream", 1, text("second"));
    check(&writer, "stream", &cache, 1);
    check(&unstamped, "stream", &cache, 0);
    check(&writer, "stream", &cache, 0);
    check(&old, "stream", &cache, 1);
    check(&writer, "stream", &cache, 0);

    write(&writer, "stream", 0, text("replacement"));
    check(&writer, "stream", &cache, 2);
    assert_eq!(cache.lock().len(), 1);
    check(&old, "stream", &cache, 1);
    check(&writer, "stream", &cache, 0);

    write(&writer, "stream", 0, text("x".repeat(MAX_STREAM_BYTES)));
    check(&writer, "stream", &cache, 2);
    assert!(cache.lock().is_empty());
}

#[test]
fn reset_discards_content_but_not_usage_from_the_byte_limit() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(include_str!("../../schema.sql"))
        .unwrap();
    let cache = StreamCache::default();
    start(&connection, "stream");
    let usage = StreamDelta::Usage {
        usage: TokenUsage {
            output_tokens: 7,
            ..Default::default()
        },
        request_digest: Some(9),
        dropped_reasoning: Vec::new(),
    };
    let usage_bytes = serde_json::to_string(&usage).unwrap().len();
    write(&connection, "stream", 1, usage);
    check(&connection, "stream", &cache, 2);
    write(&connection, "stream", 2, text("x".repeat(MAX_STREAM_BYTES)));
    write(&connection, "stream", 3, StreamDelta::Reset);
    check(&connection, "stream", &cache, 2);
    let base_bytes = {
        let entries = cache.lock();
        let prefix = entries.front().unwrap();
        assert_eq!(prefix.usage_bytes, usage_bytes);
        assert!(matches!(
            &prefix.message.content,
            ConversationItem::Assistant { items } if items.capacity() == 0
        ));
        let bytes = prefix.base.len();
        drop(entries);
        bytes
    };
    let overhead = serde_json::to_string(&text("")).unwrap().len();
    write(
        &connection,
        "stream",
        4,
        text("x".repeat(MAX_STREAM_BYTES - base_bytes - overhead)),
    );
    check(&connection, "stream", &cache, 1);
    assert!(cache.lock().is_empty());
}
