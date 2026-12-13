use super::*;
use color_eyre::{Result, eyre::eyre};
use std::collections::VecDeque;
use std::net::TcpListener as StdTcpListener;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::request_context::ProviderRetryObserver;

use kraai_test_support::http;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Default)]
struct RetryCollector {
    events: Arc<Mutex<Vec<ProviderRetryEvent>>>,
    attempts: Arc<Mutex<Vec<u32>>>,
}

impl RetryCollector {
    fn snapshot(&self) -> Vec<ProviderRetryEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl ProviderRetryObserver for RetryCollector {
    fn before_attempt(
        &self,
        unpriced_prior_attempts: u32,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            self.attempts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(unpriced_prior_attempts);
            Ok(())
        })
    }
    fn on_retry_scheduled(&self, event: &ProviderRetryEvent) {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event.clone());
    }
}

enum ScriptedResponse {
    Status {
        status_line: &'static str,
        headers: Vec<(&'static str, String)>,
        body: &'static str,
    },
    DelayedStatus {
        delay: Duration,
        status_line: &'static str,
        headers: Vec<(&'static str, String)>,
        body: &'static str,
    },
}

async fn spawn_server(script: Vec<ScriptedResponse>) -> String {
    let mut listener = http::Listener::bind(http::PATH).await.unwrap();
    let url = listener.url().unwrap();
    let script = Arc::new(tokio::sync::Mutex::new(VecDeque::from(script)));

    tokio::spawn(async move {
        loop {
            let accept_result = listener.accept().await;
            let Ok((mut stream, _)) = accept_result else {
                break;
            };

            let next = {
                let mut guard = script.lock().await;
                guard.pop_front()
            };
            let Some(next) = next else {
                break;
            };

            let mut buffer = [0_u8; 2048];
            let _ = stream.read(&mut buffer).await;

            match next {
                ScriptedResponse::Status {
                    status_line,
                    headers,
                    body,
                } => {
                    let _ = write_response(&mut stream, status_line, &headers, body).await;
                }
                ScriptedResponse::DelayedStatus {
                    delay,
                    status_line,
                    headers,
                    body,
                } => {
                    tokio::time::sleep(delay).await;
                    let _ = write_response(&mut stream, status_line, &headers, body).await;
                }
            }
        }
    });

    url
}

async fn write_response(
    stream: &mut tokio::net::TcpStream,
    status_line: &str,
    headers: &[(&str, String)],
    body: &str,
) -> std::io::Result<()> {
    let mut response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        response.push_str(name);
        response.push_str(": ");
        response.push_str(value);
        response.push_str("\r\n");
    }
    response.push_str("\r\n");
    response.push_str(body);

    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

fn test_policy() -> HttpRetryPolicy {
    HttpRetryPolicy {
        max_attempts: 20,
        initial_backoff: Duration::from_millis(5),
        max_delay: Duration::from_millis(50),
        max_elapsed: kraai_test_support::HANG_TIMEOUT,
        max_rate_limit_wait: kraai_test_support::HANG_TIMEOUT,
    }
}

fn closed_port_url() -> String {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{address}/")
}

#[tokio::test]
async fn failed_attempt_record_prevents_retry_send() {
    struct RejectRetry;
    impl ProviderRetryObserver for RejectRetry {
        fn on_retry_scheduled(&self, _event: &ProviderRetryEvent) {}
        fn before_attempt(
            &self,
            unpriced_prior_attempts: u32,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
            Box::pin(async move {
                if unpriced_prior_attempts > 0 {
                    return Err(eyre!("receipt unavailable"));
                }
                Ok(())
            })
        }
    }
    let url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "500 Internal Server Error",
        headers: Vec::new(),
        body: "try again",
    }])
    .await;
    let client = reqwest::Client::builder().build().unwrap();
    let context = ProviderRequestContext::with_retry_observer(Arc::new(RejectRetry));
    let mut sends = 0;
    let result = send_with_retry("test", &test_policy(), &context, || {
        sends += 1;
        client.get(&url).send()
    })
    .await;
    assert_eq!(sends, 1);
    assert!(result.is_err_and(|error| error.to_string() == "receipt unavailable"));
}

