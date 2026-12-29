use super::*;
use crate::CreateSessionRequest;
use kraai_test_support::hang_guard;

#[tokio::test]
async fn image_pressure_and_disconnect_preserve_accepted_writes() {
    let root = tempfile::tempdir().unwrap();
    let config = Configuration {
        agent_profiles: std::env::var_os("KRAAI_AGENT_PROFILES").map(PathBuf::from),
        provider_config: root.path().join("providers.toml"),
        mcp_config: root.path().join("mcp.toml"),
        script_roots: Vec::new(),
        nushell_host: None,
    };
    std::fs::write(&config.provider_config, "").unwrap();
    let host = Host::start(root.path(), &config, Some(br#"{"openai":{"models":{}}}"#))
        .await
        .unwrap();
    let (sink, mut replies) = Sink::channel(false);
    let budget = Arc::new(Semaphore::new(0));
    let mut requests = Vec::new();
    for frame in [
        Incoming::Request(1, Request::ImportImage { bytes: vec![1] }),
        Incoming::Request(
            2,
            Request::CreateSession {
                request: CreateSessionRequest {
                    workspace_dir: None,
                    profile_id: None,
                },
            },
        ),
        Incoming::Disconnect,
    ] {
        write_frame(&mut requests, &frame).await.unwrap();
    }
    hang_guard(host.requests(
        1,
        root.path().to_str().unwrap(),
        Arc::default(),
        &mut requests.as_slice(),
        sink,
        &budget,
    ))
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(replies.recv().await.map(|frame| frame.message), Some(Outgoing::Response(1, Err(error))) if error.message == "Too many image requests")
    );
    let Some(Outgoing::Response(2, Ok(session))) = replies.recv().await.map(|frame| frame.message)
    else {
        panic!("missing committed session");
    };
    let id = serde_json::from_str(session.get()).unwrap();
    assert!(host.runtime.load_session(id).await.unwrap());
    assert!(replies.recv().await.map(|frame| frame.message).is_none());
    host.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn batched_output_preserves_frames_and_returns_exact_response_credit() {
    let (output, mut messages) = Sink::channel(false);
    let sizes = [4, 200, 70_000, 3, 8_000];
    let mut charged = 0;
    for (id, size) in sizes.into_iter().enumerate() {
        let reply = serde_json::value::to_raw_value(&"x".repeat(size)).unwrap();
        let frame = Outgoing::Response(id as u64, Ok(reply));
        charged += response_charge(&frame);
        assert!(output.enqueue(frame));
    }
    drop(output);
    let mut bytes = Vec::new();
    let budget = Semaphore::new(0);
    send_output(&mut bytes, &mut messages, &budget)
        .await
        .unwrap();
    assert_eq!(budget.available_permits(), charged);
    for capacity in [1, 128, 8192, bytes.len()] {
        let mut reader = tokio::io::BufReader::with_capacity(capacity, bytes.as_slice());
        for (id, size) in sizes.into_iter().enumerate() {
            let Outgoing::Response(serial, Ok(value)) =
                super::super::read_buffered(&mut reader).await.unwrap()
            else {
                panic!("missing response");
            };
            assert_eq!(serial, id as u64);
            assert_eq!(
                serde_json::from_str::<String>(value.get()).unwrap(),
                "x".repeat(size)
            );
        }
        assert!(reader.buffer().is_empty());
        assert!(reader.get_ref().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn listener_recovers_after_a_failed_accept_without_spinning() {
    let start = tokio::time::Instant::now();
    let mut attempts = 0;
    let accepted = accept_client(async || {
        attempts += 1;
        match attempts {
            1 => Err(std::io::ErrorKind::ConnectionAborted.into()),
            2 => Err(std::io::ErrorKind::OutOfMemory.into()),
            _ => Ok(attempts),
        }
    })
    .await;
    assert_eq!(accepted, 3);
    assert!(start.elapsed() >= Duration::from_millis(200));
}

#[test]
fn open_session_routes_include_observers_and_closed_but_active_turns() {
    use crate::handle::RuntimeEventSender;
    use kraai_types::{ModelId, ProviderId, SessionId};

    let events = RuntimeEventSender::new(1);
    let attach = |id, open_sessions_only| {
        let (sink, rx) = Sink::channel(open_sessions_only);
        events.register(
            id,
            super::super::SubscriptionUpdate {
                global: true,
                ..Default::default()
            },
            &sink,
        );
        rx
    };
    let mut ui = attach(1, true);
    let mut global = attach(2, false);
    let session_id = SessionId::new("test");
    let emit = || {
        events.send(crate::Event::ItemDelta {
            session_id: session_id.clone(),
            message_id: "answer".into(),
            item_index: 0,
            delta: "text".into(),
        })
    };
    let env = Arc::default();
    let close = Request::CloseSession {
        session_id: session_id.clone(),
    };
    emit();
    assert!(ui.try_recv().is_err());
    assert!(matches!(
        global.try_recv().map(|frame| frame.message),
        Ok(Outgoing::Event(_))
    ));
    events
        .reserve(
            &Request::LoadSession {
                session_id: session_id.clone(),
            },
            1,
            &env,
        )
        .unwrap();
    emit();
    assert!(matches!(
        ui.try_recv().map(|frame| frame.message),
        Ok(Outgoing::Event(_))
    ));
    events.reserve(&close, 1, &env).unwrap();
    emit();
    assert!(ui.try_recv().is_err());

    let send = Request::SendMessage {
        session_id: session_id.clone(),
        message: "test".into(),
        model_id: ModelId::new("model"),
        provider_id: ProviderId::new("provider"),
        options: Default::default(),
        queue: true,
    };
    while global.try_recv().is_ok() {}
    for accepted in [false, true] {
        let reservation = events.reserve(&send, 1, &env).unwrap().unwrap();
        assert!(events.read_only(&session_id, Some(2)));
        events.settle(reservation, accepted);
        assert_eq!(events.read_only(&session_id, Some(2)), accepted);
        assert!(
            matches!(global.try_recv().map(|frame| frame.message), Ok(Outgoing::Event(update)) if matches!(update.event, crate::Event::HistoryUpdated { .. }))
        );
    }
    let reservation = events.reserve(&close, 1, &env).unwrap().unwrap();
    events.settle(reservation, true);
    emit();
    assert!(matches!(
        ui.try_recv().map(|frame| frame.message),
        Ok(Outgoing::Event(_))
    ));
    events.release_closed(&session_id, || Some(()));
    emit();
    assert!(ui.try_recv().is_err());
    events.notify_observers(session_id.clone(), 2);
    assert!(
        matches!(ui.try_recv().map(|frame| frame.message), Ok(Outgoing::Event(update)) if matches!(update.event, crate::Event::HistoryUpdated { .. }))
    );
}

#[tokio::test]
async fn oversized_credit_is_held_until_the_socket_write_completes() {
    use crate::{Event, RuntimeEvent};

    let (output, mut messages) = Sink::channel(false);
    let mut delta = String::with_capacity(33 * 1024 * 1024);
    delta.push_str("small wire representation");
    let event = Arc::new(RuntimeEvent {
        sequence: 1,
        event: Event::ItemDelta {
            session_id: kraai_types::SessionId::new("session"),
            message_id: "message".into(),
            item_index: 0,
            delta,
        },
    });
    let enqueue = || output.enqueue(Outgoing::Event(event.clone()));
    assert!(enqueue());
    let (mut writer, mut reader) = tokio::io::duplex(1);
    let budget = Semaphore::new(0);
    let mut sending = std::pin::pin!(send_output(&mut writer, &mut messages, &budget));
    assert!(futures::poll!(&mut sending).is_pending());
    assert!(!enqueue());
    let frame = hang_guard(async {
        tokio::select! {
            frame = super::super::read_frame::<Outgoing>(&mut reader) => frame.unwrap(),
            result = &mut sending => panic!("unexpected writer exit: {result:?}"),
        }
    })
    .await
    .unwrap();
    assert!(matches!(frame, Outgoing::Event(received) if received.sequence == 1));
    assert!(futures::poll!(&mut sending).is_pending());
    assert!(enqueue());
}
