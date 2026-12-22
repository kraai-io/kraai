use super::*;

fn start_proxy(limits: ConnectionLimits) -> (PathBuf, ModelProxy) {
    let root = std::env::temp_dir().join(format!("kraai-proxy-limits-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    let proxy = ModelProxy::start(ProxyServerConfig {
        listen: ProxyListen::loopback(),
        upstream: String::from("http://proxy-test.invalid"),
        credentials: api_key_credentials("real-secret"),
        allowed_paths: BTreeSet::from([String::from("/v1/responses")]),
        kind: String::from("openai"),
        base_path: String::from("/v1"),
        log_path: root.join("proxy.events.jsonl"),
        max_requests: 1,
        model: None,
        shutdown_drain_timeout: kraai_test_support::HANG_TIMEOUT,
        limits,
    })
    .unwrap();
    (root, proxy)
}

async fn response(stream: &mut TcpStream) -> String {
    let mut response = Vec::new();
    kraai_test_support::hang_guard(stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8(response).unwrap()
}

#[tokio::test]
async fn partial_requests_are_dropped_after_the_read_deadline() {
    let (root, proxy) = start_proxy(ConnectionLimits {
        request_read_timeout: Duration::from_millis(100),
        ..ConnectionLimits::default()
    });
    let partial_body = format!(
        "POST /v1/responses HTTP/1.1\r\nAuthorization: Bearer {}\r\nContent-Length: 1000\r\n\r\n{{\"model\"",
        proxy.token
    );
    for partial in [
        "POST /v1/responses HTTP/1.1\r\nContent-Length: 2\r\n",
        partial_body.as_str(),
    ] {
        let mut stream = TcpStream::connect(proxy.address).await.unwrap();
        stream.write_all(partial.as_bytes()).await.unwrap();
        assert!(response(&mut stream).await.starts_with("HTTP/1.1 408 "));
    }
    let metrics = tokio::task::spawn_blocking(move || proxy.finish())
        .await
        .unwrap()
        .unwrap();
    assert!(metrics.requests == 0 && metrics.unrecorded_requests == 0);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn unauthorized_requests_are_rejected_before_the_body_arrives() {
    let (root, proxy) = start_proxy(ConnectionLimits::default());
    let mut stream = TcpStream::connect(proxy.address).await.unwrap();
    stream
        .write_all(b"POST /v1/responses HTTP/1.1\r\nContent-Length: 33554432\r\n\r\n")
        .await
        .unwrap();
    assert!(response(&mut stream).await.starts_with("HTTP/1.1 401 "));
    drop(stream);
    let metrics = tokio::task::spawn_blocking(move || proxy.finish())
        .await
        .unwrap()
        .unwrap();
    assert!(metrics.requests == 1 && metrics.failed_requests == 1);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn connections_past_the_cap_wait_for_a_free_slot() {
    let (root, proxy) = start_proxy(ConnectionLimits {
        max_connections: 1,
        ..ConnectionLimits::default()
    });
    let mut held = TcpStream::connect(proxy.address).await.unwrap();
    held.write_all(b"GET /v1/responses HTTP/1.1\r\n")
        .await
        .unwrap();
    let mut waiting = TcpStream::connect(proxy.address).await.unwrap();
    waiting
        .write_all(b"GET /v1/models HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let mut byte = [0_u8; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(100), waiting.read(&mut byte))
            .await
            .is_err(),
        "proxy served a connection past its cap"
    );
    held.shutdown().await.unwrap();
    assert!(response(&mut held).await.starts_with("HTTP/1.1 400 "));
    assert!(response(&mut waiting).await.starts_with("HTTP/1.1 404 "));
    drop(proxy);
    fs::remove_dir_all(root).unwrap();
}

async fn recorded_requests(root: &std::path::Path, count: usize) {
    kraai_test_support::hang_guard(async {
        while fs::read_to_string(root.join("proxy.events.jsonl"))
            .unwrap()
            .lines()
            .count()
            < count
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn only_answered_model_turns_and_client_errors_use_up_the_request_cap() {
    let root = std::env::temp_dir().join(format!("kraai-proxy-cap-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    let mut upstream = http::Listener::bind("/v1/").await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let answered =
        "{\n  \"usage\": {\"total_tokens\": 3, \"input_tokens\": 2, \"output_tokens\": 1}\n}";
    let upstream_task = tokio::spawn(async move {
        for (status, body) in [
            ("503 Service Unavailable", "{}"),
            ("429 Too Many Requests", "{}"),
            ("200 OK", r#"{"data":[]}"#),
            ("200 OK", "{}"),
            ("400 Bad Request", "{}"),
            ("200 OK", answered),
        ] {
            let (mut stream, _) = upstream.accept().await?;
            read_request(&mut stream).await?;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await?;
            stream.shutdown().await?;
        }
        Ok::<_, color_eyre::Report>(())
    });
    let proxy = ModelProxy::start(ProxyServerConfig {
        listen: ProxyListen::loopback(),
        upstream: format!("http://{upstream_address}"),
        credentials: api_key_credentials("real-secret"),
        allowed_paths: BTreeSet::from([String::from("/v1/models"), String::from("/v1/responses")]),
        kind: String::from("openai"),
        base_path: String::from("/v1"),
        log_path: root.join("proxy.events.jsonl"),
        max_requests: 2,
        model: None,
        shutdown_drain_timeout: kraai_test_support::HANG_TIMEOUT,
        limits: ConnectionLimits::default(),
    })
    .unwrap();
    let client = Client::builder()
        .timeout(kraai_test_support::HANG_TIMEOUT)
        .build()
        .unwrap();
    let mut statuses = Vec::new();
    for path in [
        "responses",
        "responses",
        "models",
        "responses",
        "responses",
        "responses",
        "responses",
    ] {
        let url = format!("{}/{path}", proxy.base_url());
        let request = if path == "models" {
            client.get(url)
        } else {
            client.post(url).body("{}")
        };
        let response = request.bearer_auth(&proxy.token).send().await.unwrap();
        statuses.push(response.status().as_u16());
        recorded_requests(&root, statuses.len()).await;
    }
    assert_eq!(statuses, [503, 429, 200, 200, 400, 200, 429]);
    upstream_task.await.unwrap().unwrap();
    tokio::task::spawn_blocking(move || proxy.finish())
        .await
        .unwrap()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
}
