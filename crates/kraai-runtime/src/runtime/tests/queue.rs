use super::harness::FullHistory as _;
use super::harness::{RuntimeTestHarness, create_session_with_profile};
use crate::Event;

async fn drain(harness: &RuntimeTestHarness, session_id: &kraai_types::SessionId) {
    harness
        .runtime
        .with_session_actor(session_id, |actor| {
            Box::pin(async move { actor.drain().await })
        })
        .await;
}

async fn wait_for_continuation_failure(
    harness: &RuntimeTestHarness,
    session_id: &kraai_types::SessionId,
) {
    harness
        .events
        .wait_for("continuation failure", |events| {
            events.iter().any(|event| {
                matches!(event, Event::ContinuationFailed { session_id: id, .. } if id == session_id)
            })
        })
        .await;
}

#[tokio::test]
async fn failed_queue_preparation_keeps_the_batch_and_allows_later_retry() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let runtime = &harness.runtime;
    super::harness::enqueue(
        runtime,
        &session_id,
        ["one", "two"].into_iter().map(|message| {
            super::harness::queued(
                message.into(),
                kraai_types::ModelId::new("mock-model"),
                kraai_types::ProviderId::new("missing-provider"),
            )
        }),
    )
    .await;
    drain(&harness, &session_id).await;
    harness
        .events
        .wait_for("queued preparation failure", |events| {
            events.iter().any(|event| {
                matches!(event, Event::SessionError { session_id: id, .. } if id == &session_id)
            })
        })
        .await;
    assert!(!runtime.agent_manager.is_turn_active(&session_id));
    let mut messages = super::harness::take_queue(runtime, &session_id).await;
    assert_eq!(
        messages
            .iter()
            .map(|message| message.content.as_text().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec!["one", "two"]
    );
    assert!(
        runtime
            .agent_manager
            .get_tip(&session_id)
            .await
            .unwrap()
            .is_none()
    );
    for message in &mut messages {
        message.selection.provider_id = kraai_types::ProviderId::new("mock");
    }
    super::harness::enqueue(runtime, &session_id, messages).await;
    drain(&harness, &session_id).await;
    harness
        .events
        .wait_for("queued stream", |events| {
            events.iter().any(|event| {
                matches!(event, Event::StreamStart { session_id: id, .. } if id == &session_id)
            })
        })
        .await;
    assert!(super::harness::queue(runtime, &session_id).await.is_empty());
    harness.shutdown().await;
}

#[tokio::test]
async fn failed_continuation_preserves_queue_order_with_messages_queued_meanwhile() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let message = |text: &str| {
        super::harness::queued(
            text.into(),
            kraai_types::ModelId::new("missing-model"),
            kraai_types::ProviderId::new("mock"),
        )
    };
    super::harness::enqueue(&harness.runtime, &session_id, vec![message("first")]).await;
    let second = message("second");
    harness
        .runtime
        .with_session_actor(&session_id, move |actor| {
            Box::pin(async move {
                actor.continue_turn().await;
                actor
                    .runtime
                    .session_store
                    .enqueue_message(&actor.session_id, &second)
                    .await
                    .expect("enqueue during preparation");
            })
        })
        .await;
    wait_for_continuation_failure(&harness, &session_id).await;
    let restored = super::harness::take_queue(&harness.runtime, &session_id).await;
    assert_eq!(
        restored
            .iter()
            .map(|m| m.content.as_text().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec!["first", "second"]
    );
    harness.shutdown().await;
}

#[tokio::test]
async fn messages_arriving_during_preparation_stay_queued() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    super::harness::hold_preparation(&harness.runtime, &session_id).await;
    let outcome = harness
        .handle
        .send_message(
            session_id.clone(),
            "new message".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        crate::SubmitMessageOutcome::Queued { position: 1 }
    ));
    assert!(
        harness
            .runtime
            .agent_manager
            .get_tip(&session_id)
            .await
            .unwrap()
            .is_none()
    );
    let queued = super::harness::queue(&harness.runtime, &session_id).await;
    assert_eq!(
        queued.first().map(|message| &message.content),
        Some(&"new message".into())
    );
    super::harness::release_preparation(&harness.runtime, &session_id).await;
    harness.shutdown().await;
}

async fn refused_start(harness: &RuntimeTestHarness, session_id: &kraai_types::SessionId) {
    let error = harness
        .handle
        .start_content(
            session_id.clone(),
            "refused".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind, crate::RuntimeErrorKind::Conflict);
}

#[tokio::test]
async fn start_refuses_a_running_session_without_queueing() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    super::harness::hold_preparation(&harness.runtime, &session_id).await;
    refused_start(&harness, &session_id).await;
    assert!(
        super::harness::queue(&harness.runtime, &session_id)
            .await
            .is_empty()
    );
    super::harness::release_preparation(&harness.runtime, &session_id).await;
    harness.shutdown().await;
}

