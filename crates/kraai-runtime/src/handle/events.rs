use std::collections::{BTreeMap, hash_map::Entry};
use std::sync::{Arc, Mutex, PoisonError};

use futures::{FutureExt, future::BoxFuture, stream::FuturesUnordered};
use kraai_types::SessionId;
use tokio::sync::{broadcast, watch};

use crate::shared::{
    SubscriptionUpdate,
    events::{Routes, Sink},
};
use crate::{Event, RuntimeEvent};

mod scoped;

pub struct RuntimeEventReceiver(Receiver, Option<SessionSubscription>);

enum Receiver {
    Global(broadcast::Receiver<Arc<RuntimeEvent>>),
    Session(scoped::Receiver),
}

#[derive(Clone)]
struct SessionSubscription {
    events: std::sync::Weak<Mutex<EventState>>,
    session: SessionId,
}

impl Drop for SessionSubscription {
    fn drop(&mut self) {
        let Some(events) = self.events.upgrade() else {
            return;
        };
        let mut state = events.lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .sessions
            .get(&self.session)
            .is_some_and(|tx| tx.receiver_count() == 0)
        {
            state.sessions.remove(&self.session);
            state.session_changed(&self.session, false);
        }
        drop(state);
    }
}

impl From<broadcast::Receiver<Arc<RuntimeEvent>>> for RuntimeEventReceiver {
    fn from(receiver: broadcast::Receiver<Arc<RuntimeEvent>>) -> Self {
        Self(Receiver::Global(receiver), None)
    }
}

impl RuntimeEventReceiver {
    pub async fn recv(&mut self) -> Result<RuntimeEvent, broadcast::error::RecvError> {
        match &mut self.0 {
            Receiver::Global(rx) => rx.recv().await,
            Receiver::Session(rx) => tokio::task::coop::cooperative(rx.recv()).await,
        }
        .map(Arc::unwrap_or_clone)
    }

    pub fn try_recv(&mut self) -> Result<RuntimeEvent, broadcast::error::TryRecvError> {
        self.try_recv_shared().map(Arc::unwrap_or_clone)
    }

