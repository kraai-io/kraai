use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use kraai_types::SessionId;
use tokio::sync::broadcast;

use crate::shared::{
    Interest,
    events::{Routes, Sink},
};
use crate::{Event, RuntimeEvent};

pub(crate) struct TurnSnapshot {
    pub(crate) sequence: u64,
    pub(crate) timer: crate::TurnTimer,
    pub(crate) outcome: Option<crate::TurnOutcome>,
    pub(crate) retry_until: Option<std::time::Instant>,
}

#[derive(Clone)]
pub(crate) struct RuntimeEventSender {
    state: Arc<Mutex<EventState>>,
}

struct Controller {
    connection: u64,
    environment: Arc<BTreeMap<String, String>>,
}

struct EventState {
    routes: Routes,
    interest_changed: Option<Arc<tokio::sync::Notify>>,
    tx: Option<broadcast::Sender<RuntimeEvent>>,
    config_updates: broadcast::Sender<()>,
    timer_updates: broadcast::Sender<SessionId>,
    sessions: std::collections::HashMap<SessionId, broadcast::Sender<RuntimeEvent>>,
    capacity: usize,
    sequence: u64,
    timers: std::collections::HashMap<SessionId, crate::TurnTimer>,
    outcomes: std::collections::HashMap<SessionId, crate::TurnOutcome>,
    retries: std::collections::HashMap<SessionId, std::time::Instant>,
    controllers: BTreeMap<SessionId, Controller>,
}

