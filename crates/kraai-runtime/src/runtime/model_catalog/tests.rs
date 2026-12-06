use kraai_test_support::hang_guard;

use super::*;

#[tokio::test]
async fn catalog_updates_coalesce_and_stop_with_the_catalog() {
    let (catalog, updates) = watch::channel(0);
    let events = RuntimeEventSender::new(8);
    let mut received = events.subscribe();
    let forwarding = forward_model_catalog_updates(updates, events);
    tokio::pin!(forwarding);
    assert!(futures::poll!(&mut forwarding).is_pending());
    assert!(received.try_recv().is_err());

    catalog.send_replace(1);
    catalog.send_replace(2);
    assert!(futures::poll!(&mut forwarding).is_pending());
    let event = received.try_recv().unwrap().event;
    assert!(matches!(event, Event::ModelsUpdated));
    assert!(event.session_id().is_none());
    assert!(received.try_recv().is_err());

    drop(catalog);
    hang_guard(forwarding).await.unwrap();
    assert!(received.try_recv().is_err());
}