#[tokio::test]
async fn retries_500_then_succeeds() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "500 Internal Server Error",
            headers: Vec::new(),
            body: "try again",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let client = reqwest::Client::builder().build().unwrap();

    let observer = Arc::new(RetryCollector::default());
    let context = ProviderRequestContext::with_retry_observer(observer.clone());
    let response = send_with_retry("test", &test_policy(), &context, || client.get(&url).send())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        *observer
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        [0, 1]
    );
}

#[tokio::test]
async fn retries_429_then_succeeds() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "429 Too Many Requests",
            headers: Vec::new(),
            body: "slow down",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let client = reqwest::Client::builder().build().unwrap();

    let observer = Arc::new(RetryCollector::default());
    let context = ProviderRequestContext::with_retry_observer(observer.clone());
    let response = send_with_retry("test", &test_policy(), &context, || client.get(&url).send())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        *observer
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        [0, 0]
    );
}

#[tokio::test]
async fn retries_408_then_succeeds() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "408 Request Timeout",
            headers: Vec::new(),
            body: "timeout",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let client = reqwest::Client::builder().build().unwrap();

    let observer = Arc::new(RetryCollector::default());
    let context = ProviderRequestContext::with_retry_observer(observer.clone());
    let response = send_with_retry("test", &test_policy(), &context, || client.get(&url).send())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        *observer
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        [0, 1]
    );
}

#[tokio::test]
async fn retries_409_then_succeeds() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "409 Conflict",
            headers: Vec::new(),
            body: "conflict",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &test_policy(),
        &ProviderRequestContext::default(),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn does_not_retry_client_errors() {
    let client = reqwest::Client::builder().build().unwrap();
    for (status_line, status) in [
        ("400 Bad Request", StatusCode::BAD_REQUEST),
        ("401 Unauthorized", StatusCode::UNAUTHORIZED),
    ] {
        let url = spawn_server(vec![ScriptedResponse::Status {
            status_line,
            headers: Vec::new(),
            body: "rejected",
        }])
        .await;
        let collector = Arc::new(RetryCollector::default());

        let response = send_with_retry(
            "test",
            &test_policy(),
            &ProviderRequestContext::with_retry_observer(collector.clone()),
            || client.get(&url).send(),
        )
        .await
        .unwrap();

        assert_eq!(response.status(), status);
        assert!(collector.snapshot().is_empty());
    }
}

#[tokio::test]
async fn retries_transport_connect_failure() {
    let ok_url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "200 OK",
        headers: Vec::new(),
        body: "ok",
    }])
    .await;
    let closed_url = closed_port_url();
    let client = reqwest::Client::builder().build().unwrap();
    let attempt = Arc::new(Mutex::new(0usize));

    let response = send_with_retry(
        "test",
        &test_policy(),
        &ProviderRequestContext::default(),
        || {
            let attempt = attempt.clone();
            let url = {
                let mut guard = attempt
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let current = *guard;
                *guard += 1;
                drop(guard);
                if current == 0 {
                    closed_url.clone()
                } else {
                    ok_url.clone()
                }
            };
            client.get(url).send()
        },
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn retries_transport_timeout() {
    let slow_url = spawn_server(vec![ScriptedResponse::DelayedStatus {
        delay: kraai_test_support::HANG_TIMEOUT,
        status_line: "200 OK",
        headers: Vec::new(),
        body: "slow",
    }])
    .await;
    let ok_url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "200 OK",
        headers: Vec::new(),
        body: "ok",
    }])
    .await;
    let client = reqwest::Client::builder().build().unwrap();
    let attempt = Arc::new(Mutex::new(0usize));

    let response = send_with_retry(
        "test",
        &test_policy(),
        &ProviderRequestContext::default(),
        || {
            let attempt = attempt.clone();
            let mut guard = attempt
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let current = *guard;
            *guard += 1;
            drop(guard);
            if current == 0 {
                client
                    .get(&slow_url)
                    .timeout(Duration::from_millis(10))
                    .send()
            } else {
                client.get(&ok_url).send()
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn stops_after_max_attempts() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "500 Internal Server Error",
            headers: Vec::new(),
            body: "1",
        },
        ScriptedResponse::Status {
            status_line: "500 Internal Server Error",
            headers: Vec::new(),
            body: "2",
        },
        ScriptedResponse::Status {
            status_line: "500 Internal Server Error",
            headers: Vec::new(),
            body: "3",
        },
    ])
    .await;
    let policy = HttpRetryPolicy {
        max_attempts: 3,
        initial_backoff: Duration::from_millis(1),
        max_delay: Duration::from_millis(10),
        max_elapsed: kraai_test_support::HANG_TIMEOUT,
        max_rate_limit_wait: kraai_test_support::HANG_TIMEOUT,
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(collector.snapshot().len(), 2);
}

