use sha2::{Digest, Sha256};

use super::*;

#[tokio::test]
async fn message_ids_do_not_load_message_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection.execute(
        "INSERT INTO records(kind, id, data) VALUES ('message', 'message', 'invalid JSON'), ('usage', 'usage', 'invalid JSON')",
        [],
    ).unwrap();
    assert!(
        persistence.messages().list_ids().await.unwrap()
            == std::collections::HashSet::from([MessageId::new("message")])
    );
    assert!(
        persistence
            .messages()
            .get(&MessageId::new("message"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn foreign_activity_reads_the_tip_status_without_replaying_stream_deltas() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open_persistence(directory.path()).await.unwrap();
    let observer = open_persistence(directory.path()).await.unwrap();
    let session = session("chat");
    owner.sessions().save(&session).await.unwrap();
    owner.sessions().claim_turn(&session.id).await.unwrap();
    let mut streaming = request("chat", "");
    streaming.content = ConversationItem::Assistant { items: Vec::new() };
    streaming.status = MessageStatus::Streaming {
        stream_id: kraai_types::StreamId::new("stream"),
    };
    let mut tip = owner
        .conversations()
        .append_message(streaming)
        .await
        .unwrap()
        .message;
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection
        .execute(
            "INSERT INTO stream_deltas(message_id, sequence, data) VALUES (?1, 0, 'invalid JSON')",
            [tip.id.as_str()],
        )
        .unwrap();
    assert!(observer.messages().get(&tip.id).await.is_err());

    let sessions = observer.sessions();
    let activity = sessions
        .foreign_activity_of(&session.id)
        .await
        .unwrap()
        .unwrap();
    assert!(activity.streaming);
    assert_eq!(
        sessions
            .foreign_session_activity()
            .await
            .unwrap()
            .get(&session.id),
        Some(&activity)
    );

    tip.status = MessageStatus::Complete;
    owner.messages().save(&tip).await.unwrap();
    let activity = sessions
        .foreign_activity_of(&session.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!activity.streaming);
}

#[tokio::test]
async fn database_creation_records_the_schema_version() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert!(version == database::SCHEMA_VERSION);
    let reopened = open_persistence(directory.path()).await.unwrap();
    assert!(
        reopened
            .sessions()
            .get(&SessionId::new("session"))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn version_3_context_records_migrate_to_open_and_close_mutations() {
    let directory = tempfile::tempdir().unwrap();
    open_persistence(directory.path())
        .await
        .unwrap()
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let document = r#"{"revision":"e2","pinned":[{"path":"/workspace/a","scope":{"kind":"host"},"opened_event":"e0"}],"events":[{"id":"e1","source":{"kind":"runtime","component":"test"},"mutations":[{"kind":"pin-file","path":"/workspace/b","scope":{"kind":"host"}}]},{"id":"e2","source":{"kind":"runtime","component":"test"},"mutations":[{"kind":"unpin-file","path":"/workspace/a","reason":null}]}]}"#;
    connection
        .execute(
            "INSERT INTO records(kind, id, session_id, data) VALUES ('context', 'session', 'session', ?1)",
            [document],
        )
        .unwrap();
    connection.pragma_update(None, "user_version", 3).unwrap();
    drop(connection);

    let persistence = open_persistence(directory.path()).await.unwrap();
    let document = persistence
        .context()
        .load(&SessionId::new("session"))
        .await
        .unwrap();
    assert_eq!(document.opened.len(), 1);
    assert_eq!(
        document
            .open_files()
            .into_iter()
            .map(|file| file.path)
            .collect::<Vec<_>>(),
        vec![PathBuf::from("/workspace/b")]
    );
}

#[tokio::test]
async fn an_open_database_upgraded_by_a_newer_build_rejects_reads_and_writes() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("existing"))
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection
        .pragma_update(None, "user_version", database::SCHEMA_VERSION + 1)
        .unwrap();

    let write = persistence.sessions().save(&session("added")).await;
    assert!(write.unwrap_err().to_string().contains("newer kraai"));
    let read = persistence
        .sessions()
        .get(&SessionId::new("existing"))
        .await;
    assert!(read.unwrap_err().to_string().contains("newer kraai"));
    let added: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = 'added'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(added == 0);
}

#[tokio::test]
async fn other_schema_versions_are_rejected_without_changing_the_database() {
    let current = database::SCHEMA_VERSION;
    for other in [1, 2, current + 1] {
        let directory = tempfile::tempdir().unwrap();
        let connection =
            rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
        connection
            .pragma_update(None, "user_version", other)
            .unwrap();
        assert!(open_persistence(directory.path()).await.is_err());
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert!(version == other);
        let tables: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(tables == 0);
    }
}

#[tokio::test]
async fn deletion_preserves_branched_history_and_removes_unlinked_messages() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("original"))
        .await
        .unwrap();
    let mut original_ids = Vec::new();
    for _ in 0..16 {
        let appended = persistence
            .conversations()
            .append_message(request("original", "shared"))
            .await
            .unwrap();
        original_ids.push(appended.message.id);
    }
    let mut fork = session("fork");
    fork.tip_id = original_ids.last().cloned();
    persistence.sessions().save(&fork).await.unwrap();
    let mut other_fork = session("other-fork");
    other_fork.tip_id = original_ids.first().cloned();
    persistence.sessions().save(&other_fork).await.unwrap();
    for _ in 0..16 {
        persistence
            .conversations()
            .append_message(request("original", "exclusive"))
            .await
            .unwrap();
    }
    let mut unlinked = persistence
        .conversations()
        .append_message(request("fork", "fork message"))
        .await
        .unwrap()
        .message;
    let fork_message_id = unlinked.id.clone();
    unlinked.id = MessageId::new("unlinked-original-message");
    unlinked.parent_id = original_ids.last().cloned();
    persistence.messages().save(&unlinked).await.unwrap();
    persistence
        .sessions()
        .delete(&SessionId::new("original"))
        .await
        .unwrap();
    let retained = persistence.messages().list_ids().await.unwrap();
    assert!(retained.len() == original_ids.len() + 1);
    assert!(retained.contains(&fork_message_id));
    for id in &original_ids {
        assert!(retained.contains(id));
    }
    assert!(!retained.contains(&unlinked.id));
    persistence
        .sessions()
        .delete(&SessionId::new("fork"))
        .await
        .unwrap();
    assert!(
        persistence.messages().list_ids().await.unwrap()
            == original_ids.first().cloned().into_iter().collect()
    );
    persistence
        .sessions()
        .delete(&SessionId::new("other-fork"))
        .await
        .unwrap();
    assert!(persistence.messages().list_ids().await.unwrap().is_empty());
}

