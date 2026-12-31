use std::sync::Arc;

use kraai_test_support::hang_guard;
use kraai_types::SessionId;
use tokio::io::DuplexStream;

use super::*;
use crate::RuntimeHandle;
use crate::handle::RuntimeLifecycle;

async fn next(server: &mut DuplexStream) -> Incoming {
    hang_guard(read_frame(server)).await.unwrap().unwrap()
}

async fn subscription(server: &mut DuplexStream) -> SubscriptionUpdate {
    let Incoming::Subscribe(interest) = next(server).await else {
        panic!("expected subscription");
    };
    interest
}

async fn client() -> (RuntimeHandle, DuplexStream) {
    client_with_exit(None).await
}

async fn client_with_exit(exit: Option<ServerExit>) -> (RuntimeHandle, DuplexStream) {
    let (stream, mut server) = tokio::io::duplex(256);
    let (command_tx, commands) = mpsc::channel(1);
    let (startup, startup_rx) = watch::channel(RuntimeStartupState::Starting);
    let (shutdown, _) = watch::channel(false);
    let lifecycle = Arc::new(RuntimeLifecycle::new(shutdown));
    let disconnect = lifecycle.client_disconnect();
    let events = RuntimeEventSender::new(1);
    let handle = RuntimeHandle {
        command_tx,
        event_tx: events.clone(),
        lifecycle: Some(lifecycle.clone()),
        startup_rx,
    };
    lifecycle.set_task(tokio::spawn(async move {
        if let Err(error) = session(stream, commands, &events, disconnect, &startup, exit).await {
            startup.send_replace(RuntimeStartupState::Failed(error.to_string()));
        }
    }));
    assert_eq!(
        subscription(&mut server).await,
        SubscriptionUpdate::default()
    );
    assert_eq!(
        handle.wait_for_startup().await.unwrap(),
        RuntimeStartupState::ready()
    );
    (handle, server)
}

