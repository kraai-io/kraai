use super::*;
use crate::{AppendMessageRequest, Persistence, SessionStore, StreamDelta};
use kraai_types::{
    AssistantPhase, ConversationItem, MessageGeneration, MessageStatus, ModelId, ProviderId,
    StreamId, TokenUsage,
};
use rusqlite::Connection;
use std::sync::atomic::Ordering;

fn text(value: &str) -> StreamDelta {
    StreamDelta::Text {
        index: 0,
        phase: AssistantPhase::FinalAnswer,
        text: value.into(),
    }
}

async fn start(path: &Path) -> (Persistence, Message) {
    let writer = Persistence::open(path).await.unwrap();
    let session = crate::tests::session("chat");
    writer.sessions().save(&session).await.unwrap();
    let message = writer
        .conversations()
        .append_message(AppendMessageRequest {
            session_id: session.id,
            content: ConversationItem::Assistant { items: Vec::new() },
            status: MessageStatus::Streaming {
                stream_id: StreamId::new("stream"),
            },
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
            title_if_first_message: None,
        })
        .await
        .unwrap()
        .message;
    (writer, message)
}

async fn check(reader: &SqliteMessageStore, message: &Message, replayed: usize) {
    let snapshot = reader
        .read_conversation(&SessionId::new("chat"), 1)
        .await
        .unwrap()
        .unwrap();
    let warm = snapshot.history.get(&message.id).unwrap();
    let cold = reader.get(&message.id).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(warm).unwrap(),
        serde_json::to_value(cold).unwrap()
    );
    assert_eq!(reader.streams.replayed.swap(0, Ordering::Relaxed), replayed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_saves_keep_their_place_between_stream_deltas() {
    let directory = tempfile::tempdir().unwrap();
    let (writer, mut message) = start(directory.path()).await;
    let mut session = writer
        .sessions()
        .get(&SessionId::new("chat"))
        .await
        .unwrap()
        .unwrap();
    message.parent_id = session.tip_id.take();
    message.id = MessageId::new("next");
    session.tip_id = Some(message.id.clone());
    let prefix = "x".repeat(128 * 1024);
    text(&prefix).apply(&mut message).unwrap();

    let messages = writer.messages();
    let before = [text("before")];
    let after = [text("after")];
    let (linked, first, saved, second) = tokio::join!(
        biased;
        messages.save_linked(LinkRequest {
            messages: std::slice::from_ref(&message),
            session: &session,
            expected_tip: message.parent_id.as_ref(),
            consumed_queue_through: None,
        }),
        messages.append_stream_deltas(&message.id, 0, &before),
        messages.save(&message),
        messages.append_stream_deltas(&message.id, 0, &after),
    );
    assert_eq!(linked.unwrap(), Some(true));
    first.unwrap();
    saved.unwrap();
    second.unwrap();
    let stored = messages.get(&message.id).await.unwrap().unwrap();
    assert_eq!(stored.display_text().strip_prefix(&prefix), Some("after"));
}

#[tokio::test]
async fn shared_tip_updates_require_ownership_and_publish_one_revision() {
    let directory = tempfile::tempdir().unwrap();
    let (writer, mut message) = start(directory.path()).await;
    let id = SessionId::new("chat");
    let observer = Persistence::open(directory.path()).await.unwrap();
    writer.sessions().claim_turn(&id).await.unwrap();
    let revision = async || {
        observer
            .sessions()
            .observe(&id)
            .await
            .unwrap()
            .unwrap()
            .revision
    };
    let before = revision().await;
    text("complete").apply(&mut message).unwrap();
    assert!(observer.messages().save(&message).await.is_err());
    assert_eq!(revision().await, before);
    writer.messages().save(&message).await.unwrap();
    assert_eq!(revision().await, before + 1);
    assert_eq!(
        observer
            .messages()
            .get(&message.id)
            .await
            .unwrap()
            .unwrap()
            .display_text(),
        "complete"
    );
}

#[tokio::test]
async fn a_linked_batch_rolls_back_when_an_id_conflicts_with_replayed_content() {
    for exclusive in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let (writer, message) = start(directory.path()).await;
        if exclusive {
            writer.sessions().sqlite_database().close().await.unwrap();
            let writer = Persistence::open_exclusive(directory.path()).await.unwrap();
            conflicting_batch(&writer, message).await;
        } else {
            conflicting_batch(&writer, message).await;
        }
    }
}

