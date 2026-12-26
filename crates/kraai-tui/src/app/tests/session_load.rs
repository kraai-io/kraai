use super::{RuntimeRequest, RuntimeResponse, TestHarness, session_snapshot, test_harness};
use crate::app::types::UiMode;
use crossbeam_channel::unbounded;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn begin_load(harness: &mut TestHarness) -> (u64, kraai_types::SessionId) {
    harness.app.state.sessions.list = vec![session_snapshot(None).session];
    harness.app.state.mode = UiMode::Sessions;
    harness.app.state.sheet.index = 1;
    harness
        .app
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    harness
        .drain_requests()
        .into_iter()
        .find_map(|request| {
            if let RuntimeRequest::LoadSession {
                load_id,
                session_id,
            } = request
            {
                Some((load_id, session_id))
            } else {
                None
            }
        })
        .expect("session selection must request a load")
}

#[test]
fn new_chat_ignores_late_load_success_and_failure() {
    for result in [
        Ok(true),
        Ok(false),
        Err(kraai_runtime::RuntimeError::unavailable("load failed")),
    ] {
        let mut harness = test_harness();
        let (_event_tx, event_rx) = unbounded();
        let (response_tx, response_rx) = unbounded();
        harness.app.event_rx = event_rx;
        harness.app.runtime_rx = response_rx;
        let (load_id, session_id) = begin_load(&mut harness);
        harness
            .app
            .handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        harness
            .app
            .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(harness.app.state.current_session_id.is_none());
        harness
            .app
            .set_input_text(String::from("new conversation draft"));
        assert!(
            response_tx
                .send(RuntimeResponse::LoadSession {
                    load_id,
                    session_id: session_id.clone(),
                    result: result.clone(),
                })
                .is_ok()
        );

        assert!(matches!(harness.app.process_events(|| Ok(false)), Ok(true)));

        assert!(harness.app.state.current_session_id.is_none());
        assert_eq!(harness.app.state.mode, UiMode::Chat);
        assert_eq!(harness.app.state.composer.text, "new conversation draft");
        assert!(harness.app.state.errors.last.is_none());
        assert_eq!(
            closed_sessions(&harness),
            if matches!(result, Ok(true)) {
                vec![session_id]
            } else {
                Vec::new()
            }
        );
    }
}

