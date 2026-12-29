use rand::{RngExt, SeedableRng, rngs::StdRng};
use tokio::sync::broadcast;

use super::*;
use crate::Event;

fn event(sequence: u64) -> Arc<RuntimeEvent> {
    Arc::new(RuntimeEvent {
        sequence,
        event: Event::ConfigLoaded,
    })
}

#[test]
fn empty_channels_allocate_no_slots_and_drop_unread_payloads_with_the_last_reader() {
    let sender = Sender::new(1024);
    let mut fast = sender.subscribe();
    let slow = fast.resubscribe();
    assert_eq!(fast.changes.borrow().lock().unwrap().events.capacity(), 0);
    let message = event(1);
    sender.send(message.clone());
    assert!(Arc::ptr_eq(&message, &fast.try_recv().unwrap()));
    assert_eq!(Arc::strong_count(&message), 2);
    drop(slow);
    assert_eq!(Arc::strong_count(&message), 1);
}

#[test]
fn scoped_and_broadcast_receivers_agree_through_churn_and_lag() {
    let scoped = Sender::new(7);
    let (reference, reader) = broadcast::channel(7);
    let mut readers = vec![(scoped.subscribe(), reader)];
    let mut rng = StdRng::seed_from_u64(17);
    for sequence in 0..20_000 {
        let count = readers.len();
        let index = rng.random_range(0..count);
        let (rx, expected) = &mut readers[index];
        assert_eq!(rx.len(), expected.len());
        match rng.random_range(0..10) {
            0 if count > 1 => {
                readers.swap_remove(index);
            }
            1 if count < 12 => {
                let next = (rx.resubscribe(), expected.resubscribe());
                readers.push(next);
            }
            2..=5 => assert_eq!(rx.try_recv().map(|e| e.sequence), expected.try_recv()),
            _ => {
                scoped.send(event(sequence));
                reference.send(sequence).unwrap();
            }
        }
    }
    drop(scoped);
    drop(reference);
    for (mut rx, mut expected) in readers {
        loop {
            let actual = rx.try_recv().map(|e| e.sequence);
            assert_eq!(actual, expected.try_recv());
            if matches!(actual, Err(TryRecvError::Closed)) {
                break;
            }
        }
    }
}

#[tokio::test]
async fn cancellation_and_sender_close_preserve_unread_events() {
    let sender = Sender::new(2);
    let mut rx = sender.subscribe();
    assert!(futures::poll!(Box::pin(rx.recv())).is_pending());
    sender.send(event(1));
    sender.send(event(2));
    sender.send(event(3));
    drop(sender);
    assert_eq!(rx.recv().await.unwrap_err(), RecvError::Lagged(1));
    assert_eq!(rx.recv().await.unwrap().sequence, 2);
    assert_eq!(rx.recv().await.unwrap().sequence, 3);
    assert_eq!(rx.recv().await.unwrap_err(), RecvError::Closed);
}