#[tokio::test(start_paused = true)]
async fn disconnect_bypasses_full_queues_and_waits_for_acknowledgement() {
    let (handle, mut server) = client().await;
    let mut replies = Vec::new();
    for _ in 0..=MAX_PENDING {
        let (response, reply) = oneshot::channel();
        handle
            .command_tx
            .try_send(Command::ListSessions { response })
            .unwrap();
        replies.push(reply);
        if replies.len() <= MAX_PENDING {
            assert!(matches!(next(&mut server).await, Incoming::Request(..)));
        }
    }
    assert_eq!(handle.command_tx.capacity(), 0);
    let mut shutdown = std::pin::pin!(handle.shutdown());
    assert!(futures::poll!(&mut shutdown).is_pending());
    assert!(matches!(next(&mut server).await, Incoming::Disconnect));

    let empty_list = serde_json::from_str("[]").unwrap();
    write_frame(&mut server, &Outgoing::Response(1, Ok(empty_list)))
        .await
        .unwrap();
    let mut replies = replies.into_iter();
    assert!(
        hang_guard(replies.next().unwrap())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_empty()
    );
    assert!(futures::poll!(&mut shutdown).is_pending());
    write_frame(&mut server, &Outgoing::Disconnected { last: false })
        .await
        .unwrap();
    hang_guard(shutdown).await.unwrap().unwrap();
    for reply in replies {
        assert!(reply.await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn stalled_request_write_cannot_block_shutdown() {
    let (handle, mut server) = client().await;
    let (response, reply) = oneshot::channel();
    handle
        .command_tx
        .try_send(Command::ImportImage {
            bytes: vec![0; 1024],
            response,
        })
        .unwrap();
    assert!(hang_guard(server.read_u32()).await.unwrap().unwrap() > 256);
    assert!(hang_guard(handle.shutdown()).await.unwrap().is_err());
    assert!(reply.await.is_err());
    assert!(
        matches!(handle.startup_status(), RuntimeStartupState::Failed(error) if error.contains("Timed out writing"))
    );
}

#[tokio::test(start_paused = true)]
async fn missing_disconnect_acknowledgement_fails_shutdown() {
    let (handle, mut server) = client().await;
    let mut shutdown = std::pin::pin!(handle.shutdown());
    assert!(futures::poll!(&mut shutdown).is_pending());
    assert!(matches!(next(&mut server).await, Incoming::Disconnect));
    assert!(hang_guard(shutdown).await.unwrap().is_err());
    assert!(
        matches!(handle.startup_status(), RuntimeStartupState::Failed(error) if error.contains("Timed out disconnecting"))
    );
}

#[tokio::test]
async fn ordinary_requests_reuse_storage_but_a_large_frame_does_not_stay_resident() {
    let events = RuntimeEventSender::new(1);
    let (mut requests, _) = Requests::new(&events);
    let mut wire = Vec::new();
    requests
        .send_request(&mut wire, 1, Request::ListSessions {})
        .await
        .unwrap();
    let capacity = requests.data.capacity();
    assert!(capacity > 0);
    requests
        .send_request(&mut wire, 2, Request::ListSessions {})
        .await
        .unwrap();
    assert_eq!(requests.data.capacity(), capacity);
    let bytes = vec![1; 32 * 1024];
    requests
        .send_request(
            &mut wire,
            3,
            Request::ImportImage {
                bytes: bytes.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(requests.data.capacity(), 0);
    let mut input = wire.as_slice();
    for serial in 1..=2 {
        assert!(
            matches!(read_frame(&mut input).await.unwrap(), Incoming::Request(id, Request::ListSessions {}) if serial == id)
        );
    }
    assert!(
        matches!(read_frame(&mut input).await.unwrap(), Incoming::Request(3, Request::ImportImage {bytes: data}) if bytes == data)
    );
    assert!(input.is_empty());
}

#[tokio::test(start_paused = true)]
async fn subscription_after_pending_poll_precedes_request() {
    let (mut writer, mut server) = tokio::io::duplex(256);
    let events = RuntimeEventSender::new(1);
    let _existing: Vec<_> = (0..128)
        .map(|index| events.subscribe_session(&SessionId::new(index.to_string())))
        .collect();
    let (mut requests, initial) = Requests::new(&events);
    assert_eq!(initial.session_changes.len(), 128);
    {
        let mut added = std::pin::pin!(requests.changed.changed());
        assert!(futures::poll!(&mut added).is_pending());
    }

    let id = SessionId::new("session");
    let _receiver = events.subscribe_session(&id);
    requests
        .send_request(&mut writer, 1, Request::ListSessions {})
        .await
        .unwrap();

    assert_eq!(
        subscription(&mut server).await.session_changes,
        [(id, true)].into()
    );
    assert!(matches!(next(&mut server).await, Incoming::Request(1, _)));
}

#[tokio::test(start_paused = true)]
async fn resubscribing_during_a_pending_removal_restores_the_route_before_the_request() {
    let (mut writer, mut server) = tokio::io::duplex(16);
    let events = RuntimeEventSender::new(1);
    let id = SessionId::new("session");
    let first = events.subscribe_session(&id);
    let (mut requests, initial) = Requests::new(&events);
    assert_eq!(initial.session_changes, [(id.clone(), true)].into());
    drop(first);
    let _replacement = {
        let mut removal = std::pin::pin!(requests.refresh(&mut writer));
        assert!(futures::poll!(&mut removal).is_pending());
        let replacement = events.subscribe_session(&id);
        let (result, removed) = tokio::join!(removal, subscription(&mut server));
        result.unwrap();
        assert_eq!(removed.session_changes, [(id.clone(), false)].into());
        replacement
    };

    let (result, ()) = tokio::join!(
        requests.send_request(&mut writer, 1, Request::ListSessions {}),
        async {
            assert_eq!(
                subscription(&mut server).await.session_changes,
                [(id, true)].into()
            );
            assert!(matches!(next(&mut server).await, Incoming::Request(1, _)));
        }
    );
    result.unwrap();
}

#[tokio::test(start_paused = true)]
async fn dropping_last_receivers_updates_idle_subscriptions() {
    let (handle, mut server) = client().await;
    let id = SessionId::new("session");
    let global = handle.subscribe();
    let other = global.resubscribe();
    let config = handle.subscribe_config();
    let session = handle.subscribe_session(&id);
    let mut expected = SubscriptionUpdate {
        global: true,
        config: true,
        session_changes: [(id.clone(), true)].into(),
    };
    assert_eq!(subscription(&mut server).await, expected);

    drop(global);
    drop(session);
    expected.session_changes = [(id, false)].into();
    assert_eq!(subscription(&mut server).await, expected);
    drop(other);
    expected.session_changes.clear();
    expected.global = false;
    assert_eq!(subscription(&mut server).await, expected);
    drop(config);
    assert_eq!(
        subscription(&mut server).await,
        SubscriptionUpdate::default()
    );
}

#[test]
fn relative_host_is_resolved_in_the_client_directory() {
    let storage = tempfile::tempdir().unwrap();
    let (_, hello) = prepare(ClientOptions {
        open_sessions_only: false,
        program: "kraai".into(),
        storage_root: Some(storage.path().into()),
        provider_config: None,
        mcp_config: None,
        script_roots: None,
        nushell_host: Some("bin/host".into()),
    })
    .unwrap();
    assert_eq!(
        hello.configuration.nushell_host.unwrap(),
        std::env::current_dir().unwrap().join("bin/host")
    );
}

#[tokio::test(start_paused = true)]
async fn launcher_can_leave_while_a_peer_still_uses_the_server() {
    let (exit, status) = oneshot::channel();
    let (handle, mut server) = client_with_exit(Some(status)).await;
    let mut shutdown = std::pin::pin!(handle.shutdown());
    assert!(futures::poll!(&mut shutdown).is_pending());
    assert!(matches!(next(&mut server).await, Incoming::Disconnect));
    write_frame(&mut server, &Outgoing::Disconnected { last: false })
        .await
        .unwrap();
    hang_guard(shutdown).await.unwrap().unwrap();
    assert!(exit.is_closed());
}

#[tokio::test(start_paused = true)]
async fn last_peer_waits_for_executor_teardown_after_the_ack() {
    let (handle, mut server) = client().await;
    let mut shutdown = std::pin::pin!(handle.shutdown());
    assert!(futures::poll!(&mut shutdown).is_pending());
    assert!(matches!(next(&mut server).await, Incoming::Disconnect));
    write_frame(&mut server, &Outgoing::Disconnected { last: true })
        .await
        .unwrap();
    assert!(
        timeout(Duration::from_secs(1), &mut shutdown)
            .await
            .is_err()
    );
    drop(server);
    hang_guard(shutdown).await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn final_launcher_waits_for_the_child_status_even_after_eof() {
    let (exit, status) = oneshot::channel();
    let (handle, mut server) = client_with_exit(Some(status)).await;
    let mut shutdown = std::pin::pin!(handle.shutdown());
    assert!(futures::poll!(&mut shutdown).is_pending());
    assert!(matches!(next(&mut server).await, Incoming::Disconnect));
    write_frame(&mut server, &Outgoing::Disconnected { last: true })
        .await
        .unwrap();
    drop(server);
    assert!(
        timeout(Duration::from_secs(1), &mut shutdown)
            .await
            .is_err()
    );
    exit.send(Ok(std::process::ExitStatus::default())).unwrap();
    hang_guard(shutdown).await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn startup_rejection_waits_for_the_final_server_to_exit() {
    let (mut reader, mut server) = tokio::io::duplex(256);
    let (exit, status) = oneshot::channel();
    let mut rejection = std::pin::pin!(finish_rejection(&mut reader, Some(status)));
    assert!(futures::poll!(&mut rejection).is_pending());
    write_frame(&mut server, &Outgoing::Disconnected { last: true })
        .await
        .unwrap();
    assert!(futures::poll!(&mut rejection).is_pending());
    drop(server);
    assert!(futures::poll!(&mut rejection).is_pending());
    exit.send(Ok(std::process::ExitStatus::default())).unwrap();
    hang_guard(rejection).await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn startup_rejection_leaves_a_server_with_other_clients_running() {
    let (mut reader, mut server) = tokio::io::duplex(256);
    let (exit, status) = oneshot::channel();
    write_frame(&mut server, &Outgoing::Disconnected { last: false })
        .await
        .unwrap();
    hang_guard(finish_rejection(&mut reader, Some(status)))
        .await
        .unwrap()
        .unwrap();
    assert!(exit.is_closed());
}

#[tokio::test]
async fn a_protocol_upgrade_rejects_attachment_without_launching_a_second_server() {
    use tokio::io::AsyncWriteExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    kraai_io::fs::create_private_dir_all_in(&root, &directory(&root)).unwrap();
    let mut listener = platform::Listener::bind(&root).await.unwrap();
    let options = ClientOptions {
        program: root.join("must-not-launch"),
        storage_root: Some(root.clone()),
        provider_config: None,
        mcp_config: None,
        script_roots: None,
        nushell_host: None,
        open_sessions_only: false,
    };
    let old = crate::shared::PROTOCOL - 1;
    let result = hang_guard(async {
        let server = async {
            let mut peer = listener.accept().await.unwrap();
            peer.write_u32(old).await.unwrap();
            peer
        };
        let (result, _peer) = tokio::join!(connect(options), server);
        result
    })
    .await
    .unwrap();
    let Err(error) = result else {
        panic!("connected to an incompatible runtime");
    };
    assert!(error.to_string().contains(&format!(
        "protocol {old}, expected {}",
        crate::shared::PROTOCOL
    )));
}
