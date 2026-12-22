use super::*;

fn fixture() -> (PathBuf, ProxyState, ParsedRequest) {
    let root = std::env::temp_dir().join(format!("kraai-proxy-failure-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    let state = ProxyState {
        upstream: String::from("http://upstream.invalid"),
        credentials: api_key_credentials("upstream-secret"),
        allowed_paths: BTreeSet::from([String::from("/v1/responses")]),
        token: String::from("client-token"),
        client: Client::builder().redirect(Policy::none()).build().unwrap(),
        log: Arc::new(Mutex::new(
            File::create(root.join("proxy.events.jsonl")).unwrap(),
        )),
        max_requests: 1,
        model: None,
        limits: ConnectionLimits::default(),
        request_count: AtomicU64::new(0),
        started_requests: AtomicU64::new(0),
        metrics: Arc::new(Mutex::new(ProxyMetrics::default())),
    };
    let request = ParsedRequest {
        method: String::from("POST"),
        target: String::from("/v1/responses"),
        path: String::from("/v1/responses"),
        headers: vec![(
            String::from("authorization"),
            HeaderValue::from_static("Bearer client-token"),
        )],
        body: br#"{"model":"model","input":"private prompt"}"#.to_vec().into(),
    };
    (root, state, request)
}

fn field<'a>(event: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
    event.pointer(path).unwrap_or(&serde_json::Value::Null)
}