#[tokio::test]
async fn rate_limits_with_a_reset_retry_past_the_attempt_and_elapsed_limits() {
    let rate_limited = || ScriptedResponse::Status {
        status_line: "429 Too Many Requests",
        headers: vec![("Retry-After", String::from("0"))],
        body: "slow down",
    };
    let url = spawn_server(vec![
        rate_limited(),
        rate_limited(),
        rate_limited(),
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let policy = HttpRetryPolicy {
        max_attempts: 1,
        initial_backoff: Duration::from_millis(1),
        max_delay: Duration::from_millis(10),
        max_elapsed: Duration::ZERO,
        max_rate_limit_wait: kraai_test_support::HANG_TIMEOUT,
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(collector.snapshot().len(), 3);
}

#[tokio::test]
async fn returns_rate_limit_once_waits_exceed_the_rate_limit_budget() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "429 Too Many Requests",
            headers: vec![("Retry-After", String::from("1"))],
            body: "first",
        },
        ScriptedResponse::Status {
            status_line: "429 Too Many Requests",
            headers: vec![("Retry-After", String::from("1"))],
            body: "second",
        },
    ])
    .await;
    let policy = HttpRetryPolicy {
        max_rate_limit_wait: Duration::from_millis(1_500),
        ..test_policy()
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.text().await.unwrap(), "second");
    assert_eq!(collector.snapshot().len(), 1);
}

#[tokio::test]
async fn zero_delay_rate_limits_stop_at_the_rate_limit_budget() {
    let url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "429 Too Many Requests",
        headers: vec![("Retry-After", String::from("0"))],
        body: "slow down",
    }])
    .await;
    let policy = HttpRetryPolicy {
        max_attempts: 20,
        initial_backoff: Duration::ZERO,
        max_delay: Duration::ZERO,
        max_elapsed: kraai_test_support::HANG_TIMEOUT,
        max_rate_limit_wait: Duration::ZERO,
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(collector.snapshot().is_empty());
}

#[tokio::test]
async fn rate_limits_without_a_reset_count_toward_the_attempt_limit() {
    let rate_limited = || ScriptedResponse::Status {
        status_line: "429 Too Many Requests",
        headers: Vec::new(),
        body: "slow down",
    };
    let url = spawn_server(vec![rate_limited(), rate_limited(), rate_limited()]).await;
    let policy = HttpRetryPolicy {
        max_attempts: 2,
        ..test_policy()
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.text().await.unwrap(), "slow down");
    assert_eq!(collector.snapshot().len(), 1);
}

#[tokio::test]
async fn overloads_with_a_delay_retry_past_the_attempt_and_elapsed_limits() {
    let overloaded = || ScriptedResponse::Status {
        status_line: "503 Service Unavailable",
        headers: vec![("Retry-After", String::from("0"))],
        body: "overloaded",
    };
    let url = spawn_server(vec![
        overloaded(),
        overloaded(),
        overloaded(),
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let policy = HttpRetryPolicy {
        max_attempts: 1,
        max_elapsed: Duration::ZERO,
        ..test_policy()
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(collector.snapshot().len(), 3);
}

#[tokio::test]
async fn overloads_without_a_delay_count_toward_the_attempt_limit() {
    let overloaded = || ScriptedResponse::Status {
        status_line: "503 Service Unavailable",
        headers: Vec::new(),
        body: "overloaded",
    };
    let url = spawn_server(vec![overloaded(), overloaded(), overloaded()]).await;
    let policy = HttpRetryPolicy {
        max_attempts: 2,
        ..test_policy()
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.text().await.unwrap(), "overloaded");
    assert_eq!(collector.snapshot().len(), 1);
}

#[tokio::test]
async fn overloads_wait_for_the_delay_in_the_error_body() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "503 Service Unavailable",
            headers: Vec::new(),
            body: r#"{"error":{"code":"server_is_overloaded","headers":{"retry-after-ms":"30"}}}"#,
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &test_policy(),
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let events = collector.snapshot();
    let [event] = events.as_slice() else {
        panic!("expected one retry event");
    };
    assert_eq!(event.delay, Duration::from_millis(30));
}

#[tokio::test]
async fn overloads_stop_at_the_rate_limit_budget_with_their_body() {
    let url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "503 Service Unavailable",
        headers: Vec::new(),
        body: r#"{"error":{"code":"server_is_overloaded","headers":{"retry-after":"1"}}}"#,
    }])
    .await;
    let policy = HttpRetryPolicy {
        max_rate_limit_wait: Duration::from_millis(500),
        ..test_policy()
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(collector.snapshot().is_empty());
    let error = ProviderError::from_response("OpenAI", "responses", response).await;
    assert!(
        matches!(
            error,
            ProviderError::Overloaded {
                retry_after: Some(delay),
                ..
            } if delay == Duration::from_secs(1)
        ),
        "{error}"
    );
    assert!(
        error.to_string().contains("server_is_overloaded"),
        "{error}"
    );
}

