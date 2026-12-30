use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kraai_runtime::RuntimeEvent;
use napi::Env;
use napi::bindgen_prelude::{AsyncBlock, AsyncBlockBuilder, External};
use napi_derive::napi;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Mutex, broadcast};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

#[derive(Serialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export_to = "types.d.ts")]
pub(crate) enum EventRead {
    Event { value: RuntimeEvent },
    Lagged { skipped: u64 },
    Closed,
}

pub struct EventSubscription {
    state: Arc<SubscriptionState>,
}

struct PendingRead(Arc<SubscriptionState>);

struct SubscriptionState {
    receiver: Mutex<Option<kraai_runtime::RuntimeEventReceiver>>,
    reading: AtomicBool,
    closed: CancellationToken,
}

impl EventSubscription {
    pub(crate) fn new(
        receiver: kraai_runtime::RuntimeEventReceiver,
        closed: CancellationToken,
    ) -> Self {
        Self {
            state: Arc::new(SubscriptionState {
                receiver: Mutex::new(Some(receiver)),
                reading: AtomicBool::new(false),
                closed,
            }),
        }
    }

    fn begin_read(&self) -> napi::Result<PendingRead> {
        self.state
            .reading
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_reading| {
                napi::Error::from_reason(
                    "only one pending next() is allowed: operation would block",
                )
            })?;
        Ok(PendingRead(Arc::clone(&self.state)))
    }
}

impl Drop for PendingRead {
    fn drop(&mut self) {
        if self.0.closed.is_cancelled() {
            self.0.release_receiver();
        }
        self.0.reading.store(false, Ordering::Release);
    }
}

impl SubscriptionState {
    async fn read(&self) -> EventRead {
        let mut receiver = self.receiver.lock().await;
        let Some(events) = receiver.as_mut() else {
            return EventRead::Closed;
        };
        let event = tokio::select! {
            biased;
            () = self.closed.cancelled() => EventRead::Closed,
            event = events.recv() => match event {
                Ok(value) => EventRead::Event { value },
                Err(broadcast::error::RecvError::Lagged(skipped)) => EventRead::Lagged { skipped },
                Err(broadcast::error::RecvError::Closed) => EventRead::Closed,
            },
        };
        if matches!(event, EventRead::Closed) {
            drop(receiver.take());
        }
        drop(receiver);
        event
    }

    fn release_receiver(&self) {
        if let Ok(mut receiver) = self.receiver.try_lock() {
            drop(receiver.take());
        }
    }
}

impl EventSubscription {
    pub fn next(&self, env: Env) -> napi::Result<AsyncBlock<Value>> {
        let pending = self.begin_read();
        AsyncBlockBuilder::build_with_map(
            &env,
            async move {
                let pending = pending?;
                let result = crate::wire::value(pending.0.read().await);
                Ok((pending, result))
            },
            |_env, (_pending, result)| result,
        )
    }

    pub fn close(&self) {
        self.state.closed.cancel();
        self.state.release_receiver();
    }
}

#[napi(skip_typescript)]
pub fn next_event(
    subscription: &External<EventSubscription>,
    env: Env,
) -> napi::Result<AsyncBlock<Value>> {
    subscription.next(env)
}

#[napi(skip_typescript)]
pub fn close_subscription(subscription: &External<EventSubscription>) {
    subscription.close();
}

#[cfg(test)]
mod tests;
