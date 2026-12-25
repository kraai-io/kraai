use std::sync::Arc;

use kraai_provider_core::ModelCatalog;
use kraai_test_support::{hang_guard, http};
use kraai_types::Usd;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};

use crate::{RuntimeStartupState, SubmitMessageOutcome};

fn catalog() -> String {
    json!({"maker": {"models": {"model": {
        "limit": {"context": 4096, "output": 512},
        "cost": {"input": 1, "output": 2}
    }}}})
    .to_string()
}

fn reply() -> String {
    [
        json!({"choices": [{"index": 0, "delta": {"content": "Hello."}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        json!({"choices": [], "usage": {
            "prompt_tokens": 1_000_000, "completion_tokens": 0, "total_tokens": 1_000_000
        }}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .chain([String::from("data: [DONE]\n\n")])
    .collect()
}

struct Server {
    url: String,
    requests: mpsc::UnboundedReceiver<String>,
    release_catalog: oneshot::Sender<()>,
    _task: tokio_util::task::AbortOnDropHandle<()>,
}

async fn serve() -> Server {
    let mut listener = http::Listener::bind(http::PATH).await.unwrap();
    let url = listener.url().unwrap();
    let (seen, requests) = mpsc::unbounded_channel();
    let (release_catalog, released) = oneshot::channel::<()>();
    let mut released = Some(released);
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let request = http::read_request(&mut stream).await.unwrap();
            let target = request.split(' ').nth(1).unwrap().to_owned();
            let _ = seen.send(request);
            let held = if target.ends_with("/catalog") {
                released.take()
            } else {
                None
            };
            let body = match target.rsplit('/').next().unwrap() {
                "catalog" => catalog(),
                "models" => json!({"data": [{"id": "model"}]}).to_string(),
                _ => reply(),
            };
            tokio::spawn(async move {
                if let Some(held) = held {
                    let _ = held.await;
                }
                let content_type = if body.starts_with("data:") {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    Server {
        url,
        requests,
        release_catalog,
        _task: tokio_util::task::AbortOnDropHandle::new(task),
    }
}

async fn next_request(server: &mut Server, path: &str) -> String {
    hang_guard(async {
        loop {
            let request = server.requests.recv().await.unwrap();
            if request.split(' ').nth(1).unwrap().ends_with(path) {
                return request.to_ascii_lowercase();
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn the_catalog_downloads_at_launch_and_the_first_request_uses_its_limits_and_prices() {
    let mut server = serve().await;
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("providers.toml");
    std::fs::write(
        &config,
        format!(
            "[[provider]]\nid = \"fixture\"\ntype = \"openai-chat-completions\"\nbase_url = \"{}/v1\"\napi_key = \"test\"\n\n[[model]]\nid = \"model\"\nprovider_id = \"fixture\"\n",
            server.url
        ),
    )
    .unwrap();
    let runtime = crate::RuntimeBuilder::new(kraai_providers::DefaultProviders)
        .storage_root(root.path().join("state"))
        .provider_config_path(config)
        .mcp_config_path(root.path().join("mcp.toml"))
        .model_catalog(Arc::new(ModelCatalog::with_source(
            Some(root.path().join("cache/models.sqlite3")),
            format!("{}/catalog", server.url),
        )))
        .build_on(&tokio::runtime::Handle::current());
    assert_eq!(
        hang_guard(runtime.wait_for_startup())
            .await
            .unwrap()
            .unwrap(),
        RuntimeStartupState::ready()
    );
    let download = next_request(&mut server, "/catalog").await;
    assert!(download.contains("accept-encoding: gzip\r\n"));

    let session = runtime.create_session().await.unwrap();
    let mut events = runtime.subscribe_session(&session);
    let sending = {
        let runtime = runtime.clone();
        let session = session.clone();
        tokio::spawn(async move {
            runtime
                .send_content(
                    session,
                    "hello".into(),
                    "model".into(),
                    "fixture".into(),
                    Default::default(),
                )
                .await
        })
    };
    let waiting = hang_guard(runtime.get_session_snapshot(session.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(waiting.requests.is_empty());
    let other = runtime.create_session().await.unwrap();
    assert!(
        hang_guard(runtime.load_session(other))
            .await
            .unwrap()
            .unwrap()
    );
    assert!(!sending.is_finished());
    while let Ok(request) = server.requests.try_recv() {
        assert!(!request.starts_with("POST"), "{request}");
    }

    server.release_catalog.send(()).unwrap();
    assert!(matches!(
        hang_guard(sending).await.unwrap().unwrap().unwrap(),
        SubmitMessageOutcome::Started { .. }
    ));
    let request = loop {
        let request = hang_guard(server.requests.recv()).await.unwrap().unwrap();
        if request.starts_with("POST") {
            break request.to_ascii_lowercase();
        }
    };
    assert!(!request.contains("accept-encoding"), "{request}");
    hang_guard(async {
        while !matches!(
            events.recv().await.unwrap().event,
            crate::Event::TurnCompleted { .. }
        ) {}
    })
    .await
    .unwrap();
    let snapshot = runtime.get_session_snapshot(session).await.unwrap();
    assert_eq!(
        snapshot.context_usage.and_then(|usage| usage.max_context),
        Some(4096)
    );
    let costs: Vec<_> = snapshot
        .requests
        .values()
        .map(|request| Some(request.usage.as_ref()?.cost.as_ref()?.amount))
        .collect();
    assert_eq!(costs, [Usd::from_dollars(1.0)]);
    runtime.shutdown().await.unwrap();
}