#[tokio::test]
async fn exhausted_quota_fails_without_retrying() {
    let body = r#"{"error":{"message":"You exceeded your current quota","type":"insufficient_quota","code":"insufficient_quota"}}"#;
    let url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "429 Too Many Requests",
        headers: vec![("Retry-After", String::from("0"))],
        body,
    }])
    .await;
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "test",
        &test_policy(),
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert!(collector.snapshot().is_empty());
    let error = ProviderError::from_response("OpenAI", "responses", response).await;
    assert!(matches!(error, ProviderError::QuotaExhausted(_)), "{error}");
    assert!(!error.is_transient());
    assert!(error.to_string().contains(body), "{error}");
}

#[tokio::test]
async fn usage_limits_wait_for_a_reset_within_the_budget() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "429 Too Many Requests",
            headers: Vec::new(),
            body: r#"{"error":{"type":"usage_limit_reached","resets_at":1}}"#,
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let policy = HttpRetryPolicy {
        max_attempts: 1,
        ..test_policy()
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "responses",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let events = collector.snapshot();
    assert_eq!(events.len(), 1);
    assert_eq!(events.first().unwrap().reason, "HTTP 429 Too Many Requests");
}

#[tokio::test]
async fn usage_limits_beyond_the_budget_fail_at_once_with_their_reset() {
    let url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "429 Too Many Requests",
        headers: Vec::new(),
        body: r#"{"error":{"type":"usage_limit_reached","message":"The usage limit has been reached","resets_in_seconds":7260}}"#,
    }])
    .await;
    let cooldown = Arc::new(ProviderCooldown::default());
    let collector = Arc::new(RetryCollector::default());
    let context = ProviderRequestContext::with_retry_observer(collector.clone())
        .with_cooldown(cooldown.clone());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry("responses", &test_policy(), &context, || {
        client.get(&url).send()
    })
    .await
    .unwrap();

    assert!(collector.snapshot().is_empty());
    assert!(cooldown.remaining().0 > Duration::from_secs(7200));
    let error = ProviderError::from_response("OpenAI Codex", "responses", response).await;
    assert!(
        matches!(
            error,
            ProviderError::RateLimited {
                retry_after: Some(delay),
                ..
            } if delay == Duration::from_secs(7260)
        ),
        "{error}"
    );
    assert!(error.to_string().ends_with("(resets in 2h 1m)"), "{error}");
}

#[tokio::test]
async fn a_pause_from_an_overload_fails_later_requests_as_overloaded() {
    let url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "503 Service Unavailable",
        headers: vec![("Retry-After", String::from("7260"))],
        body: "overloaded",
    }])
    .await;
    let cooldown = Arc::new(ProviderCooldown::default());
    let context = ProviderRequestContext::default().with_cooldown(cooldown);
    let client = reqwest::Client::builder().build().unwrap();
    let send = || client.get(&url).send();

    let response = send_with_retry("responses", &test_policy(), &context, send)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let error = send_with_retry("responses", &test_policy(), &context, send)
        .await
        .unwrap_err();
    let error = error.downcast_ref::<ProviderError>().unwrap();
    assert!(matches!(error, ProviderError::Overloaded { .. }), "{error}");
    assert!(
        error
            .to_string()
            .starts_with("responses is paused by an earlier overload (retry in 2h"),
        "{error}"
    );
}

