use kraai_test_support::hang_guard;
use kraai_types::{ModelId, ModelSelection, ProviderId, SessionId};
use tokio::sync::oneshot;

use super::harness::{RuntimeTestHarness, ScriptedChunk, create_session_with_profile};
use crate::runtime::session::SessionMessage;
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
    message: &str,
) -> oneshot::Receiver<RuntimeResult<SubmitMessageOutcome>> {
    let message = message.into();
    let (response, outcome) = oneshot::channel();
    harness
        .runtime
        .with_session_actor(session, move |actor| {
            Box::pin(async move { actor.begin_test_catalog_wait(message, selection(), response) })
        })
        .await;
    outcome
}

fn started(events: &[Event], session: &SessionId) -> usize {
    events
        .iter()
        .filter(
            |event| matches!(event, Event::StreamStart { session_id, .. } if session_id == session),
        )
        .count()
}

#[tokio::test]
async fn cancel_drops_a_send_waiting_for_the_model_catalog() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let outcome = wait_for_catalog(&harness, &session, "hello").await;

    assert!(
        hang_guard(harness.handle.cancel_stream(session.clone()))
            .await
            .unwrap()
            .unwrap()
    );
    let error = hang_guard(outcome).await.unwrap().unwrap().unwrap_err();
    assert_eq!(error.kind, RuntimeErrorKind::Conflict);
    assert_eq!(started(&harness.events.snapshot(), &session), 0);
    harness.shutdown().await;
}

#[tokio::test]
async fn stop_rejects_a_send_waiting_for_the_model_catalog() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let outcome = wait_for_catalog(&harness, &session, "hello").await;

    hang_guard(harness.handle.shutdown())
        .await
        .unwrap()
        .unwrap();
    let error = hang_guard(outcome).await.unwrap().unwrap().unwrap_err();
    assert_eq!(error.kind, RuntimeErrorKind::Unavailable);
    harness.shutdown().await;
}

#[tokio::test]
async fn sends_behind_a_catalog_wait_run_in_order_once_the_catalog_is_ready() {
    let harness = RuntimeTestHarness::new(vec![
        vec![ScriptedChunk::plain("first reply")],
        vec![ScriptedChunk::plain("second reply")],
    ])
    .await;
    let session = create_session_with_profile(&harness.handle, "test-profile").await;
    let first = wait_for_catalog(&harness, &session, "first").await;
    let handle = harness.handle.clone();
    let second_session = session.clone();
    let second = tokio::spawn(async move {
        handle
            .send_message(
                second_session,
                "second".into(),
                "mock-model".into(),
                "mock".into(),
                Default::default(),
            )
            .await
    });
    hang_guard(async {
        while harness
            .runtime
            .with_session_actor(&session, |actor| {
                Box::pin(async move { actor.deferred_messages() == 0 })
            })
            .await
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!second.is_finished());

    harness
        .runtime
        .with_session_actor(&session, |actor| {
            Box::pin(async move {
                let _ = actor.test_mailbox().send(SessionMessage::CatalogReady);
            })
        })
        .await;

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
