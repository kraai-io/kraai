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
    let (output, mut replies) = mpsc::channel(8);
    let sink = Arc::new(Sink {
        output,
        closed: CancellationToken::new(),
    });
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
        matches!(replies.recv().await, Some(Outgoing::Response(1, Err(error))) if error.message == "Too many image requests")
    );
    let Some(Outgoing::Response(2, Ok(session))) = replies.recv().await else {
        panic!("missing committed session");
    };
    let id = serde_json::from_str(session.get()).unwrap();
    assert!(host.runtime.load_session(id).await.unwrap());
    assert!(replies.recv().await.is_none());
    host.disconnect(1).await;
    host.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn batched_output_preserves_frames_and_returns_exact_response_credit() {
    let (output, mut messages) = mpsc::channel(16);
    let sizes = [4, 200, 70_000, 3, 8_000];
    let mut charged = 0;
    for (id, size) in sizes.into_iter().enumerate() {
        let reply = serde_json::value::to_raw_value(&"x".repeat(size)).unwrap();
        let frame = Outgoing::Response(id as u64, Ok(reply));
        charged += response_charge(&frame);
        output.try_send(frame).unwrap();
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
