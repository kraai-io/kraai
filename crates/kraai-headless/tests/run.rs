// Clippy only applies its allow-*-in-tests settings to helpers under a `cfg(test)` ancestor.
#![cfg(test)]

use axum::{
    Router,
    body::{Body, Bytes},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use futures::{StreamExt, stream};
use kraai_headless::{RunOptions, RunOutcome};
use serde_json::json;
use tokio_util::task::AbortOnDropHandle;

const CONFIGURED: &str =
    "only_listed_models = true\n\n[[model]]\nid = \"mock-model\"\nprovider_id = \"mock\"\n";
const UNCONFIGURED: &str = "only_listed_models = false\n";
const OTHER_CONFIGURED: &str =
    "only_listed_models = false\n\n[[model]]\nid = \"local-model\"\nprovider_id = \"mock\"\n";

async fn run_against(chat_completions: Router) -> (RunOutcome, String) {
    run(CONFIGURED, "mock-model", chat_completions)
        .await
        .unwrap()
}

async fn run(
    models: &str,
    model_id: &str,
    chat_completions: Router,
) -> color_eyre::Result<(RunOutcome, String)> {
    let root = tempfile::tempdir().unwrap();
    let router = Router::new()
        .route(
            "/models",
            get(async || axum::Json(json!({"data":[{"id":"mock-model"}]}))),
        )
        .merge(chat_completions);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _server =
        AbortOnDropHandle::new(tokio::spawn(
            async move { axum::serve(listener, router).await },
        ));
    tokio::fs::write(
        root.path().join("providers.toml"),
        format!(
            r#"
[[provider]]
id = "mock"
type = "openai-chat-completions"
base_url = "http://{address}"
api_key = "test"
{models}"#
        ),
    )
    .await
    .unwrap();
    let runtime = kraai_runtime::RuntimeBuilder::new(kraai_providers::DefaultProviders)
        .storage_root(root.path().join("state"))
        .provider_config_path(root.path().join("providers.toml"))
        .mcp_config_path(root.path().join("mcp.toml"))
        .model_catalog(std::sync::Arc::new(
            kraai_runtime::ModelCatalog::from_snapshot(br#"{"openai":{"models":{}}}"#.to_vec())
                .await
                .unwrap(),
        ))
        .build_on(&tokio::runtime::Handle::current());
    let mut output = Vec::new();
    let outcome = kraai_headless::run(
        &runtime,
        RunOptions {
            provider_id: "mock".into(),
            model_id: model_id.into(),
            options: Vec::new(),
            agent_profile: "coding".into(),
            message: "hi".into(),
        },
        &mut output,
    )
    .await;
    runtime.shutdown().await.unwrap();
    outcome.map(|outcome| (outcome, String::from_utf8(output).unwrap()))
}

fn streams_hello() -> Router {
    Router::new().route(
        "/chat/completions",
        post(async || {
            let chunks = [
                json!({"choices":[{"index":0,"delta":{"content":"Hello "}}]}),
                json!({"choices":[{"index":0,"delta":{"content":"there."},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}}),
            ];
            let body =
                stream::iter(chunks.map(|chunk| {
                    Ok::<_, std::io::Error>(Bytes::from(format!("data: {chunk}\n\n")))
                }))
                .chain(stream::iter([Ok(Bytes::from_static(b"data: [DONE]\n\n"))]));
            (
                [("content-type", "text/event-stream")],
                Body::from_stream(body),
            )
        }),
    )
}

#[tokio::test]
async fn a_prompt_runs_to_completion_and_reports_its_metrics_and_transcript() {
    let (
        RunOutcome {
            metrics,
            transcript,
            failure,
        },
        output,
    ) = run_against(streams_hello()).await;
    assert!(failure.is_none(), "{failure:?}");
    assert_eq!(output, "Hello there.");
    assert_eq!(metrics.turns, Some(1));
    assert_eq!(metrics.script_executions, Some(0));
    assert_eq!(metrics.usage.map(|usage| usage.total_tokens), Some(15));
    assert_eq!(metrics.request_costs.len(), 1);
    let roles: Vec<_> = transcript.iter().map(kraai_types::Message::role).collect();
    assert_eq!(
        roles.last(),
        Some(&kraai_types::ChatRole::Assistant),
        "{roles:?}"
    );
    assert!(roles.contains(&kraai_types::ChatRole::User), "{roles:?}");
}

#[tokio::test]
async fn runs_a_model_missing_from_a_cold_cache() {
    let (RunOutcome { failure, .. }, output) = run(UNCONFIGURED, "mock-model", streams_hello())
        .await
        .unwrap();
    assert!(failure.is_none(), "{failure:?}");
    assert_eq!(output, "Hello there.");
}

#[tokio::test]
async fn runs_a_listed_model_next_to_a_configured_one_from_a_cold_cache() {
    let (RunOutcome { failure, .. }, output) = run(OTHER_CONFIGURED, "mock-model", streams_hello())
        .await
        .unwrap();
    assert!(failure.is_none(), "{failure:?}");
    assert_eq!(output, "Hello there.");
}

#[tokio::test]
async fn a_model_the_provider_does_not_list_fails_without_waiting() {
    let Err(error) = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run(UNCONFIGURED, "other-model", streams_hello()),
    )
    .await
    .unwrap() else {
        panic!("an unknown model ran");
    };
    assert_eq!(
        error.to_string(),
        "Unknown model for provider mock: other-model"
    );
}

#[tokio::test]
async fn a_rejected_response_fails_the_run() {
    let (RunOutcome { failure, .. }, _) = run_against(Router::new().route(
        "/chat/completions",
        post(async || (StatusCode::BAD_REQUEST, "rejected by the provider")),
    ))
    .await;
    assert!(
        failure.is_some(),
        "a run whose response failed reported success"
    );
}

#[tokio::test]
async fn a_scheduled_provider_retry_is_written_to_the_output() {
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let (RunOutcome { failure, .. }, output) = run_against(Router::new().route(
        "/chat/completions",
        post(async move || {
            if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                return (StatusCode::SERVICE_UNAVAILABLE, "overloaded").into_response();
            }
            let chunk =
                json!({"choices":[{"index":0,"delta":{"content":"Done."},"finish_reason":"stop"}]});
            (
                [("content-type", "text/event-stream")],
                format!("data: {chunk}\n\ndata: [DONE]\n\n"),
            )
                .into_response()
        }),
    ))
    .await;
    assert!(failure.is_none(), "{failure:?}");
    assert!(
        output.starts_with("\n\n[HTTP 503 Service Unavailable, retrying in "),
        "{output}"
    );
    assert!(output.contains(" s (retry 1)]\n\nDone."), "{output}");
}

fn replies(texts: &'static [&'static str]) -> Router {
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Router::new().route(
        "/chat/completions",
        post(async move || {
            let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let text = texts[attempt.min(texts.len() - 1)];
            let chunk =
                json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":"stop"}]});
            (
                [("content-type", "text/event-stream")],
                format!("data: {chunk}\n\ndata: [DONE]\n\n"),
            )
        }),
    )
}

#[tokio::test]
async fn an_empty_response_is_retried_without_output() {
    let (RunOutcome { failure, .. }, output) = run_against(replies(&["", "Done."])).await;
    assert!(failure.is_none(), "{failure:?}");
    assert_eq!(output, "Done.");
}

#[tokio::test]
async fn repeated_empty_responses_fail_the_run() {
    let (RunOutcome { failure, .. }, output) = run_against(replies(&[""])).await;
    assert_eq!(output, "");
    assert!(
        failure
            .as_deref()
            .is_some_and(|failure| failure.contains("3 empty responses in a row")),
        "{failure:?}"
    );
}
