use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::watch;

use crate::RuntimeEvent;

pub(super) struct Sender(watch::Sender<Mutex<Buffer>>);

pub(super) struct Receiver {
    changes: watch::Receiver<Mutex<Buffer>>,
    cursor: usize,
}

struct Buffer {
    capacity: usize,
    readers: usize,
    tail: usize,
    events: VecDeque<(Arc<RuntimeEvent>, usize)>,
}

impl Sender {
    pub(super) fn new(capacity: usize) -> Self {
        Self(
            watch::channel(Mutex::new(Buffer {
                capacity: capacity.next_power_of_two(),
                readers: 0,
                tail: 0,
                events: VecDeque::new(),
            }))
            .0,
        )
    }

    pub(super) fn subscribe(&self) -> Receiver {
        Receiver::new(self.0.subscribe())
    }

    pub(super) fn receiver_count(&self) -> usize {
        self.0.receiver_count()
    }

    pub(super) fn send(&self, event: Arc<RuntimeEvent>) {
        self.0.send_modify(|buffer| {
            let buffer = buffer.get_mut().unwrap_or_else(PoisonError::into_inner);
            if buffer.readers == 0 {
                return;
            }
            if buffer.events.len() == buffer.capacity {
                buffer.events.pop_front();
            }
            buffer.events.push_back((event, buffer.readers));
            buffer.tail = buffer.tail.wrapping_add(1);
        });
    }
}

impl Buffer {
    fn take(&mut self, cursor: &mut usize) -> Result<Arc<RuntimeEvent>, TryRecvError> {
        let pending = self.tail.wrapping_sub(*cursor);
        if pending == 0 {
            return Err(TryRecvError::Empty);
        }
        let Some(index) = self.events.len().checked_sub(pending) else {
            let skipped = pending - self.events.len();
            *cursor = cursor.wrapping_add(skipped);
            return Err(TryRecvError::Lagged(skipped as u64));
        };
        let (event, remaining) = self.events.get_mut(index).ok_or(TryRecvError::Empty)?;
        *cursor = cursor.wrapping_add(1);
        *remaining -= 1;
        if *remaining == 0 {
            // A subscriber sees every event after it joins, so the last reader is always at the front.
            debug_assert_eq!(index, 0);
            self.events
                .pop_front()
                .map(|(event, _)| event)
                .ok_or(TryRecvError::Empty)
        } else {
            Ok(event.clone())
        }
    }
}

impl Receiver {
    fn new(changes: watch::Receiver<Mutex<Buffer>>) -> Self {
        let cursor = {
            let state = changes.borrow();
            let mut buffer = state.lock().unwrap_or_else(PoisonError::into_inner);
            buffer.readers += 1;
            buffer.tail
        };
        Self { changes, cursor }
    }

    pub(super) fn resubscribe(&self) -> Self {
        Self::new(self.changes.clone())
    }

    pub(super) fn len(&self) -> usize {
        let state = self.changes.borrow();
        let buffer = state.lock().unwrap_or_else(PoisonError::into_inner);
        buffer.tail.wrapping_sub(self.cursor)
    }

    pub(super) fn try_recv(&mut self) -> Result<Arc<RuntimeEvent>, TryRecvError> {
        let closed = self.changes.has_changed().is_err();
        let state = self.changes.borrow_and_update();
        let mut buffer = state.lock().unwrap_or_else(PoisonError::into_inner);
        match buffer.take(&mut self.cursor) {
            Err(TryRecvError::Empty) if closed => Err(TryRecvError::Closed),
            result => result,
        }
    }

    pub(super) async fn recv(&mut self) -> Result<Arc<RuntimeEvent>, RecvError> {
        loop {
            match self.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Lagged(count)) => return Err(RecvError::Lagged(count)),
                Err(TryRecvError::Closed) => return Err(RecvError::Closed),
                Err(TryRecvError::Empty) => {
                    self.changes
                        .changed()
                        .await
                        .map_err(|_closed| RecvError::Closed)?;
                }
            }
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let state = self.changes.borrow();
        let mut buffer = state.lock().unwrap_or_else(PoisonError::into_inner);
        buffer.readers -= 1;
        let pending = buffer.tail.wrapping_sub(self.cursor);
        for (_, remaining) in buffer.events.iter_mut().rev().take(pending) {
            *remaining -= 1;
        }
        while buffer
            .events
            .front()
            .is_some_and(|(_, remaining)| *remaining == 0)
        {
            buffer.events.pop_front();
        }
        drop(buffer);
    }
}

#[cfg(test)]
mod tests;