#[tokio::test]
async fn deletion_cannot_remove_another_clients_owned_unlinked_message() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open_persistence(directory.path()).await.unwrap();
    owner.sessions().save(&session("owner")).await.unwrap();
    let root = owner
        .conversations()
        .append_message(request("owner", "root"))
        .await
        .unwrap();
    let mut fork = session("fork");
    fork.tip_id = Some(root.message.id.clone());
    owner.sessions().save(&fork).await.unwrap();
    let mut metadata = owner
        .sessions()
        .get(&SessionId::new("owner"))
        .await
        .unwrap()
        .expect("Missing session");
    metadata.tip_id = None;
    owner.sessions().save(&metadata).await.unwrap();
    owner
        .sessions()
        .claim_turn(&SessionId::new("owner"))
        .await
        .unwrap();
    let observer = open_persistence(directory.path()).await.unwrap();
    assert!(
        observer
            .sessions()
            .delete(&SessionId::new("fork"))
            .await
            .is_err()
    );
    assert!(
        observer
            .sessions()
            .get(&SessionId::new("fork"))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        observer
            .messages()
            .get(&root.message.id)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn last_used_model_survives_reopening_and_messages_without_generation() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    for (model, effort) in [("first", "light"), ("last", "deep")] {
        let mut request = request("session", "answer");
        request.content = ConversationItem::Assistant { items: Vec::new() };
        request.generation = Some(kraai_types::MessageGeneration {
            provider_id: kraai_types::ProviderId::new("provider"),
            model_id: kraai_types::ModelId::new(model),
            options: kraai_types::ModelOptionValues::from([(
                "reasoning_effort".into(),
                kraai_types::ModelOptionValue::Choice(effort.into()),
            )]),
            max_context: None,
            usage: None,
            dropped_reasoning: Vec::new(),
            request_digest: None,
        });
        persistence
            .conversations()
            .append_message(request)
            .await
            .unwrap();
    }
    persistence
        .conversations()
        .append_message(request("session", "next question"))
        .await
        .unwrap();
    let reopened = open_persistence(directory.path()).await.unwrap();
    let saved = reopened
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    assert!(
        saved.selected_model
            == Some(kraai_types::ModelSelection {
                provider_id: kraai_types::ProviderId::new("provider"),
                model_id: kraai_types::ModelId::new("last"),
                options: kraai_types::ModelOptionValues::from([(
                    "reasoning_effort".into(),
                    kraai_types::ModelOptionValue::Choice("deep".into()),
                )]),
            })
    );
}