#[tokio::test]
async fn start_refuses_a_session_with_queued_messages() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    super::harness::enqueue(
        &harness.runtime,
        &session_id,
        [super::harness::queued(
            "queued elsewhere".into(),
            kraai_types::ModelId::new("mock-model"),
            kraai_types::ProviderId::new("mock"),
        )],
    )
    .await;
    refused_start(&harness, &session_id).await;
    assert_eq!(
        super::harness::queue(&harness.runtime, &session_id)
            .await
            .len(),
        1
    );
    harness.shutdown().await;
}

#[tokio::test]
async fn queued_messages_survive_restart_and_drain_on_the_next_send() {
    let previous = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&previous.handle, "test-profile").await;
    super::harness::enqueue(
        &previous.runtime,
        &session_id,
        [super::harness::queued(
            "queued before restart".into(),
            kraai_types::ModelId::new("mock-model"),
            kraai_types::ProviderId::new("mock"),
        )],
    )
    .await;
    let restarted = RuntimeTestHarness::new_shared(
        vec![vec![super::harness::ScriptedChunk::plain("both handled")]],
        previous.data_dir.clone(),
    )
    .await;
    let snapshot = restarted
        .handle
        .get_session_snapshot(session_id.clone())
        .await
        .unwrap();
    assert_eq!(snapshot.queued_messages, 1);
    assert!(!snapshot.session.is_running);
    assert!(snapshot.history.is_empty());

    assert_eq!(
        restarted
            .handle
            .send_message(
                session_id.clone(),
                "sent after restart".into(),
                "mock-model".into(),
                "mock".into(),
                Default::default(),
            )
            .await
            .unwrap(),
        crate::SubmitMessageOutcome::Queued { position: 2 }
    );
    restarted
        .events
        .wait_for("queued turn", |events| {
            events.iter().any(|event| {
                matches!(event, Event::TurnCompleted { session_id: id } if id == &session_id)
            })
        })
        .await;
    let users: Vec<_> = restarted
        .handle
        .get_chat_history(session_id.clone())
        .await
        .into_values()
        .filter_map(|message| {
            if let kraai_types::ConversationItem::User { content } = message.content {
                content.as_text().map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(users.len(), 2);
    assert!(users.contains(&"queued before restart".to_string()));
    assert!(users.contains(&"sent after restart".to_string()));
    assert!(
        super::harness::queue(&restarted.runtime, &session_id)
            .await
            .is_empty()
    );
    restarted.shutdown().await;
    previous.shutdown().await;
}

#[tokio::test]
async fn disconnect_blocks_queue_drain_while_other_replies_are_pending() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let id = create_session_with_profile(&harness.handle, "test-profile").await;
    let runtime = &harness.runtime;
    let queued = super::harness::queued(
        "still queued".into(),
        kraai_types::ModelId::new("mock-model"),
        kraai_types::ProviderId::new("mock"),
    );
    super::harness::enqueue(runtime, &id, [queued]).await;
    let events = &runtime.event_tx;
    let reservation = events
        .reserve(
            &crate::handle::Request::SendMessage {
                session_id: id.clone(),
                message: "first".into(),
                model_id: kraai_types::ModelId::new("mock-model"),
                provider_id: kraai_types::ProviderId::new("mock"),
                queue: true,
                options: Default::default(),
            },
            1,
            &Default::default(),
        )
        .unwrap()
        .unwrap();
    let sessions = events.begin_disconnect(1);
    assert_eq!(sessions, std::slice::from_ref(&id));
    events.settle(reservation, false);
    assert!(events.read_only(&id, Some(2)));
    drain(&harness, &id).await;
    runtime.stop_sessions(&sessions).await;
    runtime.disconnect_session(&id).await;
    events.release_control(&id, 1);
    assert!(!events.read_only(&id, Some(2)));
    let remaining = super::harness::queue(runtime, &id).await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].content.as_text(), Some("still queued"));
    assert!(runtime.agent_manager.get_tip(&id).await.unwrap().is_none());
    harness.shutdown().await;
}

#[tokio::test]
async fn a_snapshot_during_disconnect_retires_after_turn_recovery() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let id = create_session_with_profile(&harness.handle, "test-profile").await;
    let runtime = &harness.runtime;
    let events = &runtime.event_tx;
    events.install_test_environment(&id, Some(Default::default()));
    runtime.session_store.claim_turn(&id).await.unwrap();
    runtime
        .agent_manager
        .prepare_start_stream(
            &id,
            "interrupted".into(),
            kraai_types::ModelId::new("mock-model"),
            kraai_types::ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    let original = runtime
        .with_session_actor(&id, |actor| Box::pin(async { actor.test_mailbox() }))
        .await;
    let sessions = events.begin_disconnect(0);
    runtime.stop_sessions(&sessions).await;
    assert!(original.is_closed());

    let snapshot = harness
        .handle
        .get_session_snapshot(id.clone())
        .await
        .unwrap();
    assert!(snapshot.session.is_running);
    let replacement = runtime
        .with_session_actor(&id, |actor| Box::pin(async { actor.test_mailbox() }))
        .await;
    assert!(!replacement.is_closed());
    runtime.disconnect_session(&id).await;
    events.release_control(&id, 0);
    kraai_test_support::hang_guard(replacement.closed())
        .await
        .unwrap();
    assert!(!runtime.agent_manager.is_turn_active(&id));
    harness.shutdown().await;
}