fn read_event(root: &std::path::Path) -> serde_json::Value {
    let log = fs::read_to_string(root.join("proxy.events.jsonl")).unwrap();
    assert!(log.lines().count() == 1);
    for secret in ["upstream-secret", "client-token", "private prompt"] {
        assert!(!log.contains(secret));
    }
    let event: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
    assert!(
        field(&event, "/request_id")
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(field(&event, "/duration_ms").is_number());
    event
}

#[tokio::test]
async fn truncated_http_response_records_original_status_and_error_chain() {
    let (root, mut state, _) = fixture();
    let mut upstream = http::Listener::bind("/v1/").await.unwrap();
    state.upstream = format!("http://{}", upstream.local_addr().unwrap());
    let mut listener = http::Listener::bind("/v1/").await.unwrap();
    let address = listener.local_addr().unwrap();
    let state = Arc::new(state);
    let serve = async {
        let (stream, _) = listener.accept().await?;
        handle_connection(stream, Arc::clone(&state)).await
    };
    let respond = async {
        let (mut socket, _) = upstream.accept().await?;
        read_request(&mut socket).await?;
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nx-request-id: upstream-request\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n:\n\n\r\n").await?;
        socket.shutdown().await?;
        Ok::<_, color_eyre::Report>(())
    };
    let receive = async {
        let response = Client::new()
            .post(format!("http://{address}/v1/responses"))
            .bearer_auth("client-token")
            .body(r#"{"model":"model"}"#)
            .send()
            .await?;
        ensure!(response.status() == 200);
        let body = response.bytes().await;
        ensure!(body.is_err());
        Ok::<_, color_eyre::Report>(())
    };
    let (served, responded, received) = Box::pin(kraai_test_support::hang_guard(async {
        tokio::join!(serve, respond, receive)
    }))
    .await
    .unwrap();
    assert!(served.is_err());
    responded.unwrap();
    received.unwrap();
    let event = read_event(&root);
    assert!(
        field(&event, "/status") == 200
            && field(&event, "/upstream_request_id") == "upstream-request"
    );
    assert!(
        field(&event, "/delivery") == "incomplete" && field(&event, "/stage") == "upstream_body"
    );
    let error = field(&event, "/error").as_str().unwrap_or_default();
    assert!(error.contains("reading upstream response body") && error.contains("unexpected EOF"));
    let metrics = state
        .metrics
        .lock()
        .map_err(|error| color_eyre::eyre::eyre!(error.to_string()))
        .unwrap()
        .clone();
    assert!(
        metrics.requests == 1 && metrics.failed_requests == 1 && metrics.successful_requests == 0
    );
    assert!(metrics.unrecorded_requests == 0);
    assert!(metrics.ended_on_provider_failure);
    drop(state);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn timeout_and_shutdown_preserve_partial_usage_without_counting_twice() {
    for cancelled in [false, true] {
        let (root, state, request) = fixture();
        let mut record = RequestRecord::new(&state, &request, Instant::now());
        record.outcome.counted = true;
        record.outcome.status = Some(200);
        record.outcome.delivery = DownstreamDelivery::Complete;
        let payload = b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"total_tokens\":30,\"input_tokens\":20,\"output_tokens\":10}}}\n\n".to_vec();
        let body = futures::stream::iter(vec![Ok::<_, io::Error>(payload)]);
        let mut downstream = tokio::io::sink();
        if cancelled {
            let stalled = futures::StreamExt::chain(body, futures::stream::pending());
            let result = tokio::time::timeout(
                Duration::from_millis(10),
                relay_response(&mut downstream, &mut record.outcome, stalled),
            )
            .await;
            assert!(result.is_err());
        } else {
            let failing = futures::StreamExt::chain(
                body,
                futures::stream::once(async {
                    Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "injected read timeout",
                    ))
                }),
            );
            let result = relay_response(&mut downstream, &mut record.outcome, failing).await;
            let recorded = record.finish(result);
            assert!(recorded.is_err());
        }
        drop(record);
        let event = read_event(&root);
        assert!(field(&event, "/status") == 200 && field(&event, "/delivery") == "incomplete");
        assert!(
            field(&event, "/stage") == "upstream_body"
                && field(&event, "/usage/total_tokens") == 30
        );
        let error = field(&event, "/error").as_str().unwrap_or_default();
        assert!(error.contains(if cancelled {
            "cancelled"
        } else {
            "injected read timeout"
        }));
        let metrics = state
            .metrics
            .lock()
            .map_err(|error| color_eyre::eyre::eyre!(error.to_string()))
            .unwrap()
            .clone();
        assert!(
            metrics.requests == 1
                && metrics.failed_requests == 1
                && metrics.usage.total_tokens == 30
        );
        assert!(metrics.ended_on_provider_failure != cancelled);
        drop(state);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn only_failed_upstream_answers_count_as_provider_failures() {
    let (root, _, request) = fixture();
    let usage = UsageMetrics {
        total_tokens: 30,
        input_tokens: 20,
        output_tokens: 10,
        ..UsageMetrics::default()
    };
    let upstream =
        |status: Option<u16>, usage: Option<UsageMetrics>, error: Option<&str>| ForwardOutcome {
            counted: true,
            status,
            delivery: DownstreamDelivery::Complete,
            usage,
            error: error.map(str::to_owned),
            ..ForwardOutcome::pending()
        };
    let variant = |method: &str, path: &str| ParsedRequest {
        method: method.to_owned(),
        target: path.to_owned(),
        path: path.to_owned(),
        headers: Vec::new(),
        body: request.body.clone(),
    };
    let count_tokens = variant("POST", "/v1/messages/count_tokens");
    let models = variant("GET", "/v1/models");
    for (outcome, request, failed) in [
        (
            upstream(Some(200), Some(usage.clone()), None),
            &request,
            false,
        ),
        (upstream(Some(200), None, None), &request, true),
        (upstream(Some(200), None, None), &count_tokens, false),
        (upstream(Some(200), None, None), &models, false),
        (upstream(Some(400), None, None), &request, false),
        (upstream(Some(429), None, None), &request, true),
        (upstream(Some(503), None, None), &request, true),
        (upstream(Some(502), None, Some("connect")), &request, true),
        (
            ForwardOutcome {
                body: b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n".to_vec(),
                ..upstream(Some(200), Some(usage.clone()), None)
            },
            &request,
            true,
        ),
        (
            upstream(Some(200), Some(usage), Some("reset")),
            &request,
            true,
        ),
        (ForwardOutcome::rejected(429), &request, false),
        (
            ForwardOutcome {
                delivery: DownstreamDelivery::ClientDisconnected,
                ..upstream(Some(200), None, Some("disconnected"))
            },
            &request,
            false,
        ),
    ] {
        assert!(outcome.provider_failed(request) == failed);
    }
    fs::remove_dir_all(root).unwrap();
}
