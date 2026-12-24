use kraai_types::{ConversationItem, SessionId};

use super::harness::{RuntimeTestHarness, ScriptedChunk, create_session_with_profile};
use crate::Event;

async fn run_turn(scripts: Vec<Vec<ScriptedChunk>>) -> (RuntimeTestHarness, SessionId, Vec<Event>) {
    let harness = RuntimeTestHarness::new(scripts).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    harness
        .handle
        .send_message(
            session_id.clone(),
            "work on the task".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    let events = harness
        .events
        .wait_for("turn end", |events| {
            events.iter().any(|event| {
                matches!(event, Event::TurnCompleted { session_id: id } | Event::StreamError { session_id: id, .. } if id == &session_id)
            })
        })
        .await;
    (harness, session_id, events)
}

fn notices(harness: &RuntimeTestHarness) -> Vec<usize> {
    harness
        .provider_requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            request
                .messages
                .iter()
                .filter(|item| {
                    matches!(&***item, ConversationItem::FileContext { text } if text.contains("previous response was empty"))
                })
                .count()
        })
        .collect()
}

fn restarts(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| {
            let Event::StreamRestarted { reason, .. } = event else {
                return None;
            };
            Some(reason.as_str())
        })
        .collect()
}

#[tokio::test]
async fn an_empty_response_is_retried_with_a_notice() {
    let (harness, session_id, events) = run_turn(vec![
        vec![ScriptedChunk::reasoning(
            serde_json::json!({"summary": "thinking"}),
        )],
        vec![ScriptedChunk::plain("done")],
    ])
    .await;
    assert_eq!(notices(&harness), [0, 1]);
    assert_eq!(restarts(&events), ["The response was empty"]);
    let retried = harness.provider_requests.lock().unwrap()[1].clone();
    let sent = super::harness::sent_layout(&harness.runtime, &session_id)
        .await
        .unwrap();
    assert!(super::harness::describes(&sent, &retried));
    let text = events
        .iter()
        .filter_map(|event| super::harness::streamed_text(event, &session_id))
        .collect::<String>();
    assert_eq!(text, "done");
    harness.shutdown().await;
}

#[tokio::test]
async fn whitespace_counts_as_an_empty_response() {
    let (harness, _, events) = run_turn(vec![
        vec![ScriptedChunk::plain("\n\n")],
        vec![ScriptedChunk::plain("done")],
    ])
    .await;
    assert_eq!(notices(&harness), [0, 1]);
    assert_eq!(restarts(&events).len(), 1);
    harness.shutdown().await;
}

#[tokio::test]
async fn repeated_empty_responses_fail_the_turn() {
    let (harness, session_id, events) = run_turn(vec![Vec::new(), Vec::new(), Vec::new()]).await;
    assert_eq!(notices(&harness), [0, 1, 1]);
    assert_eq!(restarts(&events).len(), 2);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::StreamError { session_id: id, error, .. }
            if id == &session_id && error == "The model sent 3 empty responses in a row"
    )));
    let snapshot = harness
        .handle
        .get_session_snapshot(session_id)
        .await
        .unwrap();
    assert!(!snapshot.session.is_running);
    harness.shutdown().await;
}

#[tokio::test]
async fn a_request_that_fails_to_start_keeps_the_last_sent_layout() {
    let (harness, session_id, _) = run_turn(vec![vec![ScriptedChunk::plain("done")]]).await;
    let first = harness.provider_requests.lock().unwrap()[0].clone();
    let sent = super::harness::sent_layout(&harness.runtime, &session_id)
        .await
        .unwrap();
    assert!(super::harness::describes(&sent, &first));
    harness
        .handle
        .send_message(
            session_id.clone(),
            "no stream is left for this one".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    harness
        .events
        .wait_for("failed start", |events| {
            events.iter().any(|event| {
                matches!(event, Event::StreamError { session_id: id, .. } if id == &session_id)
            })
        })
        .await;
    assert_eq!(
        super::harness::sent_layout(&harness.runtime, &session_id).await,
        Some(sent)
    );
    harness.shutdown().await;
}
