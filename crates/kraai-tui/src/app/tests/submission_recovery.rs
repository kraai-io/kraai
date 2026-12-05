use super::*;
use kraai_execution_types::ImageAttachment;
use kraai_types::{ContentPart, MessageContent};

fn send(harness: &mut TestHarness, text: &str) -> MessageContent {
    let message = MessageContent(vec![
        ContentPart::Text { text: text.into() },
        ContentPart::Image {
            image: ImageAttachment {
                id: "a".repeat(64),
                mime_type: "image/png".into(),
                width: 2,
                height: 3,
                byte_length: 100,
            },
        },
    ]);
    harness.app.dispatch_send_message(
        SessionId::new("old"),
        message.clone(),
        "model".into(),
        "provider".into(),
        Default::default(),
        crate::app::types::SubmissionSource::Pending,
    );
    message
}

#[test]
fn failed_send_is_recovered_only_in_its_session() {
    let mut harness = test_harness();
    harness.app.reset_chat_session(Some(SessionId::new("old")));
    let message = send(&mut harness, "old message");
    harness.app.start_new_chat();
    harness.app.set_input_text("new draft".into());
    harness
        .app
        .handle_runtime_response(RuntimeResponse::SendMessage {
            session_id: SessionId::new("old"),
            result: Err(kraai_runtime::RuntimeError::unavailable("failed")),
        });
    assert_eq!(harness.app.state.composer.text, "new draft");
    assert_eq!(harness.app.state.composer.images.len(), 0);
    harness.app.reset_chat_session(Some(SessionId::new("old")));
    assert_eq!(
        harness
            .app
            .compose_message(&harness.app.state.composer.text),
        message
    );
    assert!(harness.app.state.sessions.failed_messages.is_empty());
}

#[test]
fn background_failure_preserves_foreground_pending_send_and_stream() {
    let mut harness = test_harness();
    harness.app.reset_chat_session(Some(SessionId::new("old")));
    send(&mut harness, "old message");
    harness.app.reset_chat_session(Some(SessionId::new("new")));
    harness.app.dispatch_send_message(
        SessionId::new("new"),
        "new message".into(),
        "model".into(),
        "provider".into(),
        Default::default(),
        crate::app::types::SubmissionSource::Pending,
    );
    harness.app.set_input_text("next draft".into());
    harness
        .app
        .handle_runtime_response(RuntimeResponse::SendMessage {
            session_id: SessionId::new("old"),
            result: Err(kraai_runtime::RuntimeError::unavailable("failed")),
        });
    assert_eq!(harness.app.state.composer.text, "next draft");
    assert!(harness.app.state.turn.is_streaming);
    assert_eq!(harness.app.state.chat.optimistic_messages.len(), 1);
    assert_eq!(harness.app.state.sessions.pending_messages.len(), 1);
    assert!(
        harness
            .app
            .state
            .sessions
            .pending_messages
            .front()
            .is_some_and(|pending| pending.session_id == SessionId::new("new"))
    );
    harness
        .app
        .handle_runtime_response(RuntimeResponse::SendMessage {
            session_id: SessionId::new("new"),
            result: Ok(kraai_runtime::SubmitMessageOutcome::Started {
                message_id: "new-message".into(),
            }),
        });
    assert!(harness.app.state.sessions.pending_messages.is_empty());
    assert_eq!(harness.app.state.composer.text, "next draft");
}

#[test]
fn disconnected_background_submissions_recover_in_submission_order() {
    let mut harness = test_harness();
    harness.app.reset_chat_session(Some(SessionId::new("old")));
    let first = send(&mut harness, "first");
    let second = send(&mut harness, "second");
    harness.app.reset_chat_session(Some(SessionId::new("new")));
    harness.app.set_input_text("new draft".into());
    harness.app.handle_runtime_bridge_disconnect();
    assert_eq!(harness.app.state.composer.text, "new draft");
    harness.app.reset_chat_session(Some(SessionId::new("old")));
    let mut expected = first.0;
    expected.push(ContentPart::Text {
        text: "\n\nsecond".into(),
    });
    expected.extend(
        second
            .0
            .into_iter()
            .filter(|part| matches!(part, ContentPart::Image { .. })),
    );
    assert_eq!(
        harness
            .app
            .compose_message(&harness.app.state.composer.text),
        MessageContent(expected)
    );
}

fn send_with_token(harness: &mut TestHarness) -> tokio_util::sync::CancellationToken {
    harness.app.reset_chat_session(Some(SessionId::new("old")));
    send(harness, "old message");
    harness
        .drain_requests()
        .into_iter()
        .find_map(|request| {
            if let RuntimeRequest::SendMessage { cancel, .. } = request {
                Some(cancel)
            } else {
                None
            }
        })
        .expect("missing send")
}

fn assert_escape_cancels(harness: &mut TestHarness, cancel: &tokio_util::sync::CancellationToken) {
    key(harness, KeyCode::Esc);
    assert!(cancel.is_cancelled());
    assert!(
        harness
            .drain_requests()
            .iter()
            .any(|request| matches!(request, RuntimeRequest::CancelStream { .. }))
    );
}

#[test]
fn escape_cancels_a_send_the_runtime_has_not_answered() {
    let mut harness = test_harness();
    let cancel = send_with_token(&mut harness);
    assert_escape_cancels(&mut harness, &cancel);
}

#[test]
fn escape_cancels_an_unanswered_send_after_the_session_reports_idle() {
    let mut harness = test_harness();
    let cancel = send_with_token(&mut harness);
    harness.app.state.turn.is_streaming = false;
    assert_escape_cancels(&mut harness, &cancel);
}
