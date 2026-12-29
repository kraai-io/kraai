use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use kraai_types::SessionId;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{Interest, Outgoing};
use crate::{Event, RuntimeEvent};

pub(crate) struct Sink {
    pub(super) open_sessions_only: bool,
    pub(super) output: mpsc::Sender<Outgoing>,
    pub(super) closed: CancellationToken,
}

impl Sink {
    fn send(&self, event: &Arc<RuntimeEvent>) {
        if let Ok(permit) = self.output.try_reserve() {
            permit.send(Outgoing::Event(Arc::clone(event)));
        } else {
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
