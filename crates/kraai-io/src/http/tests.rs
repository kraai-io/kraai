use super::*;
use kraai_test_support::{HANG_TIMEOUT, http};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TIMEOUTS: HttpTimeouts = HttpTimeouts {
    connect: Some(HANG_TIMEOUT.saturating_mul(2)),
    read: Some(HANG_TIMEOUT.saturating_mul(2)),
    request: Some(HANG_TIMEOUT.saturating_mul(2)),
};

async fn response(wire: &'static [u8]) -> Response {
    let mut listener = http::Listener::bind(http::PATH).await.unwrap();
    let url = listener.url().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = stream.read(&mut request).await.unwrap();
        stream.write_all(wire).await.unwrap();
    });
    client_builder(TIMEOUTS, reqwest::redirect::Policy::none())
        .tls_certs_only([])
        .no_proxy()
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn shared_clients_never_ask_for_a_compressed_response() {
    for client in [
        build_streaming_http_client(),
        build_finite_http_client(),
        client_builder(HttpTimeouts::default(), reqwest::redirect::Policy::none()).build(),
    ] {
        let (url, server) = http::scripted(http::PATH, vec![("200 OK", String::new())])
            .await
            .unwrap();
        client.unwrap().get(url).send().await.unwrap();
        let requests = server.await.unwrap().unwrap();
        assert!(
            !requests
                .concat()
                .to_ascii_lowercase()
                .contains("accept-encoding"),
            "{requests:?}"
        );
    }
}

#[tokio::test]
async fn bounded_body_rejects_advertised_and_chunked_overflow() {
    for wire in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nhe\r\n3\r\nllo\r\n0\r\n\r\n"[..],
    ] {
        assert!(matches!(read_response_body(response(wire).await, 4).await,
            Err(BodyReadError::TooLarge { limit: 4 })));
    }
}

#[tokio::test]
async fn bounded_body_accepts_exact_limit_and_rejects_truncated_transport() {
    let wire = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
    assert_eq!(
        read_response_body(response(wire).await, 5).await.unwrap(),
        b"hello"
    );
    let wire = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhi";
    assert!(matches!(
        read_response_body(response(wire).await, 5).await,
        Err(BodyReadError::Transport(_))
    ));
}

#[tokio::test]
async fn prefix_marks_overflow_without_confusing_exact_limit() {
    let wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nhe\r\n3\r\nllo\r\n0\r\n\r\n";
    assert_eq!(
        read_response_prefix(response(wire).await, 4).await.unwrap(),
        ReadPrefix {
            bytes: b"hell".to_vec(),
            truncated: true,
        }
    );
    assert_eq!(
        read_response_prefix(response(wire).await, 5).await.unwrap(),
        ReadPrefix {
            bytes: b"hello".to_vec(),
            truncated: false,
        }
    );
    assert_eq!(
        read_response_prefix(response(wire).await, 0).await.unwrap(),
        ReadPrefix {
            bytes: Vec::new(),
            truncated: true,
        }
    );
}

#[tokio::test]
async fn redirect_policy_is_explicit() {
    let response = response(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    assert_eq!(response.status(), reqwest::StatusCode::FOUND);
}

#[tokio::test]
async fn text_prefix_preserves_charset_and_bom_decoding() {
    let wire = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=iso-8859-1\r\nContent-Length: 4\r\nConnection: close\r\n\r\ncaf\xe9";
    assert_eq!(
        read_response_text_prefix(response(wire).await, 4)
            .await
            .unwrap(),
        TextPrefix {
            text: "café".into(),
            truncated: false,
        }
    );
    let wire = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 5\r\nConnection: close\r\n\r\n\xef\xbb\xbf{}";
    assert_eq!(
        read_response_text_prefix(response(wire).await, 5)
            .await
            .unwrap()
            .text,
        "{}"
    );
}

#[tokio::test]
async fn finite_client_times_out_waiting_for_headers() {
    let mut listener = http::Listener::bind(http::PATH).await.unwrap();
    let url = listener.url().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = stream.read(&mut request).await;
        tokio::time::sleep(HANG_TIMEOUT).await;
    });
    let client = client_builder(
        HttpTimeouts {
            connect: Some(Duration::from_millis(100)),
            read: Some(Duration::from_millis(100)),
            request: None,
        },
        reqwest::redirect::Policy::default(),
    )
    .timeout(Duration::from_millis(25))
    .tls_certs_only([])
    .build()
    .unwrap();

    let error = client.get(url).send().await.unwrap_err();

    assert!(error.is_timeout());
}

#[tokio::test]
async fn a_lazy_client_reports_why_setup_failed_and_tries_again() {
    static BUILDS: AtomicUsize = AtomicUsize::new(0);
    let client = LazyClient::new(|| {
        let builder = Client::builder().tls_certs_only([]);
        match BUILDS.fetch_add(1, Ordering::Relaxed) {
            0 => builder.user_agent("\n").build(),
            _ => builder.build(),
        }
    });
    assert_eq!(BUILDS.load(Ordering::Relaxed), 0);
    let error = client.get().await.unwrap_err();
    assert_eq!(error.to_string(), "Failed to set up the HTTP client");
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_builder)
    );
    for _ in 0..2 {
        client.get().await.unwrap();
    }
    assert_eq!(BUILDS.load(Ordering::Relaxed), 2);
}
