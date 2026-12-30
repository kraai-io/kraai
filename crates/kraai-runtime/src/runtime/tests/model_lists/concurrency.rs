use super::{Process, SyncRequest, Upstream, unix_millis};
use kraai_test_support::hang_guard;
use kraai_types::ProviderId;

#[tokio::test]
async fn a_blocked_poll_does_not_block_reload_or_install_an_obsolete_list() {
    let upstream = Upstream::default();
    let process = Process::start(&upstream, None).await;
    let runtime = &process.harness.runtime;
    let gate = upstream.gate.lock().await;
    let polling = {
        let runtime = runtime.clone();
        tokio::spawn(async move {
            runtime
                .poll_model_lists(unix_millis(), SyncRequest::CONFIG_LOADED)
                .await;
        })
    };
    process.wait_for_attempts(1).await;

    {
        let _reload = runtime.config_reload.try_lock().unwrap();
        runtime.model_lists.reset();
    }
    hang_guard(polling).await.unwrap().unwrap();
    assert!(process.listed().await.is_empty());

    drop(gate);
    hang_guard(runtime.load_model_list(ProviderId::new("listed")))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(process.attempts(), 2);
    assert_eq!(process.listed().await, ["model-1"]);
    process.harness.shutdown().await;
}

#[tokio::test]
async fn manual_requests_coalesce_before_spawn_and_reset_with_the_generation() {
    let upstream = Upstream::default();
    let process = Process::start(&upstream, None).await;
    let runtime = &process.harness.runtime;
    let provider = ProviderId::new("listed");
    let reload = runtime.config_reload.lock().await;
    runtime.spawn_model_list_refetch(provider.clone());
    assert!(futures::poll!(Box::pin(runtime.refetch_model_list(&provider))).is_ready());
    runtime.model_lists.reset();
    let gate = upstream.gate.lock().await;
    runtime.spawn_model_list_refetch(provider.clone());
    drop(reload);
    process.wait_for_attempts(1).await;
    assert!(futures::poll!(Box::pin(runtime.refetch_model_list(&provider))).is_ready());

    let mut loading = Box::pin(runtime.load_model_list(provider));
    assert!(futures::poll!(&mut loading).is_pending());
    drop(gate);
    hang_guard(loading).await.unwrap().unwrap();
    assert_eq!(process.attempts(), 1);
    assert_eq!(process.listed().await, ["model-1"]);
    process.harness.shutdown().await;
}

#[tokio::test]
async fn a_load_picks_up_a_peer_fetch_without_waiting_for_the_next_poll() {
    let upstream = Upstream::default();
    let first = Process::start(&upstream, None).await;
    let second = Process::start(&upstream, Some(first.harness.data_dir.clone())).await;
    let gate = upstream.gate.lock().await;
    first
        .harness
        .runtime
        .spawn_model_list_refetch(ProviderId::new("listed"));
    first.wait_for_attempts(1).await;

    let mut loading = Box::pin(
        second
            .harness
            .runtime
            .load_model_list(ProviderId::new("listed")),
    );
    assert!(futures::poll!(&mut loading).is_pending());
    second
        .harness
        .runtime
        .poll_model_lists(unix_millis(), SyncRequest::POLL)
        .await;
    assert!(futures::poll!(&mut loading).is_pending());
    drop(gate);
    hang_guard(loading).await.unwrap().unwrap();
    assert_eq!(second.attempts(), 0);
    assert_eq!(second.listed().await, ["model-1"]);
    second.harness.shutdown().await;
    first.harness.shutdown().await;
}

#[tokio::test]
async fn a_fetch_that_lost_its_claim_cannot_install_before_the_renewal_tick() {
    let upstream = Upstream::default();
    let process = Process::start(&upstream, None).await;
    let gate = upstream.gate.lock().await;
    let fetching = {
        let runtime = process.harness.runtime.clone();
        tokio::spawn(async move { runtime.refetch_model_list(&ProviderId::new("listed")).await })
    };
    process.wait_for_attempts(1).await;
    rusqlite::Connection::open(process.harness.data_dir.join("kraai.sqlite3"))
        .unwrap()
        .execute(
            "UPDATE model_lists SET claimed_until = claimed_until + 1",
            [],
        )
        .unwrap();
    drop(gate);
    hang_guard(fetching).await.unwrap().unwrap();
    assert!(process.listed().await.is_empty());
    process.harness.shutdown().await;
}

#[tokio::test]
async fn exclusive_startup_discovers_models_despite_an_unexpired_abandoned_claim() {
    let upstream = Upstream::default();
    let directory = tempfile::tempdir().unwrap();
    let previous = kraai_persistence::Persistence::open_exclusive(directory.path())
        .await
        .unwrap();
    let now = unix_millis();
    assert!(
        previous
            .model_lists()
            .claim(&ProviderId::new("listed"), None, now, now + 60_000)
            .await
            .unwrap()
    );
    previous.sessions().sqlite_database().close().await.unwrap();

    let process = Process::exclusive(&upstream, &directory).await;
    process
        .harness
        .runtime
        .poll_model_lists(now, SyncRequest::CONFIG_LOADED)
        .await;
    assert_eq!(process.listed().await, ["model-1"]);
    process.harness.shutdown().await;
}
