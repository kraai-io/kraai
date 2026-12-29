use std::sync::atomic::Ordering;

use kraai_runtime::{Event, RuntimeHandle, SubmitMessageOutcome};
use kraai_types::SessionId;

use super::*;
use crate::support::Reply;

async fn compact(runtime: &RuntimeHandle, id: &SessionId) -> kraai_runtime::RuntimeResult<bool> {
    runtime
        .compact_session(
            id.clone(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
}

async fn send(runtime: &RuntimeHandle, id: &SessionId, text: &str) -> SubmitMessageOutcome {
    runtime
        .send_message(
            id.clone(),
            text.into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap()
}

async fn turn(runtime: &RuntimeHandle, id: &SessionId, text: &str) {
    let mut events = runtime.subscribe_session(id);
    send(runtime, id, text).await;
    hang_guard(async {
        while !matches!(
            events.recv().await.unwrap().event,
            Event::TurnCompleted { .. }
        ) {}
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn another_frontend_can_fork_a_session_but_not_compact_or_delete_it() {
    let mut harness = Harness::new(vec!["One".into(), "Two".into(), "Forked".into()]).await;
    harness.initialize().await;
    let id = SessionId::new(harness.session().await);
    let owner = runtime(&harness);
    let other = runtime(&harness);
    turn(&owner, &id, "first").await;
    turn(&owner, &id, "second").await;

    assert!(compact(&other, &id).await.is_err());
    assert!(other.delete_session(id.clone()).await.is_err());
    let folder = harness.root.path().display().to_string();
    let fork = other.fork_session(id.clone(), folder).await.unwrap();
    turn(&other, &fork, "third").await;

    let source = owner.get_session_snapshot(id).await.unwrap();
    let forked = other.get_session_snapshot(fork).await.unwrap();
    assert_eq!(source.history.len() + 2, forked.history.len());
    assert!(!source.read_only && !forked.read_only);
    owner.shutdown().await.unwrap();
    other.shutdown().await.unwrap();
    harness.stop().await;
}

#[tokio::test]
async fn a_running_session_is_not_forked_and_keeps_running() {
    let mut harness = Harness::new(vec![Reply::Streaming]).await;
    harness.initialize().await;
    let id = SessionId::new(harness.session().await);
    let owner = runtime(&harness);
    let other = runtime(&harness);
    let mut events = owner.subscribe_session(&id);
    send(&owner, &id, "first").await;
    hang_guard(async {
        while !matches!(
            events.recv().await.unwrap().event,
            Event::ItemStarted { .. }
        ) {}
    })
    .await
    .unwrap();

    let folder = harness.root.path().display().to_string();
    let error = other.fork_session(id.clone(), folder).await.unwrap_err();
    assert!(error.message.contains("while a turn is running"), "{error}");
    let snapshot = owner.get_session_snapshot(id.clone()).await.unwrap();
    assert!(snapshot.session.is_running);
    assert!(owner.cancel_turn(id).await.unwrap());
    owner.shutdown().await.unwrap();
    other.shutdown().await.unwrap();
    harness.stop().await;
}

#[tokio::test]
async fn disconnecting_ends_a_compaction_and_frees_the_session() {
    let mut harness = Harness::new(vec![
        "One".into(),
        "Two".into(),
        Reply::Streaming,
        "Taken over".into(),
    ])
    .await;
    harness.initialize().await;
    let session = harness.session().await;
    let id = SessionId::new(session.as_str());
    let owner = runtime(&harness);
    turn(&owner, &id, "first").await;
    turn(&owner, &id, "second").await;
    let compaction = tokio::spawn({
        let (owner, id) = (owner.clone(), id.clone());
        async move { compact(&owner, &id).await }
    });
    hang_guard(async {
        while harness.model_requests.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    owner.shutdown().await.unwrap();
    assert!(hang_guard(compaction).await.unwrap().unwrap().is_err());

    assert_reply(&mut harness, &session, "Taken over").await;
    let payloads = harness.provider_payloads.lock().await.clone();
    assert!(payloads.last().unwrap().to_string().contains("One"));
    harness.stop().await;
}