#[tokio::test]
async fn slow_rate_limited_responses_leave_the_error_budget_alone() {
    let url = spawn_server(vec![
        ScriptedResponse::DelayedStatus {
            delay: Duration::from_millis(400),
            status_line: "429 Too Many Requests",
            headers: vec![("Retry-After", String::from("0"))],
            body: "slow down",
        },
        ScriptedResponse::Status {
            status_line: "500 Internal Server Error",
            headers: Vec::new(),
            body: "try again",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let policy = HttpRetryPolicy {
        max_elapsed: Duration::from_millis(300),
        ..test_policy()
    };
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry("test", &policy, &ProviderRequestContext::default(), || {
        client.get(&url).send()
    })
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn emits_retry_events_with_exact_number_and_delay() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "500 Internal Server Error",
            headers: Vec::new(),
            body: "1",
        },
        ScriptedResponse::Status {
            status_line: "500 Internal Server Error",
            headers: Vec::new(),
            body: "2",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let policy = HttpRetryPolicy {
        max_attempts: 3,
        initial_backoff: Duration::from_millis(7),
        max_delay: Duration::from_millis(20),
        max_elapsed: kraai_test_support::HANG_TIMEOUT,
        max_rate_limit_wait: kraai_test_support::HANG_TIMEOUT,
    };
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "responses",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let events = collector.snapshot();
    assert_eq!(events.len(), 2);
    let [first, second] = events.as_slice() else {
        panic!("expected two retry events");
    };
    assert_eq!(first.operation, "responses");
    assert_eq!(first.retry_number, 1);
    assert!(first.delay >= Duration::from_micros(5_600));
    assert!(first.delay <= Duration::from_micros(8_400));
    assert_eq!(second.retry_number, 2);
    assert!(second.delay >= Duration::from_micros(11_200));
    assert!(second.delay <= Duration::from_micros(16_800));
}

#[tokio::test]
async fn a_shorter_retry_after_still_waits_the_backoff() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "429 Too Many Requests",
            headers: vec![("Retry-After", String::from("0"))],
            body: "wait",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "responses",
        &test_policy(),
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let events = collector.snapshot();
    let [event] = events.as_slice() else {
        panic!("expected one retry event");
    };
    assert!(event.delay >= Duration::from_millis(4));
    assert!(event.delay <= Duration::from_millis(6));
}

#[tokio::test]
async fn falls_back_when_retry_after_is_invalid() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "503 Service Unavailable",
            headers: vec![("Retry-After", String::from("not-a-date"))],
            body: "wait",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let collector = Arc::new(RetryCollector::default());
    let policy = HttpRetryPolicy {
        max_attempts: 2,
        initial_backoff: Duration::from_millis(11),
        max_delay: Duration::from_millis(20),
        max_elapsed: kraai_test_support::HANG_TIMEOUT,
        max_rate_limit_wait: kraai_test_support::HANG_TIMEOUT,
    };
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "responses",
        &policy,
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let events = collector.snapshot();
    let [event] = events.as_slice() else {
        panic!("expected one retry event");
    };
    assert!(event.delay >= Duration::from_micros(8_800));
    assert!(event.delay <= Duration::from_micros(13_200));
}

#[test]
fn jitter_and_backoff_stay_within_limits() {
    assert_eq!(
        apply_jitter(Duration::from_secs(10), 80),
        Duration::from_secs(8)
    );
    assert_eq!(
        apply_jitter(Duration::from_secs(10), 120),
        Duration::from_secs(12)
    );
    assert!(
        DEFAULT_HTTP_RETRY_POLICY.backoff_for_retry(u32::MAX)
            <= DEFAULT_HTTP_RETRY_POLICY.max_delay
    );
}

#[tokio::test]
async fn returns_rate_limit_when_retry_after_exceeds_the_budget() {
    let url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "429 Too Many Requests",
        headers: vec![("Retry-After", String::from("999999"))],
        body: "wait",
    }])
    .await;
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "responses",
        &test_policy(),
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(collector.snapshot().is_empty());
}

