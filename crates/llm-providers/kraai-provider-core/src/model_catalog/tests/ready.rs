use futures::FutureExt;
use serde_json::json;

use super::*;

fn snapshot(fetched_at: u64) -> Value {
    json!({
        "fetched_at": fetched_at,
        "providers": {"openai": {"models": {"model": {}}}}
    })
}

#[tokio::test]
async fn ready_waits_for_the_first_catalog_when_nothing_is_cached() {
    let directory = tempfile::tempdir().unwrap();
    let catalog = ModelCatalog::new(Some(directory.path().join("models.sqlite3")));
    catalog.initialize().await;
    assert!(catalog.ready().now_or_never().is_none());

    install(&catalog, snapshot(1)).await;
    assert!(catalog.ready().now_or_never().is_some());
}

#[tokio::test]
async fn ready_does_not_wait_for_a_refresh_when_a_stale_catalog_is_cached() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("models.sqlite3");
    install(&ModelCatalog::new(Some(path.clone())), snapshot(1)).await;

    let catalog = ModelCatalog::new(Some(path));
    catalog.initialize().await;
    assert!(catalog.ready().now_or_never().is_some());
}
