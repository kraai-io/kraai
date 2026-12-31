use super::*;

#[test]
fn scoped_subscribers_are_isolated_and_receive_service_failures() {
    let sender = RuntimeEventSender::new(2);
    let mut first = sender.subscribe_session(&SessionId::new("first"));
    let mut second = sender.subscribe_session(&SessionId::new("second"));
    for _ in 0..1025 {
        sender.send(Event::ItemDelta {
            session_id: SessionId::new("second"),
            message_id: "message".into(),
            item_index: 0,
            delta: "text".into(),
        });
    }
    assert!(matches!(
        first.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    assert!(matches!(
        second.try_recv(),
        Err(broadcast::error::TryRecvError::Lagged(_))
    ));
    sender.send(Event::ServiceError {
        error: crate::RuntimeError::unavailable("service stopped"),
    });
    assert!(matches!(
        first.try_recv().unwrap().event,
        Event::ServiceError { .. }
    ));
}

#[test]
fn streaming_traffic_cannot_displace_timer_updates() {
    let sender = RuntimeEventSender::new(2);
    let mut timers = sender.subscribe_timers();
    let session = SessionId::new("first");
    let mut scoped = sender.subscribe_session(&session);
    sender.send(Event::StreamStart {
        session_id: session.clone(),
        message_id: "message".into(),
    });
    assert!(matches!(
        scoped.try_recv().unwrap().event,
        Event::TurnTimingChanged { .. }
    ));
    for _ in 0..32 {
        sender.send(Event::ItemDelta {
            session_id: session.clone(),
            message_id: "message".into(),
            item_index: 0,
            delta: "text".into(),
        });
    }
    let other = SessionId::new("second");
    sender.resume_timer(&other);
    assert_eq!(timers.try_recv().unwrap(), session);
    assert_eq!(timers.try_recv().unwrap(), other);
    assert!(timers.is_empty());
}

#[test]
fn scoped_channels_preserve_order_and_release_detached_sessions() {
    let sender = RuntimeEventSender::new(4);
    let mut first = sender.subscribe_session(&SessionId::new("first"));
    let mut global = sender.subscribe();
    sender.send(Event::ItemDelta {
        session_id: SessionId::new("first"),
        message_id: "message".into(),
        item_index: 0,
        delta: "text".into(),
    });
    let scoped_event = first.try_recv_shared().unwrap();
    let global_event = global.try_recv_shared().unwrap();
    assert!(Arc::ptr_eq(&scoped_event, &global_event));
    assert!(sender.state.lock().unwrap().timer_updates.is_none());
    let other = first.resubscribe();
    drop(first);
    assert!(sender.has_session_subscribers(&SessionId::new("first")));
    drop(other);
    assert!(sender.state.lock().unwrap().sessions.is_empty());
    let _second = sender.subscribe_session(&SessionId::new("second"));
    let state = sender
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert!(!state.sessions.contains_key(&SessionId::new("first")));
    assert!(state.sessions.contains_key(&SessionId::new("second")));
    drop(state);
}

#[test]
fn replacing_a_scoped_receiver_before_or_after_cleanup_keeps_one_subscription() {
    let sender = RuntimeEventSender::new(1);
    let session = SessionId::new("session");
    let mut changed = sender.watch_interest();
    let RuntimeEventReceiver(receiver, cleanup) = sender.subscribe_session(&session);
    drop(receiver);
    let replacement = sender.subscribe_session(&session);
    drop(cleanup);
    assert_eq!(
        sender.take_interest(&mut changed).0.session_changes,
        [(session.clone(), true)].into()
    );

    drop(replacement);
    let replacement = sender.subscribe_session(&session);
    let other = replacement.resubscribe();
    drop(replacement);
    assert!(
        sender
            .take_interest(&mut changed)
            .0
            .session_changes
            .is_empty()
    );
    drop(other);
    assert_eq!(
        sender.take_interest(&mut changed).0.session_changes,
        [(session, false)].into()
    );
}

#[test]
fn reconnect_discards_pending_changes_and_starts_with_live_sessions() {
    let sender = RuntimeEventSender::new(1);
    let closed = sender.subscribe_session(&SessionId::new("closed"));
    let mut changed = sender.watch_interest();
    assert_eq!(
        sender.take_interest(&mut changed).0.session_changes.len(),
        1
    );
    drop(closed);
    let live = SessionId::new("live");
    let _receiver = sender.subscribe_session(&live);
    sender.unwatch_interest(&changed);
    assert!(sender.state.lock().unwrap().session_changes.is_empty());
    let mut reconnected = sender.watch_interest();
    assert_eq!(
        sender.take_interest(&mut reconnected).0.session_changes,
        [(live, true)].into()
    );
}

#[test]
fn pausing_and_finishing_without_a_start_retains_no_timer() {
    let sender = RuntimeEventSender::new(8);
    let session = SessionId::new("session");
    let mut events = sender.subscribe_session(&session);
    sender.send(Event::ScriptApprovalRequested {
        session_id: session.clone(),
        script: crate::PendingScriptInfo {
            execution_id: "execution".into(),
            call_id: "call".into(),
            source: "ls".into(),
            requested_capabilities: Vec::new(),
            capability_additions: Vec::new(),
            timeout_millis: 1000,
        },
    });
    assert!(matches!(
        events.try_recv().unwrap().event,
        Event::ScriptApprovalRequested { .. }
    ));
    assert!(sender.state.lock().unwrap().timers.is_empty());

    sender.finish_turn(&session);
    assert!(matches!(
        events.try_recv().unwrap().event,
        Event::TurnTimingChanged { timer, .. } if timer == crate::TurnTimer::default()
    ));
    assert!(sender.state.lock().unwrap().timers.is_empty());
    assert_eq!(
        sender.turn_snapshot(&session).timer,
        crate::TurnTimer::default()
    );
}

#[test]
fn terminal_events_do_not_finish_a_turn_before_cleanup() {
    let sender = RuntimeEventSender::new(16);
    sender.resume_timer(&SessionId::new("session"));
    let timer = sender.turn_snapshot(&SessionId::new("session")).timer;
    for event in [
        Event::StreamError {
            session_id: SessionId::new("session"),
            message_id: "message".into(),
            error: "rollback failed".into(),
        },
        Event::ContinuationFailed {
            session_id: SessionId::new("session"),
            error: "rollback failed".into(),
        },
        Event::StreamCancelled {
            session_id: SessionId::new("session"),
            message_id: "message".into(),
        },
    ] {
        sender.send(event);
        assert_eq!(
            sender.turn_snapshot(&SessionId::new("session")).timer,
            timer
        );
    }
    sender.finish_turn(&SessionId::new("session"));
    assert!(
        sender
            .turn_snapshot(&SessionId::new("session"))
            .timer
            .elapsed(std::time::Instant::now())
            .is_none()
    );
}

#[test]
fn turn_outcome_follows_the_latest_turn() {
    let sender = RuntimeEventSender::new(16);
    let session = SessionId::new("session");
    let outcome = || sender.turn_snapshot(&session).outcome;
    let start = || Event::StreamStart {
        session_id: session.clone(),
        message_id: "message".into(),
    };
    sender.send(Event::StreamError {
        session_id: session.clone(),
        message_id: "message".into(),
        error: "rate limited".into(),
    });
    assert!(matches!(
        outcome(),
        Some(crate::TurnOutcome::Failed { error }) if error.message == "rate limited"
    ));
    sender.send(start());
    assert_eq!(outcome(), None);
    sender.send(Event::TurnCompleted {
        session_id: session.clone(),
    });
    assert_eq!(outcome(), Some(crate::TurnOutcome::Completed));
    sender.send(start());
    sender.send(Event::StreamCancelled {
        session_id: session.clone(),
        message_id: "message".into(),
    });
    assert_eq!(outcome(), Some(crate::TurnOutcome::Cancelled));
    sender.clear_outcome(&session);
    assert_eq!(outcome(), None);
    sender.send(Event::TurnCompleted {
        session_id: session.clone(),
    });
    sender.forget_session(&session);
    assert_eq!(outcome(), None);
}

#[test]
fn session_timing_survives_detaching_and_other_session_activity() {
    let sender = RuntimeEventSender::new(16);
    let receiver = sender.subscribe();
    sender.send(Event::StreamStart {
        session_id: SessionId::new("first"),
        message_id: "message".into(),
    });
    let first = sender.turn_snapshot(&SessionId::new("first")).timer;
    drop(receiver);
    sender.send(Event::StreamStart {
        session_id: SessionId::new("second"),
        message_id: "other".into(),
    });
    sender.send(Event::StreamCancelled {
        session_id: SessionId::new("second"),
        message_id: "other".into(),
    });
    let _receiver = sender.subscribe();
    assert_eq!(sender.turn_snapshot(&SessionId::new("first")).timer, first);
    assert!(first.elapsed(std::time::Instant::now()).is_some());
    sender.finish_turn(&SessionId::new("first"));
    let finished = sender.turn_snapshot(&SessionId::new("first")).timer;
    assert!(finished.elapsed(std::time::Instant::now()).is_none());
    assert!(finished.last_duration().is_some());
}

#[test]
fn concurrent_producers_publish_in_sequence_order() {
    const PRODUCERS: usize = 8;
    const EVENTS_PER_PRODUCER: usize = 10_000;
    let sender = RuntimeEventSender::new(PRODUCERS * EVENTS_PER_PRODUCER);
    let mut receiver = sender.subscribe();
    let start = std::sync::Barrier::new(PRODUCERS);
    std::thread::scope(|scope| {
        for _ in 0..PRODUCERS {
            let sender = sender.clone();
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for _ in 0..EVENTS_PER_PRODUCER {
                    sender.send(Event::ConfigLoaded);
                }
            });
        }
    });
    for expected in 1..=(PRODUCERS * EVENTS_PER_PRODUCER) as u64 {
        assert_eq!(
            receiver.try_recv().map(|event| event.sequence),
            Ok(expected)
        );
    }
    assert_eq!(
        sender.latest_sequence(),
        (PRODUCERS * EVENTS_PER_PRODUCER) as u64
    );
    assert!(matches!(
        receiver.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
}

#[test]
fn a_retry_wait_lasts_until_its_delay_or_the_turn_ends() {
    let sender = RuntimeEventSender::new(4);
    let session = SessionId::new("session");
    let until = || sender.turn_snapshot(&session).retry_until;
    let retry = |delay_seconds| Event::ProviderRetryScheduled {
        session_id: session.clone(),
        provider_id: String::new(),
        model_id: String::new(),
        operation: String::from("stream"),
        retry_number: 1,
        delay_seconds,
        reason: String::new(),
    };
    assert_eq!(until(), None);

    let before = std::time::Instant::now();
    sender.send(retry(60));
    let deadline = until().unwrap();
    assert!(deadline >= before + std::time::Duration::from_secs(60));
    assert!(deadline <= std::time::Instant::now() + std::time::Duration::from_secs(60));
    assert_eq!(
        sender.turn_snapshot(&SessionId::new("other")).retry_until,
        None
    );
    sender.send(Event::ItemDelta {
        session_id: session.clone(),
        message_id: "message".into(),
        item_index: 0,
        delta: "text".into(),
    });
    assert_eq!(until(), Some(deadline));

    sender.send(Event::StreamError {
        session_id: session.clone(),
        message_id: "message".into(),
        error: "failed".into(),
    });
    assert_eq!(until(), None);

    sender.send(retry(60));
    sender.finish_turn(&session);
    assert_eq!(until(), None);

    sender.send(retry(60));
    sender.send(retry(u64::MAX));
    assert_eq!(until(), None);
}

#[test]
fn config_notifications_do_not_subscribe_to_streaming_traffic() {
    let sender = RuntimeEventSender::new(2);
    let mut updates = sender.subscribe_config();
    let id = SessionId::new("session");
    let mut scoped = sender.subscribe_session(&id);
    for _ in 0..8 {
        sender.send(Event::ItemDelta {
            session_id: id.clone(),
            message_id: "message".into(),
            item_index: 0,
            delta: "text".into(),
        });
        assert!(matches!(
            scoped.try_recv().unwrap().event,
            Event::ItemDelta { .. }
        ));
    }
    assert!(updates.is_empty());
    assert!(sender.state.lock().unwrap().tx.is_none());
    let mut all = sender.subscribe();
    for event in [Event::ConfigLoaded, Event::ModelsUpdated] {
        sender.send(event);
        updates.try_recv().unwrap();
        all.try_recv().unwrap();
    }
    assert!(scoped.is_empty());
}

#[test]
fn remote_service_warnings_only_reach_global_subscribers() {
    let events = RuntimeEventSender::new(4);
    let mut global = events.subscribe();
    let mut scoped = events.subscribe_session(&SessionId::new("chat"));
    events.forward(Arc::new(RuntimeEvent {
        sequence: 1,
        event: Event::ServiceError {
            error: crate::RuntimeError::unavailable("Model refresh failed"),
        },
    }));
    assert_eq!(global.try_recv().unwrap().sequence, 1);
    assert!(scoped.is_empty());
    events.send(Event::ServiceError {
        error: crate::RuntimeError::unavailable("Connection lost"),
    });
    assert_eq!(scoped.try_recv().unwrap().sequence, 2);
}

#[tokio::test]
async fn scoped_backlogs_yield_to_other_sessions_before_draining() {
    let sender = RuntimeEventSender::new(1024);
    let session = SessionId::new("busy");
    let mut receiver = sender.subscribe_session(&session);
    for _ in 0..1024 {
        sender.send(Event::HistoryUpdated {
            session_id: session.clone(),
        });
    }
    let progress = std::cell::Cell::new(0);
    let (_, observed) = tokio::join!(
        biased;
        async {
            while !receiver.is_empty() {
                receiver.recv().await.unwrap();
                progress.set(progress.get() + 1);
            }
        },
        async { progress.get() },
    );
    assert_eq!(progress.get(), 1024);
    assert!(observed < progress.get());
}