fn closed_sessions(harness: &TestHarness) -> Vec<kraai_types::SessionId> {
    harness
        .drain_requests()
        .into_iter()
        .filter_map(|request| {
            if let RuntimeRequest::CloseSession { session_id } = request {
                Some(session_id)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn starting_a_new_chat_closes_the_open_one() {
    let mut harness = test_harness();
    let (load_id, session_id) = begin_load(&mut harness);
    harness
        .app
        .handle_runtime_response(RuntimeResponse::LoadSession {
            load_id,
            session_id: session_id.clone(),
            result: Ok(true),
        });
    assert!(closed_sessions(&harness).is_empty());
    harness.app.start_new_chat();
    assert_eq!(closed_sessions(&harness), [session_id]);
    harness.app.start_new_chat();
    assert!(closed_sessions(&harness).is_empty());
}

#[test]
fn a_load_that_a_failed_one_replaced_is_closed() {
    for failure in [
        Ok(false),
        Err(kraai_runtime::RuntimeError::unavailable("load failed")),
    ] {
        let mut harness = test_harness();
        let (load_id, session_id) = begin_load(&mut harness);
        let latest = kraai_types::SessionId::new("latest");
        harness.app.load_session(latest.clone());
        harness
            .app
            .handle_runtime_response(RuntimeResponse::LoadSession {
                load_id,
                session_id: session_id.clone(),
                result: Ok(true),
            });
        harness
            .app
            .handle_runtime_response(RuntimeResponse::LoadSession {
                load_id: load_id + 1,
                session_id: latest,
                result: failure,
            });
        assert!(harness.app.state.errors.last.is_some());
        assert_eq!(closed_sessions(&harness), [session_id]);
    }
}

#[test]
fn the_current_session_is_opened_again_when_the_latest_load_fails() {
    for failure in [
        Ok(false),
        Err(kraai_runtime::RuntimeError::unavailable("load failed")),
    ] {
        let mut harness = test_harness();
        let current = kraai_types::SessionId::new("current");
        harness.app.state.current_session_id = Some(current.clone());
        harness.app.set_input_text(String::from("draft"));
        let (load_id, session_id) = begin_load(&mut harness);
        let latest = kraai_types::SessionId::new("latest");
        harness.app.load_session(latest.clone());
        for (load_id, session_id, result) in [
            (load_id, session_id, Ok(true)),
            (load_id + 1, latest, failure),
        ] {
            harness
                .app
                .handle_runtime_response(RuntimeResponse::LoadSession {
                    load_id,
                    session_id,
                    result,
                });
        }
        let reopened = harness.drain_requests().into_iter().find_map(|request| {
            if let RuntimeRequest::LoadSession {
                load_id: reopened,
                session_id,
            } = request
                && session_id == current
            {
                Some(reopened)
            } else {
                None
            }
        });
        let error = harness.app.state.errors.last.clone();
        assert!(error.is_some());
        harness
            .app
            .handle_runtime_response(RuntimeResponse::LoadSession {
                load_id: reopened.expect("the current session must be opened again"),
                session_id: current.clone(),
                result: Ok(true),
            });
        assert!(matches!(
            harness.drain_requests().as_slice(),
            [RuntimeRequest::GetSessionSnapshot { session_id }] if session_id == &current
        ));
        assert_eq!(harness.app.state.current_session_id, Some(current));
        assert_eq!(harness.app.state.composer.text, "draft");
        assert_eq!(harness.app.state.errors.last, error);
    }
}

#[test]
fn current_load_success_still_opens_and_synchronizes_the_session() {
    let mut harness = test_harness();
    let (load_id, session_id) = begin_load(&mut harness);
    harness
        .app
        .handle_runtime_response(RuntimeResponse::LoadSession {
            load_id,
            session_id: session_id.clone(),
            result: Ok(true),
        });

    assert_eq!(
        harness.app.state.current_session_id,
        Some(session_id.clone())
    );
    assert!(harness.drain_requests().iter().any(|request| matches!(
        request,
        RuntimeRequest::GetSessionSnapshot { session_id: requested } if requested == &session_id
    )));
}

#[test]
fn current_load_failure_keeps_existing_error_messages() {
    for (result, error) in [
        (Ok(false), Some("Session not found")),
        (
            Err(kraai_runtime::RuntimeError::unavailable("load failed")),
            Some("Failed to load session: load failed"),
        ),
    ] {
        let mut harness = test_harness();
        let (load_id, session_id) = begin_load(&mut harness);
        harness
            .app
            .handle_runtime_response(RuntimeResponse::LoadSession {
                load_id,
                session_id,
                result,
            });
        assert!(harness.app.state.current_session_id.is_none());
        assert_eq!(harness.app.state.errors.last.as_deref(), error);
        assert!(harness.app.state.sessions.pending_load.is_none());
    }
}

#[test]
fn only_the_latest_load_can_change_navigation_when_request_ids_wrap() {
    let mut harness = test_harness();
    harness.app.state.sessions.next_load_id = u64::MAX;
    let (previous_id, previous_session) = begin_load(&mut harness);
    let (current_id, current_session) = begin_load(&mut harness);
    assert_eq!(previous_id, u64::MAX);
    assert_eq!(current_id, 0);
    for result in [
        Ok(true),
        Ok(false),
        Err(kraai_runtime::RuntimeError::unavailable("old load failed")),
    ] {
        harness
            .app
            .handle_runtime_response(RuntimeResponse::LoadSession {
                load_id: previous_id,
                session_id: previous_session.clone(),
                result,
            });
        assert!(harness.app.state.current_session_id.is_none());
        assert!(harness.app.state.errors.last.is_none());
        assert_eq!(harness.app.state.mode, UiMode::Sessions);
        assert_eq!(
            harness.app.state.sessions.pending_load,
            Some((current_id, current_session.clone()))
        );
        assert!(closed_sessions(&harness).is_empty());
    }
    harness
        .app
        .handle_runtime_response(RuntimeResponse::LoadSession {
            load_id: current_id,
            session_id: current_session.clone(),
            result: Ok(true),
        });
    assert_eq!(harness.app.state.current_session_id, Some(current_session));
    assert!(harness.app.state.sessions.pending_load.is_none());
}

fn press(harness: &mut TestHarness, codes: &[KeyCode]) {
    for code in codes {
        harness
            .app
            .handle_key_event(KeyEvent::new(*code, KeyModifiers::NONE));
    }
}

#[test]
fn a_session_opens_only_once_its_deletion_has_failed() {
    let mut harness = test_harness();
    harness.app.state.sessions.list = vec![session_snapshot(None).session];
    let session_id = session_snapshot(None).session.id;
    harness.app.state.mode = UiMode::Sessions;
    harness.app.state.sheet.index = 1;
    press(
        &mut harness,
        &[
            KeyCode::Delete,
            KeyCode::Delete,
            KeyCode::Delete,
            KeyCode::Delete,
            KeyCode::Enter,
        ],
    );
    assert!(matches!(
        harness.drain_requests().as_slice(),
        [RuntimeRequest::DeleteSession { session_id: deleted }] if *deleted == session_id
    ));
    assert!(harness.app.state.sessions.pending_load.is_none());
    assert_eq!(
        harness.app.state.errors.last.as_deref(),
        Some("This session is being deleted")
    );

    harness
        .app
        .handle_runtime_response(RuntimeResponse::DeleteSession {
            session_id: session_id.clone(),
            result: Err(kraai_runtime::RuntimeError::unavailable("delete failed")),
        });
    press(&mut harness, &[KeyCode::Enter]);
    assert!(matches!(
        harness.drain_requests().as_slice(),
        [RuntimeRequest::LoadSession { session_id: loaded, .. }] if *loaded == session_id
    ));
}

#[test]
fn deleting_a_session_that_is_still_opening_keeps_the_current_one() {
    let mut harness = test_harness();
    let current = kraai_types::SessionId::new("current");
    harness.app.state.current_session_id = Some(current.clone());
    let (load_id, session_id) = begin_load(&mut harness);
    press(&mut harness, &[KeyCode::Delete, KeyCode::Delete]);
    assert!(matches!(
        harness.drain_requests().as_slice(),
        [
            RuntimeRequest::DeleteSession { session_id: deleted },
            RuntimeRequest::LoadSession { session_id: opened, .. },
        ] if *deleted == session_id && *opened == current
    ));
    for response in [
        RuntimeResponse::LoadSession {
            load_id,
            session_id: session_id.clone(),
            result: Ok(true),
        },
        RuntimeResponse::DeleteSession {
            session_id,
            result: Ok(()),
        },
    ] {
        harness.app.handle_runtime_response(response);
        assert_eq!(harness.app.state.current_session_id, Some(current.clone()));
    }
}