impl RuntimeEventSender {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(EventState {
                routes: Routes::default(),
                interest_changed: None,
                tx: None,
                config_updates: broadcast::channel(1).0,
                timer_updates: broadcast::channel(capacity).0,
                sessions: Default::default(),
                capacity,
                sequence: 0,
                timers: Default::default(),
                outcomes: Default::default(),
                retries: Default::default(),
                controllers: BTreeMap::new(),
            })),
        }
    }

    pub(crate) fn send(&self, event: Event) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Self::record_outcome(&mut state, &event);
        Self::record_retry(&mut state, &event);
        let update: Option<fn(&mut crate::TurnTimer, std::time::Instant)> = match &event {
            Event::StreamStart { .. } => Some(crate::TurnTimer::resume),
            Event::ScriptApprovalRequested { .. } => Some(crate::TurnTimer::pause),
            Event::TurnCompleted { .. }
            | Event::ScriptPrepared { .. }
            | Event::ScriptStarted { .. }
            | Event::ScriptOutputTail { .. }
            | Event::RequestUsageUpdated { .. }
            | Event::TurnTimingChanged { .. }
            | Event::ConfigLoaded
            | Event::ModelsUpdated
            | Event::ServiceError { .. }
            | Event::SessionError { .. }
            | Event::ItemStarted { .. }
            | Event::ItemDelta { .. }
            | Event::ReasoningDelta { .. }
            | Event::StreamComplete { .. }
            | Event::StreamError { .. }
            | Event::StreamCancelled { .. }
            | Event::ProviderRetryScheduled { .. }
            | Event::StreamRestarted { .. }
            | Event::ScriptResultReady { .. }
            | Event::ContextStateChanged { .. }
            | Event::ContinuationFailed { .. }
            | Event::SessionStateChanged { .. }
            | Event::MessageUpserted { .. }
            | Event::MessagesRemoved { .. }
            | Event::HistoryUpdated { .. }
            | Event::ProviderAuthUpdated { .. }
            | Event::McpAuthUpdated { .. } => None,
        };
        if let Some(update) = update
            && let Some(session_id) = event.session_id()
        {
            let now = std::time::Instant::now();
            let timer = state.timers.entry(session_id.clone()).or_default();
            let previous = *timer;
            update(timer, now);
            if *timer != previous {
                let timing = Event::TurnTimingChanged {
                    session_id: session_id.clone(),
                    timer: *timer,
                };
                Self::publish(&mut state, timing);
            }
        }
        Self::publish(&mut state, event);
        drop(state);
    }

    fn publish(state: &mut EventState, event: Event) {
        state.sequence += 1;
        let event = RuntimeEvent {
            sequence: state.sequence,
            event,
        };
        if let Event::ScriptApprovalRequested { session_id, .. } = &event.event {
            if let Some(owner) = state.controllers.get(session_id) {
                state.routes.approval(owner.connection, &event);
            }
        } else {
            state.routes.publish(&event);
        }
        Self::deliver(state, event);
    }

    pub(crate) fn forward(&self, event: RuntimeEvent) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.sequence = event.sequence;
        Self::deliver(&state, event);
        drop(state);
    }

    #[expect(
        clippy::iter_over_hash_type,
        reason = "service failures reach independent subscribers"
    )]
    fn deliver(state: &EventState, event: RuntimeEvent) {
        if matches!(event.event, Event::ConfigLoaded | Event::ModelsUpdated) {
            let _ = state.config_updates.send(());
        }
        let global = state.tx.as_ref().filter(|tx| tx.receiver_count() != 0);
        if let Event::TurnTimingChanged { session_id, .. } = &event.event {
            let _ = state.timer_updates.send(session_id.clone());
        }
        if let Some(session_id) = event.event.session_id() {
            if let Some(sender) = state.sessions.get(session_id) {
                if global.is_none() {
                    let _ = sender.send(event);
                    return;
                }
                if sender.receiver_count() > 0 {
                    let _ = sender.send(event.clone());
                }
            }
        } else if matches!(event.event, Event::ServiceError { .. }) {
            for sender in state.sessions.values() {
                let _ = sender.send(event.clone());
            }
        }
        if let Some(tx) = global {
            let _ = tx.send(event);
        }
    }

    fn record_outcome(state: &mut EventState, event: &Event) {
        let Some(session_id) = event.session_id() else {
            return;
        };
        let outcome = match event {
            Event::StreamStart { .. } => {
                state.outcomes.remove(session_id);
                return;
            }
            Event::TurnCompleted { .. } => crate::TurnOutcome::Completed,
            Event::StreamCancelled { .. } => crate::TurnOutcome::Cancelled,
            Event::StreamError { error, .. } | Event::ContinuationFailed { error, .. } => {
                crate::TurnOutcome::Failed {
                    error: crate::RuntimeError::internal(error),
                }
            }
            Event::SessionError { error, .. } => crate::TurnOutcome::Failed {
                error: error.clone(),
            },
            Event::ScriptPrepared { .. }
            | Event::ScriptStarted { .. }
            | Event::ScriptOutputTail { .. }
            | Event::RequestUsageUpdated { .. }
            | Event::TurnTimingChanged { .. }
            | Event::ConfigLoaded
            | Event::ModelsUpdated
            | Event::ServiceError { .. }
            | Event::ItemStarted { .. }
            | Event::ItemDelta { .. }
            | Event::ReasoningDelta { .. }
            | Event::StreamComplete { .. }
            | Event::ProviderRetryScheduled { .. }
            | Event::StreamRestarted { .. }
            | Event::ScriptApprovalRequested { .. }
            | Event::ScriptResultReady { .. }
            | Event::ContextStateChanged { .. }
            | Event::SessionStateChanged { .. }
            | Event::MessageUpserted { .. }
            | Event::MessagesRemoved { .. }
            | Event::HistoryUpdated { .. }
            | Event::ProviderAuthUpdated { .. }
            | Event::McpAuthUpdated { .. } => return,
        };
        state.outcomes.insert(session_id.clone(), outcome);
    }

    fn record_retry(state: &mut EventState, event: &Event) {
        let Some(session_id) = event.session_id() else {
            return;
        };
        if let Event::ProviderRetryScheduled { delay_seconds, .. } = event {
            match std::time::Instant::now()
                .checked_add(std::time::Duration::from_secs(*delay_seconds))
            {
                Some(until) => state.retries.insert(session_id.clone(), until),
                None => state.retries.remove(session_id),
            };
        } else if matches!(
            event,
            Event::StreamStart { .. }
                | Event::StreamComplete { .. }
                | Event::StreamError { .. }
                | Event::StreamCancelled { .. }
                | Event::ContinuationFailed { .. }
                | Event::TurnCompleted { .. }
        ) {
            state.retries.remove(session_id);
        }
    }

    pub(crate) fn authorize(
        &self,
        session: &SessionId,
        connection: u64,
        exclusive: bool,
        claim: Option<Arc<BTreeMap<String, String>>>,
    ) -> crate::RuntimeResult<bool> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(owner) = state.controllers.get(session) {
            if owner.connection == connection {
                return Ok(true);
            }
            if exclusive {
                return Err(crate::RuntimeError::conflict(
                    "Session is controlled by another frontend",
                ));
            }
            return Ok(false);
        }
        let Some(environment) = claim else {
            return Ok(false);
        };
        state.controllers.insert(
            session.clone(),
            Controller {
                connection,
                environment,
            },
        );
        drop(state);
        Ok(true)
    }

    pub(crate) fn controlled_sessions(&self, connection: u64) -> Vec<SessionId> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .controllers
            .iter()
            .filter(|(_, owner)| owner.connection == connection)
            .map(|(session, _)| session.clone())
            .collect()
    }

    pub(crate) fn release_control(&self, session: &SessionId, connection: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .controllers
            .get(session)
            .is_some_and(|owner| owner.connection == connection)
        {
            state.controllers.remove(session);
        }
        drop(state);
    }

    pub(crate) fn client_environment(
        &self,
        session: &SessionId,
    ) -> Option<Arc<BTreeMap<String, String>>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .controllers
            .get(session)
            .map(|owner| owner.environment.clone())
    }

    pub(crate) fn clear_outcome(&self, session_id: &SessionId) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .outcomes
            .remove(session_id);
    }

    pub(crate) fn forget_session(&self, session_id: &SessionId) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.timers.remove(session_id);
        state.outcomes.remove(session_id);
        state.retries.remove(session_id);
        state.controllers.remove(session_id);
    }

    pub(crate) fn finish_turn(&self, session_id: &SessionId) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retries
            .remove(session_id);
        self.update_timer(session_id, crate::TurnTimer::finish);
    }

    pub(crate) fn resume_timer(&self, session_id: &SessionId) {
        self.update_timer(session_id, crate::TurnTimer::resume);
    }

    fn update_timer(
        &self,
        session_id: &SessionId,
        update: fn(&mut crate::TurnTimer, std::time::Instant),
    ) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let timer = state.timers.entry(session_id.clone()).or_default();
        let now = std::time::Instant::now();
        update(timer, now);
        let event = Event::TurnTimingChanged {
            session_id: session_id.clone(),
            timer: *timer,
        };
        Self::publish(&mut state, event);
        drop(state);
    }

    pub(crate) fn turn_snapshot(&self, session_id: &SessionId) -> TurnSnapshot {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        TurnSnapshot {
            sequence: state.sequence,
            timer: state.timers.get(session_id).copied().unwrap_or_default(),
            outcome: state.outcomes.get(session_id).cloned(),
            retry_until: state.retries.get(session_id).copied(),
        }
    }

    pub(crate) fn subscribe_timers(&self) -> broadcast::Receiver<SessionId> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .timer_updates
            .subscribe()
    }

    pub(crate) fn register(&self, id: u64, interest: Interest, sink: Arc<Sink>) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .routes
            .register(id, interest, sink);
    }

    pub(crate) fn unregister(&self, id: u64) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .routes
            .remove(id);
    }

    pub(crate) fn watch_interest(&self) -> Arc<tokio::sync::Notify> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .interest_changed
            .get_or_insert_with(Arc::default)
            .clone()
    }

    pub(crate) fn interest(&self) -> Interest {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        Interest {
            global: state.tx.as_ref().is_some_and(|tx| tx.receiver_count() != 0),
            config: state.config_updates.receiver_count() != 0,
            sessions: state
                .sessions
                .iter()
                .filter(|(_, sender)| sender.receiver_count() > 0)
                .map(|(id, _)| id.clone())
                .collect(),
        }
    }

    pub(crate) fn subscribe_config(&self) -> broadcast::Receiver<()> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(changed) = &state.interest_changed {
            changed.notify_one();
        }
        state.config_updates.subscribe()
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(changed) = &state.interest_changed {
            changed.notify_one();
        }
        let capacity = state.capacity;
        state
            .tx
            .get_or_insert_with(|| broadcast::channel(capacity).0)
            .subscribe()
    }

    pub(crate) fn has_session_subscribers(&self, session_id: &SessionId) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.routes.watches(session_id)
            || state
                .sessions
                .get(session_id)
                .is_some_and(|sender| sender.receiver_count() > 0)
    }

    pub(crate) fn subscribe_session(
        &self,
        session_id: &SessionId,
    ) -> broadcast::Receiver<RuntimeEvent> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(changed) = &state.interest_changed {
            changed.notify_one();
        }
        state
            .sessions
            .retain(|_, sender| sender.receiver_count() > 0);
        let capacity = state.capacity;
        state
            .sessions
            .entry(session_id.clone())
            .or_insert_with(|| broadcast::channel(capacity).0)
            .subscribe()
    }

    #[cfg(test)]
    pub(crate) fn latest_sequence(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .sequence
    }
}

#[cfg(test)]
mod tests;
