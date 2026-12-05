use super::*;

const REQUEST_BODY: &str = r#"{"model":"test-model","max_tokens":64,"stream":true,"output_config":{"effort":"low"},"messages":[{"role":"user","content":"private-request-body"}]}"#;
const RESPONSE_EVENTS: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":30,\"cache_creation_input_tokens\":200,\"cache_read_input_tokens\":1000,\"output_tokens\":1}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":45}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

#[test]
fn extracts_anthropic_streaming_and_message_usage() {
    let expected = UsageMetrics {
        total_tokens: 1275,
        input_tokens: 30,
        output_tokens: 45,
        reasoning_tokens: 0,
        cache_read_tokens: 1000,
        cache_write_tokens: 200,
    };
    let streamed = anthropic_usage_from_response_body(RESPONSE_EVENTS.as_bytes());
    assert_eq!(streamed.map(|usage| usage.tokens), Some(expected.clone()));
    let message = br#"{
  "type": "message",
  "usage": {"input_tokens": 30, "cache_creation_input_tokens": 200, "cache_read_input_tokens": 1000, "output_tokens": 45}
}"#;
    assert_eq!(
        anthropic_usage_from_response_body(message).map(|usage| usage.tokens),
        Some(expected)
    );
    assert!(anthropic_usage_from_response_body(b"{\"type\":\"error\"}").is_none());
    assert!(
        anthropic_usage_from_response_body(br#"{"usage":{"input_tokens":-1,"output_tokens":45}}"#)
            .is_none()
    );
}

#[test]
fn anthropic_credentials_send_requests_to_the_messages_api() {
    for (base_url, upstream, base_path) in [
        (None, "https://api.anthropic.com", ""),
        (
            Some("http://127.0.0.1:8080/anthropic/"),
            "http://127.0.0.1:8080",
            "/anthropic",
        ),
    ] {
        let credentials = ProxyCredentialRequest::ApiKey {
            format: ApiFormat::Anthropic,
            credential_env: String::from("PATH"),
            base_url: base_url.map(str::to_owned),
        }
        .resolve()
        .unwrap();
        assert!(credentials.kind() == "anthropic");
        assert!(credentials.upstream() == upstream);
        assert!(credentials.base_path() == base_path);
        assert!(
            credentials
                .allowed_paths()
                .contains(&format!("{base_path}/v1/messages"))
        );
    }
}

#[tokio::test]
async fn anthropic_proxy_swaps_the_token_for_an_api_key_and_counts_usage() {
    let root = std::env::temp_dir().join(format!(
        "kraai-eval-proxy-anthropic-{}",
        ulid::Ulid::generate()
    ));
    fs::create_dir(&root).unwrap();
    let result = kraai_test_support::hang_guard(exercise_anthropic_round_trip(
        root.join("proxy.events.jsonl"),
    ))
    .await;
    fs::remove_dir_all(root).unwrap();
    result.unwrap().unwrap();
}

async fn exercise_anthropic_round_trip(log_path: PathBuf) -> Result<()> {
    let mut upstream = http::Listener::bind("/v1/").await?;
    let upstream_address = upstream.local_addr()?;
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await?;
        let request = read_request(&mut stream).await?;
        ensure!(
            request.target == "/v1/messages?beta=true",
            "request target changed"
        );
        ensure!(
            request.body == REQUEST_BODY.as_bytes(),
            "request body changed"
        );
        let header = |name: &str| {
            request
                .headers
                .iter()
                .filter(|(header, _)| header == name)
                .map(|(_, value)| value.as_bytes().to_vec())
                .collect::<Vec<_>>()
        };
        ensure!(
            header("x-api-key") == [b"upstream-secret".to_vec()],
            "upstream credential was not sent as x-api-key exactly once"
        );
        ensure!(
            header("authorization").is_empty(),
            "the proxy token reached the upstream"
        );
        ensure!(
            header("anthropic-version") == [b"2023-06-01".to_vec()]
                && header("anthropic-beta") == [b"test-beta".to_vec()],
            "Anthropic headers were dropped"
        );
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{RESPONSE_EVENTS}",
                    RESPONSE_EVENTS.len()
                )
                .as_bytes(),
            )
            .await?;
        stream.shutdown().await?;
        Ok::<_, color_eyre::Report>(())
    });

    let credentials = UpstreamCredentials::ApiKey {
        format: ApiFormat::Anthropic,
        credential: String::from("upstream-secret"),
        credential_env: String::from("TEST_API_KEY"),
        upstream: format!("http://{upstream_address}"),
        base_path: String::new(),
    };
    let proxy = ModelProxy::start(ProxyServerConfig {
        listen: ProxyListen::loopback(),
        upstream: format!("http://{upstream_address}"),
        allowed_paths: credentials.allowed_paths(),
        kind: credentials.kind().to_owned(),
        base_path: String::new(),
        credentials,
        log_path: log_path.clone(),
        max_requests: 1,
        model: None,
        shutdown_drain_timeout: kraai_test_support::HANG_TIMEOUT,
        limits: ConnectionLimits::default(),
    })?;
    let environment = proxy.environment();
    ensure!(
        environment
            == BTreeMap::from([
                (String::from("ANTHROPIC_AUTH_TOKEN"), proxy.token.clone()),
                (String::from("ANTHROPIC_BASE_URL"), proxy.base_url()),
            ]),
        "Claude Code environment is wrong"
    );
    let response = Client::builder()
        .timeout(kraai_test_support::HANG_TIMEOUT)
        .build()?
        .post(format!("{}/v1/messages?beta=true", proxy.base_url()))
        .bearer_auth(&proxy.token)
        .header("content-type", "application/json")
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "test-beta")
        .body(REQUEST_BODY)
        .send()
        .await?;
    ensure!(response.status() == 200, "forwarded request failed");
    ensure!(
        response.text().await? == RESPONSE_EVENTS,
        "response events changed"
    );
    upstream_task.await??;
    let metrics = proxy.finish()?;
    let usage = UsageMetrics {
        total_tokens: 1275,
        input_tokens: 30,
        output_tokens: 45,
        reasoning_tokens: 0,
        cache_read_tokens: 1000,
        cache_write_tokens: 200,
    };
    ensure!(metrics.usage == usage, "stream usage was not counted");
    let accounting = metrics
        .accounting
        .ok_or_else(|| color_eyre::eyre::eyre!("request accounting failed"))?;
    ensure!(
        accounting.model_requests == 1,
        "the messages request was not counted"
    );
    let request = accounting
        .requests
        .first()
        .ok_or_else(|| color_eyre::eyre::eyre!("no request measurement"))?;
    ensure!(
        request.input_context_tokens == Some(1230)
            && request.reasoning_effort.as_deref() == Some("low"),
        "request measurement is wrong"
    );
    let log = fs::read_to_string(log_path)?;
    ensure!(
        !log.contains("upstream-secret") && !log.contains("private-request-body"),
        "the event log leaked a secret or the request body"
    );
    Ok(())
}
