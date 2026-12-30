use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kraai_types::SessionId;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{Outgoing, SubscriptionUpdate};
use crate::{Event, RuntimeEvent};

const QUEUE_BUDGET: usize = 32 * 1024 * 1024;
const FRAME_COST: usize = QUEUE_BUDGET / 1024;

pub(super) struct Queued {
    pub(super) message: Outgoing,
    pub(super) credit: Credit,
}

pub(super) struct Credit {
    available: Arc<AtomicUsize>,
    cost: usize,
}

impl Drop for Credit {
    fn drop(&mut self) {
        self.available.fetch_add(self.cost, Ordering::Relaxed);
    }
}

mod cost;
use cost::queue_cost;

pub(crate) struct Sink {
    pub(super) open_sessions_only: bool,
    output: mpsc::Sender<Queued>,
    credit: Arc<AtomicUsize>,
    large_slot: Arc<AtomicUsize>,
    pub(super) closed: CancellationToken,
}

impl Sink {
    pub(super) fn channel(open_sessions_only: bool) -> (Arc<Self>, mpsc::Receiver<Queued>) {
        let (output, messages) = mpsc::channel(32 * 1024);
        let sink = Self {
            open_sessions_only,
            output,
            credit: Arc::new(AtomicUsize::new(QUEUE_BUDGET)),
            large_slot: Arc::new(AtomicUsize::new(1)),
            closed: CancellationToken::new(),
        };
        (Arc::new(sink), messages)
    }

    pub(super) fn enqueue(&self, message: Outgoing) -> bool {
        let cost = queue_cost(&message);
        self.enqueue_with_cost(message, cost)
    }

    fn enqueue_with_cost(&self, message: Outgoing, cost: usize) -> bool {
        if cost > super::MAX_FRAME {
            return false;
        }
        let (available, cost) = if cost > QUEUE_BUDGET / 2 {
            (&self.large_slot, 1)
        } else {
            (&self.credit, cost)
        };
        if available
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |remaining| {
                remaining.checked_sub(cost)
            })
            .is_err()
        {
            return false;
        }
        let credit = Credit {
            available: available.clone(),
            cost,
        };
        self.output.try_send(Queued { message, credit }).is_ok()
    }

    fn send(&self, event: &Arc<RuntimeEvent>) {
        self.send_with_cost(event, cost::event_cost(event));
    }

    fn send_with_cost(&self, event: &Arc<RuntimeEvent>, cost: usize) {
        if !self.enqueue_with_cost(Outgoing::Event(Arc::clone(event)), cost) {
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
    sessions: BTreeMap<u64, BTreeSet<SessionId>>,
}

impl Routes {
    pub(crate) fn is_empty(&self) -> bool {
        self.global.is_empty() && self.config.is_empty() && self.scoped.is_empty()
    }

    pub(crate) fn remove(&mut self, id: u64) {
        self.opened.remove(&id);
        self.global.remove(&id);
        self.config.remove(&id);
        if let Some(sessions) = self.sessions.remove(&id) {
            for session in sessions {
                Self::remove_scope(&mut self.scoped, id, &session);
            }
        }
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

    fn remove_scope(scoped: &mut BTreeMap<SessionId, Targets>, id: u64, session: &SessionId) {
        if let Some(targets) = scoped.get_mut(session) {
            targets.remove(&id);
            if targets.is_empty() {
                scoped.remove(session);
            }
        }
    }

    pub(crate) fn register(&mut self, id: u64, update: SubscriptionUpdate, sink: &Arc<Sink>) {
        if sink.open_sessions_only {
            self.opened.entry(id).or_default();
        }
        if update.global {
            self.global.insert(id, sink.clone());
        } else {
            self.global.remove(&id);
        }
        if update.config && !update.global {
            self.config.insert(id, sink.clone());
        } else {
            self.config.remove(&id);
        }
        let sessions = self.sessions.entry(id).or_default();
        for (session, subscribed) in update.session_changes {
            if subscribed {
                sessions.insert(session.clone());
                self.scoped
                    .entry(session)
                    .or_default()
                    .insert(id, sink.clone());
            } else {
                sessions.remove(&session);
                Self::remove_scope(&mut self.scoped, id, &session);
            }
        }
    }

    pub(crate) fn watches(&self, session: &SessionId) -> bool {
        self.scoped
            .get(session)
            .is_some_and(|targets| targets.keys().any(|id| !self.global.contains_key(id)))
    }

    pub(crate) fn approval(&self, owner: u64, event: &Arc<RuntimeEvent>) {
        let target = self.global.get(&owner).or_else(|| {
            let session = event.event.session_id()?;
            self.scoped.get(session)?.get(&owner)
        });
        if let Some(sink) = target {
            sink.send(event);
        }
    }

    pub(crate) fn publish(
        &self,
        event: &Arc<RuntimeEvent>,
        except: Option<u64>,
        is_owner: impl Fn(u64, &SessionId) -> bool,
    ) {
        if self.is_empty() {
            return;
        }
        let cost = std::cell::LazyCell::new(|| cost::event_cost(event));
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
                    .sessions
                    .get(id)
                    .is_some_and(|sessions| sessions.contains(session))
            {
                continue;
            }
            sink.send_with_cost(event, *cost);
        }
        let targets = if matches!(event.event, Event::ConfigLoaded | Event::ModelsUpdated) {
            Some(&self.config)
        } else {
            event.event.session_id().and_then(|id| self.scoped.get(id))
        };
        if let Some(targets) = targets {
            for (id, sink) in targets {
                if Some(*id) != except && !self.global.contains_key(id) {
                    sink.send_with_cost(event, *cost);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
