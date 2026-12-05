use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

use super::*;
use crate::proxy::request::read_request_head;

async fn connect(target: &str, upstream: &str) -> String {
    let (mut client, mut server) = tokio::io::duplex(4096);
    client
        .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\nhello").as_bytes())
        .await
        .unwrap();
    client.shutdown().await.unwrap();
    let head = read_request_head(&mut server).await.unwrap();
    open(server, head, upstream).await.unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn catalog_connect_tunnels_bytes_both_ways() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = listener.local_addr().unwrap().to_string();
    let echo = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut received = Vec::new();
        stream.read_to_end(&mut received).await.unwrap();
        stream.write_all(&received).await.unwrap();
        received
    });
    assert_eq!(
        connect(CATALOG_AUTHORITY, &upstream).await,
        "HTTP/1.1 200 Connection Established\r\n\r\nhello"
    );
    assert_eq!(echo.await.unwrap(), b"hello");
}

#[tokio::test]
async fn connect_to_any_other_host_is_forbidden() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = listener.local_addr().unwrap().to_string();
    for target in ["api.openai.com:443", "models.dev:80", &upstream] {
        assert!(
            connect(target, &upstream)
                .await
                .starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "{target}"
        );
    }
}
