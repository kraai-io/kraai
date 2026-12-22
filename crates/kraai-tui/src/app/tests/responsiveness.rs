use super::*;

#[test]
fn page_keys_follow_viewport_size_in_chat() {
    for height in [0, 1, 2, 20, 50] {
        let mut harness = test_harness();
        harness.app.state.chat.render_cache.borrow_mut().total_lines = 200;
        harness.app.state.chat.viewport_height = height;
        let bottom = 200 - usize::from(height);
        let step = usize::from(height.saturating_sub(2).max(1));

        harness
            .app
            .handle_key_event(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(harness.app.state.chat.scroll, bottom - step);
        assert!(!harness.app.state.chat.auto_scroll);
        harness
            .app
            .handle_key_event(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(harness.app.state.chat.scroll, bottom);
        assert!(harness.app.state.chat.auto_scroll);
    }
}

#[test]
fn pending_input_leaves_runtime_notifications_queued() {
    let mut harness = test_harness();
    let (tx, rx) = unbounded();
    harness.app.runtime_rx = rx;
    assert!(
        tx.send(RuntimeResponse::ProviderAuthStatus(Ok(Default::default())))
            .is_ok()
    );
    assert!(matches!(harness.app.process_events(|| Ok(true)), Ok(false)));
    assert_eq!(harness.app.runtime_rx.len(), 1);
    assert!(matches!(harness.app.process_events(|| Ok(false)), Ok(true)));
    assert!(harness.app.runtime_rx.is_empty());
}

#[test]
fn idle_wait_wakes_for_runtime_notifications() {
    let mut harness = test_harness();
    let (events_tx, events_rx) = unbounded();
    let (responses_tx, responses_rx) = unbounded();
    harness.app.event_rx = events_rx;
    harness.app.runtime_rx = responses_rx;
    let sender = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = responses_tx.send(RuntimeResponse::ProviderAuthStatus(Ok(Default::default())));
        events_tx
    });
    let started = std::time::Instant::now();
    assert!(matches!(harness.app.handle_events(None), Ok(false)));
    assert!(started.elapsed() < kraai_test_support::HANG_TIMEOUT);
    assert_eq!(harness.app.runtime_rx.len(), 1);
    assert!(sender.join().is_ok());
}

#[test]
fn background_panics_wake_the_ui_and_show_an_error() {
    let mut harness = test_harness();
    let (panics_tx, panics_rx) = unbounded();
    harness.app.event_rx = crossbeam_channel::never();
    harness.app.runtime_rx = crossbeam_channel::never();
    harness.app.set_background_panics(panics_rx);
    assert!(panics_tx.send(String::from("boom")).is_ok());
    let started = std::time::Instant::now();
    let timeout = kraai_test_support::HANG_TIMEOUT;
    assert!(matches!(harness.app.handle_events(Some(timeout)), Ok(true)));
    assert!(started.elapsed() < timeout);
    assert_eq!(
        harness.app.state.errors.last.as_deref(),
        Some("Background task panicked: boom")
    );
}

#[test]
fn disconnected_runtime_channels_do_not_wake_an_idle_wait() {
    let mut harness = test_harness();
    assert!(matches!(harness.app.process_events(|| Ok(false)), Ok(true)));
    assert!(harness.app.state.exit);
    let started = std::time::Instant::now();
    let timeout = std::time::Duration::from_millis(20);
    assert!(matches!(
        harness.app.handle_events(Some(timeout)),
        Ok(false)
    ));
    assert!(started.elapsed() >= timeout);
}

#[test]
fn runtime_backlog_yields_before_draining_the_queue() {
    let mut harness = test_harness();
    let (tx, rx) = unbounded();
    harness.app.runtime_rx = rx;
    for _ in 0..200 {
        assert!(
            tx.send(RuntimeResponse::ProviderAuthStatus(Ok(Default::default())))
                .is_ok()
        );
    }
    assert!(matches!(harness.app.process_events(|| Ok(false)), Ok(true)));
    assert!(harness.app.runtime_rx.len() >= 136);
}

#[test]
fn spent_batch_budget_still_processes_one_notification() {
    let mut harness = test_harness();
    harness.app.runtime_event_batch_budget = std::time::Duration::ZERO;
    let (tx, rx) = unbounded();
    harness.app.runtime_rx = rx;
    for _ in 0..3 {
        assert!(
            tx.send(RuntimeResponse::ProviderAuthStatus(Ok(Default::default())))
                .is_ok()
        );
    }
    assert!(matches!(harness.app.process_events(|| Ok(false)), Ok(true)));
    assert_eq!(harness.app.runtime_rx.len(), 2);
}

#[test]
fn input_arriving_during_runtime_processing_stops_the_batch() {
    let mut harness = test_harness();
    let (tx, rx) = unbounded();
    harness.app.runtime_rx = rx;
    for _ in 0..3 {
        assert!(
            tx.send(RuntimeResponse::ProviderAuthStatus(Ok(Default::default())))
                .is_ok()
        );
    }
    let mut polls = 0;
    assert!(matches!(
        harness.app.process_events(|| {
            polls += 1;
            Ok(polls >= 3)
        }),
        Ok(true)
    ));
    assert_eq!(harness.app.runtime_rx.len(), 2);
}

#[test]
fn chat_scroll_reaches_lines_beyond_u16_range() {
    let mut harness = test_harness();
    harness.app.state.chat.render_cache.borrow_mut().total_lines = 100_000;
    harness.app.state.chat.viewport_height = 20;

    harness.app.scroll_chat_to_bottom();
    assert_eq!(harness.app.state.chat.scroll, 99_980);
    harness
        .app
        .handle_key_event(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(harness.app.state.chat.scroll, 99_962);
}
