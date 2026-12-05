use super::*;

#[tokio::test]
async fn requests_for_another_model_never_reach_the_upstream() {
    let root = std::env::temp_dir().join(format!("kraai-proxy-models-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    let log_path = root.join("proxy.events.jsonl");
    let proxy = ModelProxy::start(ProxyServerConfig {
        listen: ProxyListen::loopback(),
        upstream: String::from("http://proxy-test.invalid"),
        credentials: api_key_credentials("real-secret"),
        allowed_paths: BTreeSet::from([String::from("/v1/responses")]),
        kind: String::from("openai"),
        base_path: String::from("/v1"),
        log_path: log_path.clone(),
        max_requests: 1,
        model: Some(String::from("evaluated-model")),
        shutdown_drain_timeout: kraai_test_support::HANG_TIMEOUT,
        limits: ConnectionLimits::default(),
    })
    .unwrap();
    let body = r#"{"model":"catalog-model","input":"hello"}"#;
    let mut stream = TcpStream::connect(proxy.address).await.unwrap();
    stream
        .write_all(
            format!(
                "POST /v1/responses HTTP/1.1\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{body}",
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
    assert!(response.starts_with(b"HTTP/1.1 400 "));
    let metrics = tokio::task::spawn_blocking(move || proxy.finish())
        .await
        .unwrap()
        .unwrap();
    assert!(metrics.unexpected_models == BTreeSet::from([String::from("catalog-model")]));
    let event: serde_json::Value =
        serde_json::from_str(fs::read_to_string(&log_path).unwrap().trim()).unwrap();
    assert!(
        event["error"]
            == "the harness requested model catalog-model, not the evaluated model evaluated-model"
    );
    fs::remove_dir_all(root).unwrap();
}
