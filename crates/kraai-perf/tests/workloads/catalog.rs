use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use baseline_perf::section_async;
use color_eyre::eyre::{self, Result, ensure};
use flate2::Compression;
use flate2::write::GzEncoder;
use kraai_runtime::{ModelCatalog, RuntimeStartupState};
use kraai_test_support::http::{Listener, PATH, read_request};
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;
use tokio_util::task::AbortOnDropHandle;

use crate::fixtures::model::{self, ModelServer, Reply};
use crate::fixtures::{self, runtime};

const CONTEXT: usize = 123_456;
const PROVIDERS: usize = 160;
const MODELS: usize = 40;
const CHUNK_BYTES: usize = 40 * 1024;
/// With `CHUNK_BYTES`, a link of about 80 Mbit/s.
const CHUNK_INTERVAL: Duration = Duration::from_millis(4);

#[tokio::test]
async fn first_message() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(vec![Reply::Text("Done.".into())]).await?;
    runtime::prepare(directory, &server.url)?;
    let (source, _link) = serve(catalog()?).await?;
    let catalog = ModelCatalog::with_source(Some(directory.join("models.sqlite3")), source);
    let builder = kraai_perf::runtime(directory)
        .await?
        .model_catalog(Arc::new(catalog));

    let handle = section_async(async {
        let handle = builder.build_on(&tokio::runtime::Handle::current());
        ensure!(
            handle.wait_for_startup().await? == RuntimeStartupState::ready(),
            "Runtime did not become ready"
        );
        let session = runtime::create_session(&handle, directory).await?;
        runtime::run_turn(&handle, &session).await?;
        eyre::Ok(handle)
    })
    .await?;

    let models = handle.list_models().await?;
    ensure!(
        models.get(model::PROVIDER).is_some_and(|models| models
            .iter()
            .any(|known| known.id == model::MODEL && known.max_context == Some(CONTEXT))),
        "The downloaded catalog was not used: {models:?}"
    );
    runtime::shutdown(handle).await
}

async fn serve(catalog: Vec<u8>) -> Result<(String, AbortOnDropHandle<()>)> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&catalog)?;
    let compressed = encoder.finish()?;
    let mut listener = Listener::bind(PATH).await?;
    let url = listener.url()?;
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let Ok(request) = read_request(&mut stream).await else {
                continue;
            };
            let (encoding, body) = if request
                .to_ascii_lowercase()
                .contains("accept-encoding: gzip")
            {
                ("Content-Encoding: gzip\r\n", &compressed)
            } else {
                ("", &catalog)
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{encoding}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let mut link = tokio::time::interval(CHUNK_INTERVAL);
            for chunk in std::iter::once(head.as_bytes()).chain(body.chunks(CHUNK_BYTES)) {
                link.tick().await;
                if stream.write_all(chunk).await.is_err() {
                    break;
                }
            }
        }
    });
    Ok((url, AbortOnDropHandle::new(task)))
}

fn catalog() -> Result<Vec<u8>> {
    let mut providers = Map::new();
    for provider in 0..PROVIDERS {
        let models: Map<_, _> = (0..MODELS)
            .map(|index| {
                entry(
                    &format!("model-{provider}-{index}"),
                    provider * MODELS + index,
                )
            })
            .collect();
        providers.insert(format!("provider-{provider}"), json!({"models": models}));
    }
    let models = Map::from_iter([entry(model::MODEL, 0)]);
    providers.insert("maker".into(), json!({"models": models}));
    Ok(serde_json::to_vec(&providers)?)
}

fn entry(id: &str, index: usize) -> (String, Value) {
    let mut digits = index;
    let description: String = (0..90)
        .map(|_| {
            digits = digits
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            format!("word{} ", (digits >> 33) % 100)
        })
        .collect();
    let model = json!({
        "id": id,
        "name": id,
        "description": description,
        "attachment": true,
        "reasoning": true,
        "tool_call": true,
        "structured_output": true,
        "release_date": "2026-01-01",
        "last_updated": "2026-01-01",
        "modalities": {"input": ["text", "image"], "output": ["text"]},
        "open_weights": false,
        "limit": {"context": CONTEXT, "output": 4096 + index},
        "cost": {"input": 2, "output": 6, "cache_read": 0.25},
    });
    (id.to_owned(), model)
}