#[tokio::test]
async fn repeated_message_reads_observe_changes_from_another_connection() {
    let directory = tempfile::tempdir().unwrap();
    let reader = open_persistence(directory.path()).await.unwrap();
    let writer = open_persistence(directory.path()).await.unwrap();
    let mut message = kraai_types::Message {
        id: MessageId::new("message"),
        parent_id: None,
        content: ConversationItem::User {
            content: "original".into(),
        },
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    };
    writer.messages().save(&message).await.unwrap();
    let original = reader
        .messages()
        .get(&message.id)
        .await
        .unwrap()
        .expect("Missing original message");
    assert!(
        reader
            .messages()
            .get(&MessageId::new("missing"))
            .await
            .unwrap()
            .is_none()
    );
    message.content = ConversationItem::User {
        content: "updated\n\"hello\" 🦀".into(),
    };
    writer.messages().save(&message).await.unwrap();
    let updated = reader
        .messages()
        .get(&message.id)
        .await
        .unwrap()
        .expect("Missing updated message");
    assert!(updated.content == message.content);
    assert!(original.content.text() == Some("original"));
    writer.messages().delete(&message.id).await.unwrap();
    assert!(reader.messages().get(&message.id).await.unwrap().is_none());
    writer.messages().save(&message).await.unwrap();
    assert!(
        reader
            .messages()
            .get(&message.id)
            .await
            .unwrap()
            .is_some_and(|stored| stored.content == message.content)
    );
}

#[tokio::test]
async fn message_read_errors_preserve_types_and_allow_recovery() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    let message = kraai_types::Message {
        id: MessageId::new("message"),
        parent_id: None,
        content: ConversationItem::User {
            content: "valid".into(),
        },
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    };
    persistence.messages().save(&message).await.unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let valid = serde_json::to_string(&message).unwrap();
    for corrupt in ["'invalid JSON'", "'{}'", "X'00'", "CAST(X'FF' AS TEXT)"] {
        connection
            .execute(
                &format!(
                    "UPDATE records SET data = {corrupt} WHERE kind = 'message' AND id = 'message'"
                ),
                [],
            )
            .unwrap();
        let actual = persistence
            .messages()
            .get(&message.id)
            .await
            .expect_err("Corrupt message was accepted");
        match connection.query_row(
            "SELECT data FROM records WHERE kind = 'message' AND id = 'message'",
            [],
            |row| row.get::<_, String>(0),
        ) {
            Ok(json) => {
                let expected = serde_json::from_str::<kraai_types::Message>(&json)
                    .expect_err("Expected invalid message JSON");
                assert!(
                    actual
                        .downcast_ref::<serde_json::Error>()
                        .is_some_and(|actual| actual.to_string() == expected.to_string())
                );
            }
            Err(expected) => {
                assert!(actual.downcast_ref::<rusqlite::Error>() == Some(&expected));
            }
        }
        connection
            .execute(
                "UPDATE records SET data = ?1 WHERE kind = 'message' AND id = 'message'",
                [&valid],
            )
            .unwrap();
        assert!(
            persistence
                .messages()
                .get(&message.id)
                .await
                .unwrap()
                .is_some_and(|stored| stored.content == message.content)
        );
    }
}

#[tokio::test]
async fn history_cursor_pages_double_and_detect_cycles_across_pages() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    persistence
        .sessions()
        .claim_turn(&SessionId::new("session"))
        .await
        .unwrap();
    let conversation = persistence.conversations();
    let mut ids = Vec::new();
    for index in 0..7 {
        ids.push(
            conversation
                .append_message(request("session", &format!("message {index}")))
                .await
                .unwrap()
                .message
                .id,
        );
    }
    ids.reverse();
    let tip = ids.first().cloned();
    let mut cursor = HistoryCursor::new(persistence.messages().as_ref(), tip.clone());
    let mut pages = Vec::new();
    while let Some(page) = cursor.next_page().await.unwrap() {
        pages.push(
            page.into_iter()
                .map(|message| message.id)
                .collect::<Vec<_>>(),
        );
    }
    assert!(pages.iter().map(Vec::len).collect::<Vec<_>>() == [1, 2, 4]);
    assert!(pages.concat() == ids);

    let root = ids.last().expect("missing root");
    let mut message = persistence
        .messages()
        .get(root)
        .await
        .unwrap()
        .expect("missing root message");
    message.parent_id.clone_from(&tip);
    persistence.messages().save(&message).await.unwrap();
    let mut cursor = HistoryCursor::new(persistence.messages().as_ref(), tip);
    let error = loop {
        match cursor.next_page().await {
            Ok(Some(_)) => {}
            Ok(None) => panic!("cycle was not detected"),
            Err(error) => break error,
        }
    };
    assert!(error.to_string().contains("cycle repeats message"));
}