#[tokio::test]
async fn honors_retry_after_longer_than_max_delay_within_the_budget() {
    let url = spawn_server(vec![
        ScriptedResponse::Status {
            status_line: "429 Too Many Requests",
            headers: vec![("Retry-After", String::from("1"))],
            body: "wait",
        },
        ScriptedResponse::Status {
            status_line: "200 OK",
            headers: Vec::new(),
            body: "ok",
        },
    ])
    .await;
    let collector = Arc::new(RetryCollector::default());
    let client = reqwest::Client::builder().build().unwrap();

    let response = send_with_retry(
        "responses",
        &test_policy(),
        &ProviderRequestContext::with_retry_observer(collector.clone()),
        || client.get(&url).send(),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        collector.snapshot().first().map(|event| event.delay),
        Some(Duration::from_secs(1))
    );
}

#[tokio::test]
async fn zero_attempt_policy_is_normalized_to_one_attempt() {
    let url = spawn_server(vec![ScriptedResponse::Status {
        status_line: "200 OK",
        headers: Vec::new(),
        body: "ok",
    }])
    .await;
    let client = reqwest::Client::builder().build().unwrap();
    let policy = HttpRetryPolicy {
        max_attempts: 0,
        initial_backoff: Duration::ZERO,
        max_delay: Duration::ZERO,
        max_elapsed: Duration::ZERO,
        max_rate_limit_wait: Duration::ZERO,
    };

    let response = send_with_retry("test", &policy, &ProviderRequestContext::default(), || {
        client.get(&url).send()
    })
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn shared_cooldown_beyond_the_budget_fails_fast_without_sending() {
    let cooldown = Arc::new(ProviderCooldown::default());
    cooldown.defer(kraai_test_support::HANG_TIMEOUT * 2, PauseCause::RateLimit);
    let context = ProviderRequestContext::default().with_cooldown(cooldown);
    let sent = std::sync::atomic::AtomicBool::new(false);
    let client = reqwest::Client::builder().build().unwrap();
    let Err(error) = send_with_retry("responses", &test_policy(), &context, || {
        sent.store(true, std::sync::atomic::Ordering::SeqCst);
        client.get("http://127.0.0.1:9/").send()
    })
    .await
    else {
        panic!("cooldown must stop the request");
    };
    assert!(!sent.load(std::sync::atomic::Ordering::SeqCst));
    assert!(matches!(
        error.downcast_ref::<ProviderError>(),
        Some(ProviderError::RateLimited {
            retry_after: Some(_),
            ..
        })
    ));
    assert!(crate::is_transient_error(&error));
}

#[test]
fn statuses_classify_into_transient_and_permanent_failures() {
    let classify = |status| ProviderError::from_status(status, None, String::new());
    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::REQUEST_TIMEOUT,
    ] {
        assert!(classify(status).is_transient(), "{status}");
    }
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::UNAUTHORIZED,
        StatusCode::NOT_FOUND,
    ] {
        assert!(!classify(status).is_transient(), "{status}");
    }
    assert!(matches!(
        ProviderError::from_body(
            StatusCode::BAD_REQUEST,
            &reqwest::header::HeaderMap::new(),
            r#"{"error":{"code":"context_length_exceeded"}}"#,
            String::new()
        ),
        ProviderError::ContextWindowExceeded(_)
    ));
    let from_body = |status, body| {
        ProviderError::from_body(
            status,
            &reqwest::header::HeaderMap::new(),
            body,
            String::new(),
        )
    };
    assert!(matches!(
        from_body(
            StatusCode::from_u16(529).unwrap(),
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#
        ),
        ProviderError::Overloaded {
            retry_after: None,
            ..
        }
    ));
    assert!(matches!(
        from_body(StatusCode::SERVICE_UNAVAILABLE, "Service Unavailable"),
        ProviderError::Unavailable {
            status: Some(503),
            ..
        }
    ));
}

#[test]
fn a_delay_too_large_for_the_clock_leaves_the_cooldown_alone() {
    let cooldown = ProviderCooldown::default();
    cooldown.defer(Duration::MAX, PauseCause::Overload);
    assert_eq!(cooldown.remaining().0, Duration::ZERO);
}
