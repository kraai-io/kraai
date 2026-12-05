use super::*;

async fn send(path: &str, body: &str) -> (Vec<u8>, ProxyMetrics, serde_json::Value) {
    let root = std::env::temp_dir().join(format!("kraai-proxy-models-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    let log_path = root.join("proxy.events.jsonl");
    let proxy = ModelProxy::start(ProxyServerConfig {
        listen: ProxyListen::loopback(),
        upstream: String::from("http://proxy-test.invalid"),
        credentials: api_key_credentials("real-secret"),
        allowed_paths: BTreeSet::from([path.to_owned()]),
        kind: String::from("openai"),
        base_path: String::from("/v1"),
        log_path: log_path.clone(),
        max_requests: 1,
        model: Some(String::from("evaluated-model")),
        shutdown_drain_timeout: kraai_test_support::HANG_TIMEOUT,
        limits: ConnectionLimits::default(),
    })
    .unwrap();
    let mut stream = TcpStream::connect(proxy.address).await.unwrap();
    stream
        .write_all(
            format!(
                "POST {path} HTTP/1.1\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{body}",
                proxy.token,
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    kraai_test_support::hang_guard(stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    let metrics = tokio::task::spawn_blocking(move || proxy.finish())
        .await
        .unwrap()
        .unwrap();
    let event = serde_json::from_str(fs::read_to_string(&log_path).unwrap().trim()).unwrap();
    fs::remove_dir_all(root).unwrap();
    (response, metrics, event)
}

#[tokio::test]
async fn requests_for_another_model_never_reach_the_upstream() {
    let (response, metrics, event) = send(
        "/v1/responses",
        r#"{"model":"catalog-model","input":"hello"}"#,
    )
    .await;
    assert!(response.starts_with(b"HTTP/1.1 400 "));
    assert!(metrics.unexpected_models == BTreeSet::from([String::from("catalog-model")]));
    assert!(
        event["error"]
            == "the harness requested model catalog-model, not the evaluated model evaluated-model"
    );
}

#[tokio::test]
async fn token_counts_for_another_model_are_forwarded() {
    let (response, metrics, _) = send(
        "/v1/messages/count_tokens",
        r#"{"model":"catalog-model","messages":[]}"#,
    )
    .await;
    assert!(!response.starts_with(b"HTTP/1.1 400 "));
    assert!(metrics.unexpected_models.is_empty());
}