    fn try_recv_shared(&mut self) -> Result<Arc<RuntimeEvent>, broadcast::error::TryRecvError> {
        match &mut self.0 {
            Receiver::Global(rx) => rx.try_recv(),
            Receiver::Session(rx) => rx.try_recv(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn len(&self) -> usize {
        match &self.0 {
            Receiver::Global(rx) => rx.len(),
            Receiver::Session(rx) => rx.len(),
        }
    }

    pub fn resubscribe(&self) -> Self {
        let receiver = match &self.0 {
            Receiver::Global(rx) => Receiver::Global(rx.resubscribe()),
            Receiver::Session(rx) => Receiver::Session(rx.resubscribe()),
        };
        Self(receiver, self.1.clone())
    }
}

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

mod control;
use control::Controller;
pub(crate) use control::Reservation;

type ReceiverDrops = FuturesUnordered<BoxFuture<'static, ()>>;

struct EventState {
    routes: Routes,
    interest_changed: Option<watch::Sender<()>>,
    session_changes: BTreeMap<SessionId, bool>,
    tx: Option<broadcast::Sender<Arc<RuntimeEvent>>>,
    config_updates: broadcast::Sender<()>,
    timer_updates: Option<broadcast::Sender<SessionId>>,
    sessions: std::collections::HashMap<SessionId, scoped::Sender>,
    capacity: usize,
    sequence: u64,
    timers: std::collections::HashMap<SessionId, crate::TurnTimer>,
    outcomes: std::collections::HashMap<SessionId, crate::TurnOutcome>,
    retries: std::collections::HashMap<SessionId, std::time::Instant>,
    controllers: BTreeMap<SessionId, Controller>,
}

impl EventState {
    fn apply_timer_update(
        &mut self,
        session_id: &SessionId,
        update: fn(&mut crate::TurnTimer, std::time::Instant),
    ) -> (crate::TurnTimer, bool) {
        let stored = self.timers.get_mut(session_id);
        let previous = stored.as_deref().copied().unwrap_or_default();
        let mut timer = previous;
        update(&mut timer, std::time::Instant::now());
        if timer == previous {
            return (timer, false);
        }
        if let Some(stored) = stored {
            *stored = timer;
        } else {
            self.timers.insert(session_id.clone(), timer);
        }
        (timer, true)
    }

    fn session_changed(&mut self, session: &SessionId, subscribed: bool) {
        let Some(changed) = &self.interest_changed else {
            return;
        };
        if self.session_changes.remove(session).is_some() {
            return;
        }
        self.session_changes.insert(session.clone(), subscribed);
        if self.session_changes.len() == 1 {
            changed.send_replace(());
        }
    }
}

impl RuntimeEventSender {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(EventState {
                routes: Routes::default(),
                interest_changed: None,
                session_changes: BTreeMap::new(),
                tx: None,
                config_updates: broadcast::channel(1).0,
                timer_updates: None,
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
            | Event::ContextCompactionChanged { .. }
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
            && let (timer, true) = state.apply_timer_update(session_id, update)
        {
            let timing = Event::TurnTimingChanged {
                session_id: session_id.clone(),
                timer,
            };
            Self::publish(&mut state, timing);
        }
        Self::publish(&mut state, event);
        drop(state);
    }

    fn publish(state: &mut EventState, event: Event) {
        state.sequence += 1;
        let event = Arc::new(RuntimeEvent {
            sequence: state.sequence,
            event,
        });
        if state.routes.is_empty() {
            Self::deliver(state, event);
            return;
        }
        if let Event::ScriptApprovalRequested { session_id, .. } = &event.event {
            if let Some(owner) = state.controllers.get(session_id) {
                state.routes.approval(owner.connection, &event);
            }
        } else {
            Self::publish_to_clients(state, &event, None);
        }
        if state.tx.is_some()
            || !state.sessions.is_empty()
            || matches!(
                event.event,
                Event::TurnTimingChanged { .. } | Event::ConfigLoaded | Event::ModelsUpdated
            )
        {
            Self::deliver(state, event);
        }
    }

    fn publish_to_clients(state: &EventState, event: &Arc<RuntimeEvent>, except: Option<u64>) {
        state.routes.publish(event, except, |id, session| {
            state
                .controllers
                .get(session)
                .is_some_and(|owner| owner.connection == id)
        });
    }

    pub(crate) fn notify_observers(&self, session_id: SessionId, origin: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.sequence += 1;
        let event = Arc::new(RuntimeEvent {
            sequence: state.sequence,
            event: Event::HistoryUpdated { session_id },
        });
        Self::publish_to_clients(&state, &event, Some(origin));
        drop(state);
    }

    pub(crate) fn forward(&self, event: Arc<RuntimeEvent>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.sequence = event.sequence;
        if matches!(event.event, Event::ServiceError { .. }) {
            if let Some(global) = &state.tx {
                let _ = global.send(event);
            }
        } else {
            Self::deliver(&state, event);
        }
        drop(state);
    }

    #[expect(
        clippy::iter_over_hash_type,
        reason = "service failures reach independent subscribers"
    )]
    fn deliver(state: &EventState, event: Arc<RuntimeEvent>) {
        if matches!(event.event, Event::ConfigLoaded | Event::ModelsUpdated) {
            let _ = state.config_updates.send(());
        }
        let global = state.tx.as_ref().filter(|tx| tx.receiver_count() != 0);
        if let Event::TurnTimingChanged { session_id, .. } = &event.event
            && let Some(updates) = &state.timer_updates
        {
            let _ = updates.send(session_id.clone());
        }
        if let Some(session_id) = event.event.session_id() {
            if let Some(sender) = state.sessions.get(session_id) {
                if global.is_none() {
                    sender.send(event);
                    return;
                }
                if sender.receiver_count() > 0 {
                    sender.send(event.clone());
                }
            }
        } else if matches!(event.event, Event::ServiceError { .. }) {
            for sender in state.sessions.values() {
                sender.send(event.clone());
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
            | Event::ContextCompactionChanged { .. }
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
        let (timer, _) = state.apply_timer_update(session_id, update);
        let event = Event::TurnTimingChanged {
            session_id: session_id.clone(),
            timer,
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
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let capacity = state.capacity;
        state
            .timer_updates
            .get_or_insert_with(|| broadcast::channel(capacity).0)
            .subscribe()
    }

    pub(crate) fn register(&self, id: u64, update: SubscriptionUpdate, sink: &Arc<Sink>) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .routes
            .register(id, update, sink);
    }

    pub(crate) fn watch_interest(&self) -> watch::Receiver<()> {
        let (changed, receiver) = watch::channel(());
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.interest_changed = Some(changed);
        state.session_changes = state.sessions.keys().map(|id| (id.clone(), true)).collect();
        drop(state);
        receiver
    }

    pub(crate) fn unwatch_interest(&self, changed: &watch::Receiver<()>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if changed.has_changed().is_ok() {
            state.interest_changed = None;
            state.session_changes.clear();
        }
        drop(state);
    }

    pub(crate) fn take_interest(
        &self,
        changed: &mut watch::Receiver<()>,
    ) -> (SubscriptionUpdate, ReceiverDrops) {
        fn watch<T: Send + 'static>(sender: &broadcast::Sender<T>, drops: &ReceiverDrops) -> bool {
            if sender.receiver_count() == 0 {
                return false;
            }
            let sender = sender.clone();
            drops.push(async move { sender.closed().await }.boxed());
            true
        }

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        changed.mark_unchanged();
        let drops = FuturesUnordered::new();
        let update = SubscriptionUpdate {
            global: state.tx.as_ref().is_some_and(|tx| watch(tx, &drops)),
            config: watch(&state.config_updates, &drops),
            session_changes: std::mem::take(&mut state.session_changes),
        };
        drop(state);
        (update, drops)
    }

    pub(crate) fn subscribe_config(&self) -> broadcast::Receiver<()> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(changed) = &state.interest_changed {
            changed.send_replace(());
        }
        state.config_updates.subscribe()
    }

    pub(crate) fn subscribe(&self) -> RuntimeEventReceiver {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(changed) = &state.interest_changed {
            changed.send_replace(());
        }
        let capacity = state.capacity;
        state
            .tx
            .get_or_insert_with(|| broadcast::channel(capacity).0)
            .subscribe()
            .into()
    }

    pub(crate) fn has_session_subscribers(&self, session_id: &SessionId) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.routes.watches(session_id)
            || state
                .sessions
                .get(session_id)
                .is_some_and(|sender| sender.receiver_count() > 0)
    }

    pub(crate) fn subscribe_session(&self, session_id: &SessionId) -> RuntimeEventReceiver {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let capacity = state.capacity;
        let receiver = match state.sessions.entry(session_id.clone()) {
            Entry::Occupied(entry) => entry.get().subscribe(),
            Entry::Vacant(entry) => {
                let receiver = entry.insert(scoped::Sender::new(capacity)).subscribe();
                state.session_changed(session_id, true);
                receiver
            }
        };
        drop(state);
        RuntimeEventReceiver(
            Receiver::Session(receiver),
            Some(SessionSubscription {
                events: Arc::downgrade(&self.state),
                session: session_id.clone(),
            }),
        )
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
