use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use kraai_types::SessionId;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{Interest, Outgoing};
use crate::{Event, RuntimeEvent};

const QUEUE_BUDGET: usize = 32 * 1024 * 1024;
const FRAME_COST: usize = QUEUE_BUDGET / 1024;

pub(super) struct Queued {
    pub(super) message: Outgoing,
    _credit: Credit,
}

struct Credit {
    available: Arc<AtomicUsize>,
    cost: usize,
}

impl Drop for Credit {
    fn drop(&mut self) {
        self.available.fetch_add(self.cost, Ordering::Relaxed);
    }
}

fn queue_cost(message: &Outgoing) -> usize {
    let Outgoing::Event(event) = message else {
        return FRAME_COST;
    };
    let payload = match &event.event {
        Event::ItemDelta {
            message_id, delta, ..
        }
        | Event::ItemStarted {
            message_id,
            item: kraai_types::AssistantItem::Text { text: delta, .. },
            ..
        } => message_id.capacity() + delta.capacity(),
        Event::ReasoningDelta {
            message_id,
            item_id,
            delta,
            ..
        } => message_id.capacity() + item_id.capacity() + delta.capacity(),
        Event::StreamStart { message_id, .. }
        | Event::StreamComplete { message_id, .. }
        | Event::StreamCancelled { message_id, .. } => message_id.capacity(),
        Event::TurnTimingChanged { .. }
        | Event::TurnCompleted { .. }
        | Event::SessionStateChanged { .. }
        | Event::HistoryUpdated { .. }
        | Event::ConfigLoaded
        | Event::ModelsUpdated => 0,
        Event::ItemStarted { .. }
        | Event::MessageUpserted { .. }
        | Event::RequestUsageUpdated { .. }
        | Event::MessagesRemoved { .. }
        | Event::ContextStateChanged { .. }
        | Event::ScriptStarted { .. }
        | Event::ScriptPrepared { .. }
        | Event::ScriptApprovalRequested { .. }
        | Event::ScriptOutputTail { .. }
        | Event::ScriptResultReady { .. }
        | Event::ProviderRetryScheduled { .. }
        | Event::ProviderAuthUpdated { .. }
        | Event::McpAuthUpdated { .. }
        | Event::ContinuationFailed { .. }
        | Event::StreamRestarted { .. }
        | Event::StreamError { .. }
        | Event::SessionError { .. }
        | Event::ServiceError { .. } => return FRAME_COST,
    };
    let session = event.event.session_id().map_or(0, |id| id.as_str().len());
    (size_of::<Queued>() + size_of::<RuntimeEvent>() + session + payload).min(QUEUE_BUDGET / 2)
}

pub(crate) struct Sink {
    pub(super) open_sessions_only: bool,
    output: mpsc::Sender<Queued>,
    credit: Arc<AtomicUsize>,
    pub(super) closed: CancellationToken,
}

impl Sink {
    pub(super) fn channel(open_sessions_only: bool) -> (Arc<Self>, mpsc::Receiver<Queued>) {
        let (output, messages) = mpsc::channel(32 * 1024);
        let sink = Self {
            open_sessions_only,
            output,
            credit: Arc::new(AtomicUsize::new(QUEUE_BUDGET)),
            closed: CancellationToken::new(),
        };
        (Arc::new(sink), messages)
    }

    pub(super) fn enqueue(&self, message: Outgoing) -> bool {
        let cost = queue_cost(&message);
        if self
            .credit
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |remaining| {
                remaining.checked_sub(cost)
            })
            .is_err()
        {
            return false;
        }
        let credit = Credit {
            available: self.credit.clone(),
            cost,
        };
        self.output
            .try_send(Queued {
                message,
                _credit: credit,
            })
            .is_ok()
    }

    fn send(&self, event: &Arc<RuntimeEvent>) {
        if !self.enqueue(Outgoing::Event(Arc::clone(event))) {
            self.closed.cancel();
        }
    }
}

type Targets = BTreeMap<u64, Arc<Sink>>;

#[derive(Default)]
pub(crate) struct Routes {
    global: Targets,
    opened: BTreeMap<u64, BTreeSet<SessionId>>,
    config: Targets,
    scoped: BTreeMap<SessionId, Targets>,
    clients: BTreeMap<u64, (Interest, Arc<Sink>)>,
}

impl Routes {
    pub(crate) fn is_empty(&self) -> bool {
        self.clients.is_empty()
    }

    pub(crate) fn remove(&mut self, id: u64) {
        self.opened.remove(&id);
        self.unsubscribe(id);
    }

    pub(crate) fn set_open(&mut self, id: u64, session: &SessionId, open: bool) {
        if let Some(opened) = self.opened.get_mut(&id) {
            if open {
                opened.insert(session.clone());
            } else {
                opened.remove(session);
            }
        }
    }

    fn unsubscribe(&mut self, id: u64) {
        if let Some((previous, _)) = self.clients.remove(&id) {
            self.global.remove(&id);
            self.config.remove(&id);
            for session in previous.sessions {
                if let Some(targets) = self.scoped.get_mut(&session) {
                    targets.remove(&id);
                    if targets.is_empty() {
                        self.scoped.remove(&session);
                    }
                }
            }
        }
    }

    pub(crate) fn register(&mut self, id: u64, interest: Interest, sink: Arc<Sink>) {
        self.unsubscribe(id);
        if sink.open_sessions_only {
            self.opened.entry(id).or_default();
        }
        if interest.global {
            self.global.insert(id, sink.clone());
        } else {
            if interest.config {
                self.config.insert(id, sink.clone());
            }
            for session in &interest.sessions {
                self.scoped
                    .entry(session.clone())
                    .or_default()
                    .insert(id, sink.clone());
            }
        }
        self.clients.insert(id, (interest, sink));
    }

    pub(crate) fn watches(&self, session: &SessionId) -> bool {
        self.scoped.contains_key(session)
    }

    pub(crate) fn approval(&self, owner: u64, event: &Arc<RuntimeEvent>) {
        if let Some((interest, sink)) = self.clients.get(&owner)
            && (interest.global
                || event
                    .event
                    .session_id()
                    .is_some_and(|id| interest.sessions.contains(id)))
        {
            sink.send(event);
        }
    }

    pub(crate) fn publish(
        &self,
        event: &Arc<RuntimeEvent>,
        except: Option<u64>,
        is_owner: impl Fn(u64, &SessionId) -> bool,
    ) {
        if self.clients.is_empty() {
            return;
        }
        for (id, sink) in &self.global {
            if Some(*id) == except {
                continue;
            }
            if let Some(opened) = self.opened.get(id)
                && let Some(session) = event.event.session_id()
                && !matches!(
                    event.event,
                    Event::SessionStateChanged { .. }
                        | Event::RequestUsageUpdated { .. }
                        | Event::HistoryUpdated { .. }
                )
                && !opened.contains(session)
                && !is_owner(*id, session)
                && !self
                    .clients
                    .get(id)
                    .is_some_and(|(interest, _)| interest.sessions.contains(session))
            {
                continue;
            }
            sink.send(event);
        }
        let targets = if matches!(event.event, Event::ConfigLoaded | Event::ModelsUpdated) {
            Some(&self.config)
        } else {
            event.event.session_id().and_then(|id| self.scoped.get(id))
        };
        if let Some(targets) = targets {
            for (id, sink) in targets {
                if Some(*id) != except {
                    sink.send(event);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
