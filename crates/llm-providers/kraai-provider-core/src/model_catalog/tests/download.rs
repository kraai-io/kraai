use std::io::Write;

use flate2::{Compression, write::GzEncoder};
use kraai_test_support::{hang_guard, http};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::task::JoinHandle;

use super::*;

fn snapshot(context: usize) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "openai": {"models": {"model": {
            "limit": {"context": context},
            "cost": {"input": 1, "output": 2}
        }}}
    }))
    .unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn response(headers: &str, length: usize, body: &[u8]) -> Vec<u8> {
    let mut wire = format!(
        "HTTP/1.1 200 OK\r\n{headers}Content-Length: {length}\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    wire.extend_from_slice(body);
    wire
}

fn compressed(body: &[u8]) -> Vec<u8> {
    response("Content-Encoding: gzip\r\n", body.len(), body)
}

async fn serve(wire: Vec<u8>) -> (String, JoinHandle<String>) {
    let mut listener = http::Listener::bind(http::PATH).await.unwrap();
    let url = listener.url().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = http::read_request(&mut stream).await.unwrap();
        let _ = stream.write_all(&wire).await;
        let _ = stream.shutdown().await;
        request
    });
    (url, server)
}

async fn context(catalog: &ModelCatalog) -> Option<usize> {
    catalog
        .metadata(Some("openai"), None, "model")
        .await
        .and_then(|metadata| metadata.max_context)
}

#[tokio::test]
async fn compressed_and_plain_responses_store_the_same_catalog() {
    let body = snapshot(4096);
    let packed = gzip(&body);
    for wire in [
        compressed(&packed),
        response("Content-Encoding: x-gzip\r\n", packed.len(), &packed),
        response("", packed.len(), &packed),
        response("", body.len(), &body),
        response("Content-Encoding: identity\r\n", body.len(), &body),
    ] {
        let (url, server) = serve(wire).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("models.sqlite3");
        let catalog = ModelCatalog::with_source(Some(path.clone()), url);
        assert!(hang_guard(catalog.refresh()).await.unwrap());
        let request = server.await.unwrap().to_ascii_lowercase();
        assert!(
            request.contains("\r\naccept-encoding: gzip\r\n"),
            "{request}"
        );

        let restarted = ModelCatalog::new(Some(path));
        restarted.initialize().await;
        assert_eq!(context(&restarted).await, Some(4096));
        assert!(
            restarted
                .lookup(
                    Some("openai"),
                    None,
                    "model",
                    CatalogPricingSource::Provider
                )
                .await
                .is_some()
        );
    }
}

#[tokio::test]
async fn unusable_responses_fail_the_fetch_and_keep_the_cached_catalog() {
    let packed = gzip(&snapshot(8192));
    let half = &packed[..packed.len() / 2];
    let mut corrupt = packed.clone();
    let checksum = corrupt.len() - 8;
    corrupt[checksum] ^= 1;
    let mut oversized = snapshot(8192);
    oversized.resize(MAX_BYTES + 1, b' ');
    let oversized = gzip(&oversized);
    assert!(oversized.len() < MAX_BYTES / 100);
    for wire in [
        compressed(half),
        response("Content-Encoding: gzip\r\n", packed.len(), half),
        compressed(&corrupt),
        compressed(&oversized),
        response("Content-Encoding: br\r\n", 4, b"\x0b\x02\x80\x03"),
    ] {
        let (url, server) = serve(wire).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("models.sqlite3");
        let cached = ModelCatalog::new(Some(path.clone()));
        cached.install(snapshot(4096), 123).await.unwrap();
        let catalog = ModelCatalog::with_source(Some(path), url);
        assert!(!hang_guard(catalog.refresh()).await.unwrap());
        server.await.unwrap();
        assert_eq!(context(&catalog).await, Some(4096));
        assert_eq!(
            catalog.observe().await.map(|meta| meta.fetched_at),
            Some(123)
        );
    }
}
