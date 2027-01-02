use super::super::*;
use super::common::{cleanup_dir, record_sent, test_manager};
use super::file_context::{file_contexts, open};

async fn start(manager: &AgentManager, session: &SessionId, text: &str) -> PendingStreamRequest {
    manager
        .prepare_start_stream(
            session,
            text.into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap()
}

/// Reports cache entries that live for `lifetime` seconds, and the reasoning in `dropped` as
/// withheld.
async fn answer(
    manager: &AgentManager,
    session: &SessionId,
    pending: &PendingStreamRequest,
    lifetime: Option<u32>,
    thinks: bool,
    dropped: &[u64],
) {
    manager
        .record_request_started(&pending.message_id)
        .await
        .unwrap();
    let digest = record_sent(manager, session, pending).await;
    if thinks {
        manager
            .append_reasoning(
                &pending.message_id,
                ProviderId::new("mock"),
                "mock",
                serde_json::json!({"encrypted_content": pending.message_id}),
            )
            .await
            .unwrap();
    }
    manager
        .append_text_chunk(
            &pending.message_id,
            "reply",
            AssistantPhase::FinalAnswer,
            "done",
        )
        .await;
    let usage = TokenUsage {
        cache_write_tokens: 1_000,
        cache_lifetime_secs: lifetime,
        output_tokens: 10,
        ..TokenUsage::default()
    };
    manager
        .set_streaming_message_usage(&pending.message_id, usage, digest, dropped.to_vec())
        .await
        .unwrap();
    manager.complete_message(&pending.message_id).await.unwrap();
    manager.clear_active_turn(session);
}

async fn age_last_request(manager: &AgentManager, session: &SessionId, seconds: u64) {
    let (provider_id, model_id) = (ProviderId::new("mock"), ModelId::new("mock-model"));
    let store = manager.context_state_store.as_ref();
    let document = store.load(session).await.unwrap();
    let mut layout = document
        .layouts(&provider_id, &model_id)
        .and_then(|layouts| layouts.submitted.clone())
        .unwrap();
    layout.sent_at = layout.sent_at.map(|sent_at| sent_at - seconds);
    let layout = kraai_persistence::ModelLayout {
        provider_id,
        model_id,
        layout,
    };
    assert!(
        store
            .record_sent(session, document.generation, layout)
            .await
            .unwrap()
    );
}

/// Two finished turns that each saw a different version of an open file, whose cache entries are
/// `age` seconds old, and a third version on disk.
async fn two_turns(
    lifetime: Option<u32>,
    age: u64,
    thinks: bool,
) -> (AgentManager, SessionId, PathBuf) {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("notes.txt");
    tokio::fs::write(&path, "v1\n").await.unwrap();
    open(&manager, &session, &path).await;
    for (text, next) in [("one", "v2\n"), ("two", "v3\n")] {
        let pending = start(&manager, &session, text).await;
        answer(&manager, &session, &pending, lifetime, thinks, &[]).await;
        tokio::fs::write(&path, next).await.unwrap();
    }
    age_last_request(&manager, &session, age).await;
    (manager, session, root)
}

fn versions(request: &ProviderRequest) -> Vec<&'static str> {
    let text = file_contexts(request).join("\n");
    ["v1", "v2", "v3"]
        .into_iter()
        .filter(|version| text.contains(&format!("1|{version}")))
        .collect()
}

#[tokio::test]
async fn a_new_turn_drops_outdated_context_once_the_cache_expired() {
    for (lifetime, age, kept) in [
        (Some(300), 400, vec!["v3"]),
        (Some(300), 200, vec!["v1", "v2", "v3"]),
        (Some(3600), 400, vec!["v1", "v2", "v3"]),
        (None, 100_000, vec!["v1", "v2", "v3"]),
    ] {
        let (manager, session, root) = two_turns(lifetime, age, false).await;
        let next = start(&manager, &session, "three").await;
        assert_eq!(
            versions(&next.provider_request),
            kept,
            "{lifetime:?} after {age}"
        );
        cleanup_dir(root).await;
    }
}

#[tokio::test]
async fn an_expired_cache_keeps_what_precedes_opaque_reasoning() {
    let (manager, session, root) = two_turns(Some(300), 400, true).await;
    let next = start(&manager, &session, "three").await;
    assert_eq!(versions(&next.provider_request), ["v1", "v2", "v3"]);
    cleanup_dir(root).await;
}

async fn reasoning_ids(manager: &AgentManager, session: &SessionId) -> Vec<u64> {
    manager
        .get_chat_history(session)
        .await
        .unwrap()
        .into_values()
        .filter(|message| matches!(message.content, ConversationItem::Assistant { .. }))
        .map(|message| kraai_provider_core::reasoning_id(message.id.as_str()))
        .collect()
}

#[tokio::test]
async fn dropped_reasoning_protects_nothing_for_one_request() {
    let (manager, session, root) = two_turns(Some(300), 0, true).await;
    let dropped = reasoning_ids(&manager, &session).await;
    assert_eq!(dropped.len(), 2);
    let pending = start(&manager, &session, "three").await;
    answer(&manager, &session, &pending, Some(300), true, &dropped).await;
    age_last_request(&manager, &session, 400).await;
    let pending = start(&manager, &session, "four").await;
    assert_eq!(versions(&pending.provider_request), ["v3"]);

    let all = reasoning_ids(&manager, &session).await;
    answer(&manager, &session, &pending, Some(300), true, &all).await;
    let sent = crate::context_plan::request_hashes(&pending.provider_request);
    let next = start(&manager, &session, "five").await;
    let hashes = crate::context_plan::request_hashes(&next.provider_request);
    assert!(hashes.starts_with(&sent));
    cleanup_dir(root).await;
}

#[tokio::test]
async fn reasoning_reported_as_dropped_again_keeps_later_reasoning_protected() {
    let (manager, session, root) = two_turns(Some(300), 0, true).await;
    let dropped = reasoning_ids(&manager, &session).await;
    for turn in ["three", "four"] {
        let pending = start(&manager, &session, turn).await;
        answer(&manager, &session, &pending, Some(300), true, &dropped).await;
    }
    age_last_request(&manager, &session, 400).await;
    let next = start(&manager, &session, "five").await;
    assert_eq!(versions(&next.provider_request), ["v1", "v2", "v3"]);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn another_sessions_cache_lifetime_does_not_expire_this_ones() {
    let (manager, session, root) = two_turns(Some(3600), 400, false).await;
    let other = manager.create_session().await.unwrap();
    let pending = start(&manager, &other, "short").await;
    answer(&manager, &other, &pending, Some(300), false, &[]).await;
    drop(start(&manager, &other, "again").await);
    let next = start(&manager, &session, "three").await;
    assert_eq!(versions(&next.provider_request), ["v1", "v2", "v3"]);
    cleanup_dir(root).await;
}
