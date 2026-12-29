use super::*;

#[test]
fn one_connection_can_buffer_a_full_multiplexed_round_before_the_reader_runs() {
    let (sink, mut output) = Sink::channel(false);
    let mut sequence = 0;
    let mut emit = |event| {
        sequence += 1;
        sink.send(&Arc::new(RuntimeEvent { sequence, event }));
    };
    for index in 0..128 {
        let session_id = SessionId::new(format!("session-{index}"));
        let message_id = format!("message-{index}");
        emit(Event::StreamStart {
            session_id: session_id.clone(),
            message_id: message_id.clone(),
        });
        for _ in 0..126 {
            emit(Event::ItemDelta {
                session_id: session_id.clone(),
                message_id: message_id.clone(),
                item_index: 0,
                delta: "x".repeat(128),
            });
        }
        emit(Event::StreamComplete {
            session_id: session_id.clone(),
            message_id,
        });
        emit(Event::TurnCompleted { session_id });
    }
    assert!(!sink.closed.is_cancelled());
    for expected in 1..=sequence {
        let Outgoing::Event(received) = output.try_recv().unwrap().message else {
            panic!("expected runtime event");
        };
        assert_eq!(received.sequence, expected);
    }
    assert_eq!(sink.credit.load(Ordering::Relaxed), QUEUE_BUDGET);
}