#[tokio::test]
async fn stream_deltas_replay_idempotently_until_a_full_save() {
    use kraai_types::{AssistantItem, AssistantPhase, StreamId};
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    persistence
        .sessions()
        .claim_turn(&SessionId::new("session"))
        .await
        .unwrap();
    let mut streaming = request("session", "unused");
    streaming.content = ConversationItem::Assistant { items: Vec::new() };
    streaming.status = MessageStatus::Streaming {
        stream_id: StreamId::new("stream"),
    };
    streaming.generation = Some(kraai_types::MessageGeneration {
        provider_id: kraai_types::ProviderId::new("provider"),
        model_id: kraai_types::ModelId::new("model"),
        options: Default::default(),
        max_context: None,
        usage: None,
        dropped_reasoning: Vec::new(),
        request_digest: None,
    });
    let mut message = persistence
        .conversations()
        .append_message(streaming)
        .await
        .unwrap()
        .message;
    let deltas = [
        StreamDelta::Text {
            index: 0,
            phase: AssistantPhase::FinalAnswer,
            text: "hello".into(),
        },
        StreamDelta::Text {
            index: 0,
            phase: AssistantPhase::FinalAnswer,
            text: " world".into(),
        },
        StreamDelta::Usage {
            usage: kraai_types::TokenUsage {
                input_tokens: 10,
                ..Default::default()
            },
            request_digest: Some(7),
            dropped_reasoning: vec![3, 4],
        },
    ];
    for delta in &deltas {
        delta.apply(&mut message).unwrap();
    }
    let messages = persistence.messages();
    messages
        .append_stream_deltas(&message.id, 0, &deltas)
        .await
        .unwrap();
    messages
        .append_stream_deltas(&message.id, 0, &deltas)
        .await
        .unwrap();
    let reopened = open_persistence(directory.path()).await.unwrap();
    let replayed = reopened
        .messages()
        .get(&message.id)
        .await
        .unwrap()
        .expect("missing streamed message");
    assert!(replayed.content == message.content && replayed.status == message.status);
    let generation = replayed.generation.expect("replayed generation");
    assert_eq!(generation.usage.map(|usage| usage.input_tokens), Some(10));
    assert_eq!(generation.request_digest, Some(7));
    assert_eq!(generation.dropped_reasoning, [3, 4]);
    StreamDelta::Reset.apply(&mut message).unwrap();
    let reset = message.generation.as_ref().unwrap();
    assert_eq!(reset.dropped_reasoning, [3, 4]);
    StreamDelta::Usage {
        usage: kraai_types::TokenUsage::default(),
        request_digest: Some(8),
        dropped_reasoning: Vec::new(),
    }
    .apply(&mut message)
    .unwrap();
    let retried = message.generation.as_ref().unwrap();
    assert!(retried.dropped_reasoning.is_empty());

    message.content = ConversationItem::Assistant {
        items: vec![AssistantItem::Text {
            phase: AssistantPhase::FinalAnswer,
            text: "final".into(),
        }],
    };
    message.status = MessageStatus::Complete;
    messages.save(&message).await.unwrap();
    let saved = messages
        .get(&message.id)
        .await
        .unwrap()
        .expect("missing saved message");
    assert!(saved.content == message.content && saved.status == message.status);
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let remaining: i64 = connection
        .query_row("SELECT COUNT(*) FROM stream_deltas", [], |row| row.get(0))
        .unwrap();
    assert!(remaining == 0);
}

#[tokio::test]
async fn closing_waits_for_abandoned_work_and_releases_the_database() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    let database = persistence.sessions().sqlite_database();
    let writer = database.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let pending = tokio::spawn(async move {
        writer
            .transaction(move |_, _| {
                let _ = started_tx.send(());
                std::thread::sleep(std::time::Duration::from_millis(200));
                Ok(())
            })
            .await
    });
    started_rx.await.unwrap();
    pending.abort();
    database.close().await.unwrap();
    assert!(database.transaction(|_, _| Ok(())).await.is_err());
    assert!(database.read(|_, _| Ok(())).await.is_err());
    drop(persistence);
    directory.close().unwrap();
}

