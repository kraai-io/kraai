use super::super::*;
use super::common::{cleanup_dir, record_sent, test_manager};

async fn turn(
    manager: &AgentManager,
    session: &SessionId,
    model: &str,
    text: &str,
    usage: Option<TokenUsage>,
) -> PendingStreamRequest {
    let pending = manager
        .prepare_start_stream(
            session,
            text.into(),
            ModelId::new(model),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    manager
        .record_request_started(&pending.message_id)
        .await
        .unwrap();
    let digest = record_sent(manager, session, &pending).await;
    manager
        .append_text_chunk(
            &pending.message_id,
            "reply",
            AssistantPhase::FinalAnswer,
            "done",
        )
        .await;
    if let Some(usage) = usage {
        manager
            .set_streaming_message_usage(&pending.message_id, usage, digest, Vec::new())
            .await
            .unwrap();
    }
    manager.complete_message(&pending.message_id).await.unwrap();
    manager.clear_active_turn(session);
    pending
}

async fn observation(
    manager: &AgentManager,
    model: &str,
) -> Option<kraai_persistence::CacheObservation> {
    manager
        .context_state_store
        .cache_observation(&ProviderId::new("mock"), &ModelId::new(model))
        .await
        .unwrap()
}

#[tokio::test]
async fn reported_cache_reads_are_learned_once_for_the_model_that_reported_them() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let cached = TokenUsage {
        input_tokens: 100,
        cache_read_tokens: 900,
        output_tokens: 10,
        ..TokenUsage::default()
    };
    turn(
        &manager,
        &session,
        "mock-model",
        "first",
        Some(cached.clone()),
    )
    .await;
    let document = manager.context_state_store.load(&session).await.unwrap();
    let layouts = document
        .layouts(&ProviderId::new("mock"), &ModelId::new("mock-model"))
        .unwrap();
    assert!(layouts.submitted.is_some());
    assert!(observation(&manager, "mock-model").await.is_none());

    turn(&manager, &session, "mock-model", "second", None).await;
    let learned = observation(&manager, "mock-model").await.unwrap();
    assert!(learned.tokens_permille.is_some());
    assert!(observation(&manager, "new-model").await.is_none());

    turn(&manager, &session, "mock-model", "third", None).await;
    assert_eq!(observation(&manager, "mock-model").await.unwrap(), learned);

    turn(&manager, &session, "new-model", "fourth", None).await;
    assert_eq!(observation(&manager, "mock-model").await.unwrap(), learned);
    assert!(observation(&manager, "new-model").await.is_none());
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn a_request_that_never_started_does_not_replace_the_sent_layout() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    turn(&manager, &session, "mock-model", "first", None).await;
    let sent = manager
        .context_state_store
        .load(&session)
        .await
        .unwrap()
        .layouts(&ProviderId::new("mock"), &ModelId::new("mock-model"))
        .and_then(|layouts| layouts.submitted.clone())
        .unwrap();
    let pending = manager
        .prepare_start_stream(
            &session,
            "second".into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    manager
        .fail_streaming_message(&pending.message_id)
        .await
        .unwrap();
    manager.clear_active_turn(&session);
    let layouts = manager
        .context_state_store
        .load(&session)
        .await
        .unwrap()
        .layouts(&ProviderId::new("mock"), &ModelId::new("mock-model"))
        .cloned()
        .unwrap();
    assert_eq!(layouts.submitted, Some(sent));
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn misses_and_missing_reports_never_stop_later_sessions_from_reusing_the_sent_prefix() {
    let (manager, root) = test_manager().await;
    let miss = || {
        Some(TokenUsage {
            input_tokens: 20_000,
            output_tokens: 10,
            ..TokenUsage::default()
        })
    };
    let earlier = manager.create_session().await.unwrap();
    for (text, usage) in [("one", miss()), ("two", miss()), ("three", None)] {
        turn(&manager, &earlier, "mock-model", text, usage).await;
    }
    turn(&manager, &earlier, "mock-model", "four", miss()).await;
    assert!(!observation(&manager, "mock-model").await.unwrap().writes);

    let session = manager.create_session().await.unwrap();
    let path = root.join("notes.txt");
    tokio::fs::write(&path, "v1\n").await.unwrap();
    manager
        .context_state_store
        .append_runtime(
            &session,
            "test",
            vec![kraai_types::ContextStateMutation::OpenFile {
                path: path.clone(),
                scope: kraai_types::OpenFileScope::Host,
            }],
        )
        .await
        .unwrap();
    let hit = Some(TokenUsage {
        input_tokens: 100,
        cache_read_tokens: 19_900,
        output_tokens: 10,
        ..TokenUsage::default()
    });
    let mut sent = Vec::new();
    for (version, usage) in [("v2", miss()), ("v3", None), ("v4", hit), ("v5", miss())] {
        sent.push(
            turn(&manager, &session, "mock-model", version, usage)
                .await
                .provider_request,
        );
        tokio::fs::write(&path, format!("{version}\n"))
            .await
            .unwrap();
    }
    let last = turn(&manager, &session, "mock-model", "last", None)
        .await
        .provider_request;
    for earlier in &sent {
        assert_eq!(
            last.messages.get(..earlier.messages.len()),
            Some(earlier.messages.as_slice())
        );
    }
    let text: Vec<_> = last
        .messages
        .iter()
        .map(|item| item.display_text().into_owned())
        .collect();
    let text = text.join("\n");
    for version in ["1|v1", "1|v2", "1|v3", "1|v4", "1|v5"] {
        assert!(text.contains(version), "{version} missing from the request");
    }
    cleanup_dir(root).await;
}

async fn prepare_unsent(manager: &AgentManager, session: &SessionId, text: &str) {
    let pending = manager
        .prepare_start_stream(
            session,
            text.into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    manager
        .fail_streaming_message(&pending.message_id)
        .await
        .unwrap();
    manager.clear_active_turn(session);
}

#[tokio::test]
async fn usage_that_could_not_be_recorded_is_recorded_by_a_later_request_once() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let cached = TokenUsage {
        input_tokens: 100,
        cache_write_tokens: 900,
        output_tokens: 10,
        ..TokenUsage::default()
    };
    turn(&manager, &session, "mock-model", "first", Some(cached)).await;
    let id = serde_json::to_string(&(ProviderId::new("mock"), ModelId::new("mock-model"))).unwrap();
    let database = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
    database
        .execute(
            "INSERT INTO records(kind, id, data) VALUES ('cache_observation', ?1, '{')",
            [&id],
        )
        .unwrap();
    let submitted = || async {
        manager
            .context_state_store
            .load(&session)
            .await
            .unwrap()
            .layouts(&ProviderId::new("mock"), &ModelId::new("mock-model"))
            .and_then(|layouts| layouts.submitted.clone())
            .unwrap()
    };
    prepare_unsent(&manager, &session, "second").await;
    assert!(!submitted().await.observed);

    database
        .execute(
            "DELETE FROM records WHERE kind = 'cache_observation' AND id = ?1",
            [&id],
        )
        .unwrap();
    prepare_unsent(&manager, &session, "third").await;
    assert!(submitted().await.observed);
    let learned = observation(&manager, "mock-model").await.unwrap();
    assert!(learned.writes && learned.tokens_permille.is_some());
    prepare_unsent(&manager, &session, "fourth").await;
    assert_eq!(observation(&manager, "mock-model").await, Some(learned));
    cleanup_dir(root).await;
}
