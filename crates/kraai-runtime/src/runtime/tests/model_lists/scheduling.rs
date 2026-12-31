use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::Duration;

use kraai_types::ProviderId;

use super::{MAX_AGE, Process, SyncRequest, Upstream, unix_millis};
use crate::runtime::model_lists::sleep_until_poll;

async fn advance(duration: Duration) {
    tokio::time::advance(duration).await;
    tokio::time::sleep(Duration::from_millis(1)).await;
}

#[tokio::test(start_paused = true)]
async fn suspend_past_expiry_wakes_the_poll_within_one_minute() {
    let mut wait = Box::pin(sleep_until_poll(MAX_AGE, 0, || super::STALE));
    assert!(futures::poll!(&mut wait).is_pending());
    advance(Duration::from_secs(59)).await;
    assert!(futures::poll!(&mut wait).is_pending());
    advance(Duration::from_secs(1)).await;
    assert!(futures::poll!(wait).is_ready());
}

#[tokio::test(start_paused = true)]
async fn a_clock_jump_keeps_the_short_delay_left_before_expiry() {
    let mut wait = Box::pin(sleep_until_poll(Duration::from_secs(120), 0, || 117_000));
    assert!(futures::poll!(&mut wait).is_pending());
    advance(Duration::from_secs(60)).await;
    assert!(futures::poll!(&mut wait).is_pending());
    advance(Duration::from_secs(2)).await;
    assert!(futures::poll!(&mut wait).is_pending());
    advance(Duration::from_secs(1)).await;
    assert!(futures::poll!(wait).is_ready());
}

#[tokio::test]
async fn exclusive_sync_without_list_sources_waits_for_notification() {
    let upstream = Upstream::default();
    upstream.unlisted.store(true, Ordering::SeqCst);
    let directory = tempfile::tempdir().unwrap();
    let process = Process::exclusive(&upstream, &directory).await;
    let runtime = &process.harness.runtime;
    tokio::time::pause();
    let mut shared = None;
    let mut next = Box::pin(runtime.next_model_list_request(&mut shared));
    assert!(futures::poll!(&mut next).is_pending());
    advance(MAX_AGE * 2).await;
    assert!(futures::poll!(&mut next).is_pending());

    upstream.unlisted.store(false, Ordering::SeqCst);
    runtime.model_lists.reset();
    runtime.model_lists.request_sync(SyncRequest::CONFIG_LOADED);
    assert_eq!(
        futures::poll!(next),
        Poll::Ready(SyncRequest::CONFIG_LOADED)
    );
    tokio::time::resume();
    process.harness.shutdown().await;
}

#[tokio::test]
async fn exclusive_sync_sleeps_through_backoff_and_reschedules_after_a_forced_fetch() {
    let upstream = Upstream::default();
    upstream.failing.store(true, Ordering::SeqCst);
    let directory = tempfile::tempdir().unwrap();
    let process = Process::exclusive(&upstream, &directory).await;
    let runtime = &process.harness.runtime;
    runtime
        .poll_model_lists(unix_millis(), SyncRequest::POLL)
        .await;
    tokio::time::pause();
    let mut shared = None;
    let mut next = Box::pin(runtime.next_model_list_request(&mut shared));
    assert!(futures::poll!(&mut next).is_pending());
    advance(Duration::from_secs(60)).await;
    assert!(futures::poll!(&mut next).is_pending());
    advance(Duration::from_secs(61)).await;
    assert_eq!(futures::poll!(next), Poll::Ready(SyncRequest::POLL));

    let mut next = Box::pin(runtime.next_model_list_request(&mut shared));
    assert!(futures::poll!(&mut next).is_pending());
    tokio::time::resume();
    upstream.failing.store(false, Ordering::SeqCst);
    runtime.refetch_model_list(&ProviderId::new("listed")).await;
    tokio::time::pause();
    assert!(futures::poll!(&mut next).is_pending());
    advance(MAX_AGE / 2).await;
    assert!(futures::poll!(&mut next).is_pending());
    advance(MAX_AGE / 2 + Duration::from_secs(1)).await;
    assert_eq!(futures::poll!(next), Poll::Ready(SyncRequest::POLL));
    tokio::time::resume();
    process.harness.shutdown().await;
}

#[tokio::test]
async fn a_shared_store_still_polls_fresh_lists_every_five_seconds() {
    let process = Process::start(&Upstream::default(), None).await;
    let runtime = &process.harness.runtime;
    runtime
        .poll_model_lists(unix_millis(), SyncRequest::POLL)
        .await;
    tokio::time::pause();
    let mut shared = None;
    let mut next = Box::pin(runtime.next_model_list_request(&mut shared));
    assert!(futures::poll!(&mut next).is_pending());
    advance(Duration::from_secs(4)).await;
    runtime.model_lists.request_sync(SyncRequest::REFRESH);
    assert_eq!(futures::poll!(next), Poll::Ready(SyncRequest::REFRESH));
    let mut next = Box::pin(runtime.next_model_list_request(&mut shared));
    assert!(futures::poll!(&mut next).is_pending());
    advance(Duration::from_secs(2)).await;
    assert_eq!(futures::poll!(next), Poll::Ready(SyncRequest::POLL));
    tokio::time::resume();
    process.harness.shutdown().await;
}