#[tokio::test]
async fn a_later_close_finishes_cleanup_that_a_cancelled_close_left() {
    let directory = tempfile::tempdir().unwrap();
    let wal = directory.path().join("kraai.sqlite3-wal");
    let persistence = open_persistence(directory.path()).await.unwrap();
    let database = persistence.sessions().sqlite_database();
    let reader = database.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let read = tokio::spawn(async move {
        reader
            .read(move |_, _| {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                Ok(())
            })
            .await
    });
    started_rx.await.unwrap();
    assert!(wal.exists());
    let closing = database.clone();
    let cancelled = tokio::spawn(async move { closing.close().await });
    tokio::task::yield_now().await;
    cancelled.abort();
    assert!(cancelled.await.unwrap_err().is_cancelled());
    let closing = database.clone();
    let close = tokio::spawn(async move { closing.close().await });
    release_tx.send(()).unwrap();
    read.await.unwrap().unwrap();
    close.await.unwrap().unwrap();
    assert!(!wal.exists());
    drop(persistence);
    directory.close().unwrap();
}

#[tokio::test]
async fn clients_opening_a_new_or_old_database_together_all_succeed() {
    for version in [None, Some(3), Some(6), Some(7)] {
        for _ in 0..10 {
            let directory = tempfile::tempdir().unwrap();
            if let Some(version) = version {
                let connection =
                    rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
                connection
                    .execute_batch(include_str!("../schema.sql"))
                    .unwrap();
                connection
                    .pragma_update(None, "user_version", version)
                    .unwrap();
            }
            let start = std::sync::Barrier::new(4);
            std::thread::scope(|scope| {
                let clients: Vec<_> = (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            let runtime = tokio::runtime::Builder::new_current_thread()
                                .build()
                                .unwrap();
                            start.wait();
                            runtime.block_on(open_persistence(directory.path()))
                        })
                    })
                    .collect();
                for client in clients {
                    client.join().unwrap().unwrap();
                }
            });
        }
    }
}

#[tokio::test]
async fn opening_a_current_database_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let database = open_persistence(directory.path())
        .await
        .unwrap()
        .sessions()
        .sqlite_database();
    database.close().await.unwrap();
    let path = directory.path().join("kraai.sqlite3");
    let before = std::fs::read(&path).unwrap();
    let mut connection = rusqlite::Connection::open(&path).unwrap();
    let writing = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();

    let opened = open_persistence(directory.path()).await.unwrap();

    assert!(opened.sessions().list().await.unwrap().is_empty());
    let wal = std::fs::metadata(directory.path().join("kraai.sqlite3-wal")).unwrap();
    assert_eq!(wal.len(), 0);
    writing.rollback().unwrap();
    drop(connection);
    opened.sessions().sqlite_database().close().await.unwrap();
    assert!(std::fs::read(&path).unwrap() == before);
}

#[tokio::test]
async fn a_read_only_database_is_reported_on_opening() {
    let directory = tempfile::tempdir().unwrap();
    let database = open_persistence(directory.path())
        .await
        .unwrap()
        .sessions()
        .sqlite_database();
    database.close().await.unwrap();
    let path = directory.path().join("kraai.sqlite3");
    let writable = std::fs::metadata(&path).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&path, read_only).unwrap();

    let error = open_persistence(directory.path()).await.err().unwrap();

    std::fs::set_permissions(&path, writable).unwrap();
    assert!(format!("{error:#}").contains("is read-only"), "{error:#}");
}

#[test]
fn a_schema_change_comes_with_a_new_version() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(include_str!("../schema.sql"))
        .unwrap();
    let schema: Vec<String> = connection
        .prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let words: Vec<&str> = schema
        .iter()
        .flat_map(|sql| sql.split_whitespace())
        .collect();
    let hash = Sha256::digest(words.join(" "));
    assert_eq!(
        (
            database::SCHEMA_VERSION,
            crate::preferences::hex_bytes(&hash).as_str()
        ),
        (
            12,
            "796476626eeb798624fa9d4121edfb5b8f17c6282d7b9891c24d9ec43f25540f"
        ),
        "A database at the current version never runs schema.sql again, so raise SCHEMA_VERSION"
    );
}