async fn conflicting_batch(writer: &Persistence, message: Message) {
    let messages = writer.messages();
    messages
        .append_stream_deltas(&message.id, 0, &[text("streamed")])
        .await
        .unwrap();
    let session = writer
        .sessions()
        .get(&SessionId::new("chat"))
        .await
        .unwrap()
        .unwrap();
    let mut new = message.clone();
    new.id = MessageId::new("new");
    new.parent_id = Some(message.id.clone());
    let error = messages
        .save_linked(LinkRequest {
            messages: &[new.clone(), message.clone()],
            session: &session,
            expected_tip: Some(&message.id),
            consumed_queue_through: None,
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Message ID reused"));
    assert!(!messages.exists(&new.id).await.unwrap());
    let stored = messages.get(&message.id).await.unwrap().unwrap();
    assert_eq!(stored.display_text(), "streamed");
}

#[tokio::test]
async fn snapshots_replay_only_new_deltas_across_retries_resets_and_owner_changes() {
    let directory = tempfile::tempdir().unwrap();
    let (writer, message) = start(directory.path()).await;
    let reader = SqliteMessageStore::new(directory.path());
    let session = SessionId::new("chat");
    writer.sessions().claim_turn(&session).await.unwrap();
    let deltas = vec![text("a"); 128];
    let messages = writer.messages();
    messages
        .append_stream_deltas(&message.id, 0, &deltas)
        .await
        .unwrap();
    check(&reader, &message, 128).await;
    let revision = writer
        .sessions()
        .observe(&session)
        .await
        .unwrap()
        .unwrap()
        .revision;
    messages
        .append_stream_deltas(&message.id, 0, &deltas)
        .await
        .unwrap();
    assert_eq!(
        writer
            .sessions()
            .observe(&session)
            .await
            .unwrap()
            .unwrap()
            .revision,
        revision
    );
    check(&reader, &message, 0).await;
    messages
        .append_stream_deltas(&message.id, 127, &[text("a"), text("b")])
        .await
        .unwrap();
    check(&reader, &message, 1).await;
    writer.sessions().release_turn(&session).await.unwrap();

    let next = Persistence::open(directory.path()).await.unwrap();
    next.sessions().claim_turn(&session).await.unwrap();
    next.messages()
        .append_stream_deltas(
            &message.id,
            129,
            &[
                StreamDelta::Reset,
                text("retry"),
                StreamDelta::Usage {
                    usage: TokenUsage {
                        output_tokens: 7,
                        ..Default::default()
                    },
                    request_digest: Some(9),
                    dropped_reasoning: Vec::new(),
                },
            ],
        )
        .await
        .unwrap();
    let snapshot = reader
        .read_conversation(&session, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        snapshot
            .older
            .first()
            .unwrap()
            .generation
            .as_ref()
            .unwrap()
            .request_digest,
        Some(9)
    );
    assert_eq!(reader.streams.replayed.swap(0, Ordering::Relaxed), 3);
    check(&reader, &message, 0).await;

    next.messages().save(&message).await.unwrap();
    next.messages()
        .append_stream_deltas(&message.id, 0, &[text("replacement")])
        .await
        .unwrap();
    check(&reader, &message, 1).await;
}

#[tokio::test]
async fn replacing_a_base_or_any_part_of_a_prefix_forces_full_replay() {
    let directory = tempfile::tempdir().unwrap();
    let (writer, mut message) = start(directory.path()).await;
    let reader = SqliteMessageStore::new(directory.path());
    let foreign = Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let append = |sequence: i64, value: &str| {
        foreign.execute(
            "INSERT OR REPLACE INTO stream_deltas(message_id, sequence, data) VALUES (?1, ?2, ?3)",
            rusqlite::params![message.id.as_str(), sequence, serde_json::to_string(&text(value)).unwrap()],
        ).unwrap();
    };
    append(0, "a");
    append(2, "c");
    check(&reader, &message, 2).await;
    append(1, "b");
    check(&reader, &message, 3).await;
    append(0, "replacement");
    check(&reader, &message, 3).await;
    message.agent_profile_id = Some("other".to_owned());
    foreign
        .execute(
            "UPDATE records SET data = ?1 WHERE kind = 'message'",
            [serde_json::to_string(&message).unwrap()],
        )
        .unwrap();
    check(&reader, &message, 3).await;
    foreign
        .execute_batch(
            "DELETE FROM stream_deltas;
         CREATE TEMP TABLE copy AS SELECT * FROM records WHERE kind = 'message';
         DELETE FROM records WHERE kind = 'message';
         INSERT INTO records SELECT * FROM copy;",
        )
        .unwrap();
    for sequence in 0..3 {
        append(sequence, "new");
    }
    check(&reader, &message, 3).await;
    foreign
        .execute(
            "UPDATE stream_deltas SET data = 'invalid' WHERE sequence = 1",
            [],
        )
        .unwrap();
    assert!(
        reader
            .read_conversation(&SessionId::new("chat"), 1)
            .await
            .is_err()
    );
    reader.streams.replayed.store(0, Ordering::Relaxed);
    message.status = MessageStatus::Complete;
    writer.messages().save(&message).await.unwrap();
    check(&reader, &message, 0).await;
}

#[tokio::test]
async fn an_older_read_transaction_cannot_reuse_a_newer_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let (writer, message) = start(directory.path()).await;
    let reader = SqliteMessageStore::new(directory.path());
    writer
        .messages()
        .append_stream_deltas(&message.id, 0, &[text("first")])
        .await
        .unwrap();
    let mut connection = Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let behind = connection.transaction().unwrap();
    let read = |cache: Option<&StreamCache>| {
        read_message(&behind, message.id.as_str(), cache)
            .unwrap()
            .unwrap()
    };
    let original = read(None);
    writer
        .messages()
        .append_stream_deltas(&message.id, 1, &[text("second")])
        .await
        .unwrap();
    check(&reader, &message, 2).await;
    assert_eq!(read(Some(&reader.streams)).content, original.content);
    let current = reader
        .read_conversation(&SessionId::new("chat"), 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        current.history.get(&message.id).unwrap().display_text(),
        "firstsecond"
    );
}

#[tokio::test]
async fn existing_streams_get_a_prefix_on_upgrade() {
    let directory = tempfile::tempdir().unwrap();
    let (writer, message) = start(directory.path()).await;
    writer
        .messages()
        .append_stream_deltas(&message.id, 0, &[text("existing")])
        .await
        .unwrap();
    writer.sessions().sqlite_database().close().await.unwrap();
    Connection::open(directory.path().join("kraai.sqlite3"))
        .unwrap()
        .execute_batch(
            "DROP TRIGGER stream_insert;
         DROP TRIGGER stream_update;
         DROP TRIGGER stream_delete;
         DROP TABLE stream_prefixes;
         PRAGMA user_version = 9;",
        )
        .unwrap();
    let reader = SqliteMessageStore::new(directory.path());
    check(&reader, &message, 1).await;
    check(&reader, &message, 0).await;
    reader
        .append_stream_deltas(&message.id, 1, &[text("new")])
        .await
        .unwrap();
    check(&reader, &message, 1).await;
}

#[tokio::test]
async fn exclusive_appends_count_every_record_and_tip_updates_clear_older_deltas() {
    let directory = tempfile::tempdir().unwrap();
    let store = Persistence::open_exclusive(directory.path()).await.unwrap();
    let seed = crate::tests::session("chat");
    let id = &seed.id;
    store.sessions().save(&seed).await.unwrap();
    let revision = async || {
        store
            .sessions()
            .observe(id)
            .await
            .unwrap()
            .unwrap()
            .revision
    };
    let before = revision().await;
    let messages = (0..3)
        .map(|index| crate::NewMessage {
            id: MessageId::new(format!("m{index}")),
            content: ConversationItem::Assistant { items: Vec::new() },
            status: MessageStatus::Streaming {
                stream_id: StreamId::new("stream"),
            },
            agent_profile_id: None,
            generation: None,
        })
        .collect();
    let mut batch = store
        .conversations()
        .append_messages(id, None, messages, None, None)
        .await
        .unwrap();
    assert_eq!(revision().await, before + 4);
    let mut tip = batch.messages.pop().unwrap();
    store
        .messages()
        .append_stream_deltas(&tip.id, 0, &[text("partial")])
        .await
        .unwrap();
    let before = revision().await;
    text("new").apply(&mut tip).unwrap();
    store.messages().save(&tip).await.unwrap();
    assert_eq!(revision().await, before + 1);
    let saved = store.messages().get(&tip.id).await.unwrap().unwrap();
    assert_eq!(saved.display_text(), "new");
}