#[test]
fn sustained_backpressure_disconnects_only_the_stalled_sink() {
    let (slow, mut slow_reader) = Sink::channel(false);
    let (fast, mut fast_reader) = Sink::channel(false);
    let mut routes = Routes::default();
    for (id, sink) in [(1, &slow), (2, &fast)] {
        routes.register(
            id,
            SubscriptionUpdate {
                global: true,
                ..Default::default()
            },
            sink,
        );
    }
    let event = Arc::new(RuntimeEvent {
        sequence: 1,
        event: Event::ReasoningDelta {
            session_id: SessionId::new("session"),
            message_id: "message".into(),
            item_id: "item".into(),
            delta: "x".repeat(1024 * 1024),
        },
    });
    for _ in 0..33 {
        routes.publish(&event, None, |_, _| false);
        assert!(fast_reader.try_recv().is_ok());
    }
    assert!(slow.closed.is_cancelled());
    assert!(!fast.closed.is_cancelled());
    assert!(slow_reader.len() <= 32);
    while slow_reader.try_recv().is_ok() {}
    assert_eq!(slow.credit.load(Ordering::Relaxed), QUEUE_BUDGET);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_sessions_keep_per_session_order_and_return_all_queue_credit() {
    const SESSIONS: usize = 16;
    const CHUNKS: u64 = 128;
    let (sink, mut reader) = Sink::channel(false);
    let mut producers = tokio::task::JoinSet::new();
    for index in 0..SESSIONS {
        let sink = sink.clone();
        producers.spawn(async move {
            for sequence in 0..CHUNKS {
                sink.send(&Arc::new(RuntimeEvent {
                    sequence,
                    event: Event::ItemDelta {
                        session_id: SessionId::new(index.to_string()),
                        message_id: "reply".into(),
                        item_index: 0,
                        delta: "x".repeat(128),
                    },
                }));
                if sequence.is_multiple_of(16) {
                    tokio::task::yield_now().await;
                }
            }
        });
    }
    let credit = sink.credit.clone();
    let closed = sink.closed.clone();
    drop(sink);
    let mut received = [0; SESSIONS];
    while let Some(frame) = reader.recv().await {
        let Outgoing::Event(event) = frame.message else {
            panic!("expected runtime event");
        };
        let index: usize = event.event.session_id().unwrap().as_str().parse().unwrap();
        assert_eq!(event.sequence, received[index]);
        received[index] += 1;
    }
    producers.join_all().await;
    assert_eq!(received, [CHUNKS; SESSIONS]);
    assert!(!closed.is_cancelled());
    assert_eq!(credit.load(Ordering::Relaxed), QUEUE_BUDGET);
}

#[test]
fn large_messages_and_scripts_consume_queue_credit_by_retained_capacity() {
    use kraai_execution_types::{ScriptExecutionOutcome, ScriptExecutionStatus};
    use kraai_types::{
        AssistantItem, AssistantPhase, ConversationItem, Message, MessageId, MessageStatus,
    };

    const MIB: usize = 1024 * 1024;
    let session_id = SessionId::new("test");
    let upsert = |content| Event::MessageUpserted {
        session_id: session_id.clone(),
        message: Box::new(Message {
            id: MessageId::new("message"),
            parent_id: None,
            content,
            status: MessageStatus::Complete,
            agent_profile_id: None,
            generation: None,
        }),
    };
    for event in [
        upsert(ConversationItem::User {
            content: "x".repeat(MIB).into(),
        }),
        upsert(ConversationItem::Assistant {
            items: vec![AssistantItem::Text {
                phase: AssistantPhase::FinalAnswer,
                text: String::with_capacity(MIB),
            }],
        }),
        Event::ScriptPrepared {
            session_id: session_id.clone(),
            execution_id: "execution".into(),
            call_id: "call".into(),
            source: "x".repeat(MIB),
        },
        Event::ScriptResultReady {
            session_id: session_id.clone(),
            execution_id: "execution".into(),
            call_id: "call".into(),
            output: "x".repeat(MIB).into(),
            outcome: ScriptExecutionOutcome {
                status: ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
        },
    ] {
        let (sink, mut reader) = Sink::channel(false);
        let event = Arc::new(RuntimeEvent { sequence: 1, event });
        sink.send(&event);
        assert!(sink.credit.load(Ordering::Relaxed) <= QUEUE_BUDGET - MIB);
        for _ in 1..=QUEUE_BUDGET / MIB {
            sink.send(&event);
        }
        assert!(sink.closed.is_cancelled());
        assert!(reader.len() <= QUEUE_BUDGET / MIB);
        while reader.try_recv().is_ok() {}
        assert_eq!(sink.credit.load(Ordering::Relaxed), QUEUE_BUDGET);
    }
}

#[test]
fn a_large_prompt_leaves_room_for_normal_events_but_cannot_pile_up() {
    use kraai_types::{ConversationItem, Message, MessageId, MessageStatus};

    let session_id = SessionId::new("session");
    let prompt = Arc::new(RuntimeEvent {
        sequence: 2,
        event: Event::MessageUpserted {
            session_id: session_id.clone(),
            message: Box::new(Message {
                id: MessageId::new("prompt"),
                parent_id: None,
                content: ConversationItem::User {
                    content: "a".repeat(QUEUE_BUDGET + 1).into(),
                },
                status: MessageStatus::Complete,
                agent_profile_id: None,
                generation: None,
            }),
        },
    });
    let (sink, mut reader) = Sink::channel(false);
    sink.send(&Arc::new(RuntimeEvent {
        sequence: 1,
        event: Event::ConfigLoaded,
    }));
    sink.send(&prompt);
    sink.send(&Arc::new(RuntimeEvent {
        sequence: 3,
        event: Event::TurnCompleted { session_id },
    }));
    assert!(!sink.closed.is_cancelled());
    for expected in 1..=3 {
        assert!(
            matches!(reader.try_recv().unwrap().message, Outgoing::Event(event) if event.sequence == expected)
        );
    }
    assert_eq!(sink.credit.load(Ordering::Relaxed), QUEUE_BUDGET);
    sink.send(&prompt);
    assert!(!sink.closed.is_cancelled());
    sink.send(&prompt);
    assert!(sink.closed.is_cancelled());
    assert_eq!(reader.len(), 1);
}

#[test]
fn changing_scope_keeps_shared_subscriptions_and_delivers_each_event_once() {
    let mut routes = Routes::default();
    let (sink, mut reader) = Sink::channel(false);
    let a = SessionId::new("a");
    let b = SessionId::new("b");
    let c = SessionId::new("c");
    let publish = |routes: &Routes, session_id: &SessionId| {
        routes.publish(
            &Arc::new(RuntimeEvent {
                sequence: 1,
                event: Event::HistoryUpdated {
                    session_id: session_id.clone(),
                },
            }),
            None,
            |_, _| false,
        );
    };
    let (other, mut peer) = Sink::channel(false);
    routes.register(
        2,
        SubscriptionUpdate {
            session_changes: [(a.clone(), true)].into(),
            ..Default::default()
        },
        &other,
    );
    for (global, changes, sessions) in [
        (false, vec![(&a, true), (&b, true)], [&a, &b]),
        (false, vec![(&a, false), (&c, true)], [&b, &c]),
        (true, vec![(&a, true), (&b, false)], [&a, &c]),
        (false, vec![], [&a, &c]),
        (true, vec![], [&a, &c]),
    ] {
        routes.register(
            1,
            SubscriptionUpdate {
                global,
                config: true,
                session_changes: changes
                    .into_iter()
                    .map(|(id, add)| (id.clone(), add))
                    .collect(),
            },
            &sink,
        );
        routes.publish(
            &Arc::new(RuntimeEvent {
                sequence: 2,
                event: Event::ConfigLoaded,
            }),
            None,
            |_, _| false,
        );
        assert!(reader.try_recv().is_ok());
        assert!(reader.is_empty());
        assert!(peer.is_empty());
        for session in [&a, &b, &c] {
            publish(&routes, session);
            let scoped = sessions.contains(&session);
            assert_eq!(reader.try_recv().is_ok(), global || scoped);
            assert_eq!(
                routes.watches(session),
                session == &a || (!global && scoped)
            );
            assert!(reader.is_empty());
            assert_eq!(peer.try_recv().is_ok(), session == &a);
        }
    }
    routes.remove(1);
    assert!(routes.watches(&a));
    assert!(!routes.watches(&c));
    routes.remove(2);
    assert!(routes.scoped.is_empty());
    assert!(routes.sessions.is_empty());
    assert!(routes.is_empty());
}
