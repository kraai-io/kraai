use kraai_test_support::hang_guard;
use kraai_types::{ModelId, ModelSelection, ProviderId, SessionId};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::harness::{RuntimeTestHarness, ScriptedChunk, create_session_with_profile};
use crate::{Event, RuntimeErrorKind, RuntimeResult, SubmitMessageOutcome};

fn selection() -> ModelSelection {
    ModelSelection {
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        options: Default::default(),
    }
}

async fn wait_for_catalog(
    harness: &RuntimeTestHarness,
    session: &SessionId,
    cancel: CancellationToken,
) -> oneshot::Receiver<RuntimeResult<SubmitMessageOutcome>> {
    let (response, outcome) = oneshot::channel();
    harness
        .runtime
        .with_session_actor(session, move |actor| {
            Box::pin(async move {
                actor.begin_test_catalog_wait("waiting".into(), selection(), cancel, response);
            })
        })
        .await;
    outcome
}

fn send(
    harness: &RuntimeTestHarness,
    session: &SessionId,
    text: &str,
) -> JoinHandle<RuntimeResult<SubmitMessageOutcome>> {
    let handle = harness.handle.clone();
    let session = session.clone();
    let text = text.to_string();
    tokio::spawn(async move {
        handle
            .send_message(
                session,
                text,
                "mock-model".into(),
                "mock".into(),
                Default::default(),
            )
            .await
    })
}

async fn held_until(harness: &RuntimeTestHarness, session: &SessionId, count: usize) {
    hang_guard(async {
        while harness
            .runtime
            .with_session_actor(session, |actor| {
                Box::pin(async move { actor.deferred_messages() })
            })
            .await
            < count
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

fn started(events: &[Event], session: &SessionId) -> usize {
    events
        .iter()
        .filter(
            |event| matches!(event, Event::StreamStart { session_id, .. } if session_id == session),
        )
        .count()
}

fn cancelled(result: RuntimeResult<SubmitMessageOutcome>) -> bool {
    result.is_err_and(|error| error.kind == RuntimeErrorKind::Conflict)
}

#[tokio::test]
async fn cancelling_its_token_ends_a_send_waiting_for_the_model_catalog() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let cancel = CancellationToken::new();
    let outcome = wait_for_catalog(&harness, &session, cancel.clone()).await;

    cancel.cancel();
    assert!(cancelled(hang_guard(outcome).await.unwrap().unwrap()));
    assert_eq!(started(&harness.events.snapshot(), &session), 0);
    harness.shutdown().await;
}

#[tokio::test]
async fn a_send_cancelled_before_it_arrives_never_starts() {
    let harness = RuntimeTestHarness::new(vec![vec![ScriptedChunk::plain("reply")]]).await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = hang_guard(harness.handle.send_content_cancellable(
        session.clone(),
        "hello".into(),
        "mock-model".into(),
        "mock".into(),
        Default::default(),
        cancel,
    ))
    .await
    .unwrap();
    assert!(cancelled(result));
    assert_eq!(started(&harness.events.snapshot(), &session), 0);
    harness.shutdown().await;
}

#[tokio::test]
async fn cancel_stream_leaves_a_send_waiting_for_the_model_catalog() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let mut outcome = wait_for_catalog(&harness, &session, CancellationToken::new()).await;

    assert!(
        !hang_guard(harness.handle.cancel_stream(session.clone()))
            .await
            .unwrap()
            .unwrap()
    );
    assert!(matches!(
        outcome.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    harness.shutdown().await;
}

#[tokio::test]
async fn cancel_turn_discards_sends_waiting_for_the_model_catalog() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let outcome = wait_for_catalog(&harness, &session, CancellationToken::new()).await;
    let held = send(&harness, &session, "held");
    held_until(&harness, &session, 1).await;

    assert!(
        hang_guard(harness.handle.cancel_turn(session.clone()))
            .await
            .unwrap()
            .unwrap()
    );
    assert!(cancelled(hang_guard(outcome).await.unwrap().unwrap()));
    assert!(cancelled(hang_guard(held).await.unwrap().unwrap()));
    assert_eq!(started(&harness.events.snapshot(), &session), 0);
    harness.shutdown().await;
}

#[tokio::test]
async fn stop_rejects_a_send_waiting_for_the_model_catalog() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let outcome = wait_for_catalog(&harness, &session, CancellationToken::new()).await;

    hang_guard(harness.handle.shutdown())
        .await
        .unwrap()
        .unwrap();
    let error = hang_guard(outcome).await.unwrap().unwrap().unwrap_err();
    assert_eq!(error.kind, RuntimeErrorKind::Unavailable);
    harness.shutdown().await;
}

#[tokio::test]
async fn sends_held_behind_a_catalog_wait_keep_their_order_through_preparation() {
    let harness = RuntimeTestHarness::new(vec![
        vec![ScriptedChunk::plain("first reply")],
        vec![ScriptedChunk::plain("second reply")],
    ])
    .await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    drop(wait_for_catalog(&harness, &session, CancellationToken::new()).await);
    let first = send(&harness, &session, "first");
    held_until(&harness, &session, 1).await;
    harness
        .runtime
        .with_session_actor(&session, |actor| {
            Box::pin(async move { actor.begin_test_preparation_after_catalog_wait() })
        })
        .await;
    let second = send(&harness, &session, "second");
    held_until(&harness, &session, 2).await;

    super::harness::release_preparation(&harness.runtime, &session).await;
    assert!(matches!(
        hang_guard(first).await.unwrap().unwrap().unwrap(),
        SubmitMessageOutcome::Started { .. }
    ));
    assert!(matches!(
        hang_guard(second).await.unwrap().unwrap().unwrap(),
        SubmitMessageOutcome::Queued { .. }
    ));
    harness.shutdown().await;
}

#[tokio::test]
async fn cancelling_a_held_send_rejects_it_and_leaves_the_waiting_send() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let mut outcome = wait_for_catalog(&harness, &session, CancellationToken::new()).await;
    let cancel = CancellationToken::new();
    let held = {
        let handle = harness.handle.clone();
        let session = session.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            handle
                .send_content_cancellable(
                    session,
                    "held".into(),
                    "mock-model".into(),
                    "mock".into(),
                    Default::default(),
                    cancel,
                )
                .await
        })
    };
    held_until(&harness, &session, 1).await;

    cancel.cancel();
    assert!(cancelled(hang_guard(held).await.unwrap().unwrap()));
    assert!(matches!(
        outcome.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    harness.shutdown().await;
}
