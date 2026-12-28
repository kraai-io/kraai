use super::core::RuntimeCore;
use super::observed_sessions::{Interest, Observed};
use crate::{Event, RuntimeEvent};
use kraai_persistence::LEASE_RENEWAL_INTERVAL;
use kraai_types::SessionId;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tokio::task::{JoinHandle, JoinSet};

impl RuntimeCore {
    pub(crate) async fn release_turn(&self, session_id: &SessionId) {
        self.agent_manager.discard_streaming_state(session_id).await;
        let mut timer = self.event_tx.turn_snapshot(session_id).timer;
        timer.finish(std::time::Instant::now());
        let released = match serde_json::to_string(&timer) {
            Ok(timer) => {
                self.session_store
                    .release_turn_with_timer(session_id, timer)
                    .await
            }
            Err(error) => Err(error.into()),
        };
        match released {
            Ok(false) => self.agent_manager.clear_active_turn(session_id),
            Ok(true) => {}
            Err(error) => self.send_session_error(session_id, error),
        }
    }

    pub(crate) async fn finish_turn(&self, session_id: &SessionId) {
        self.agent_manager.clear_active_turn(session_id);
        self.event_tx.finish_turn(session_id);
        self.release_turn(session_id).await;
    }

    pub(crate) fn spawn_turn_timer_persistence(&self) -> JoinHandle<()> {
        let runtime = self.clone();
        let mut events = self.event_tx.subscribe();
        tokio::spawn(async move {
            loop {
                let sessions = match events.recv().await {
                    Ok(RuntimeEvent {
                        event: Event::TurnTimingChanged { session_id, .. },
                        ..
                    }) => vec![session_id],
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        runtime.session_store.owned_sessions()
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                for session_id in sessions {
                    let timer = runtime.event_tx.turn_snapshot(&session_id).timer;
                    let saved = match serde_json::to_string(&timer) {
                        Ok(timer) => {
                            runtime
                                .session_store
                                .save_turn_timer(&session_id, timer)
                                .await
                        }
                        Err(error) => Err(error.into()),
                    };
                    if let Err(error) = saved {
                        tracing::warn!(%session_id, error = %format!("{error:#}"), "Unable to save turn timer");
                    }
                }
            }
        })
    }

    pub(crate) fn spawn_lease_heartbeat(&self) -> JoinHandle<()> {
        let runtime = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(LEASE_RENEWAL_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut cancelling = BTreeSet::new();
            let mut cancellations: JoinSet<(SessionId, color_eyre::Result<bool>)> = JoinSet::new();
            loop {
                tokio::select! {
                    _ = interval.tick() => {},
                    Some(completed) = cancellations.join_next(), if !cancellations.is_empty() => {
                        match completed {
                            Ok((session, result)) => {
                                cancelling.remove(&session);
                                if let Err(error) = result {
                                    runtime.send_session_error(&session, error);
                                }
                            }
                            Err(error) => runtime.send_service_error(error),
                        }
                        continue;
                    }
                }
                let mut sessions = runtime.session_store.owned_turns();
                sessions.retain(|(session, _)| !cancelling.contains(session));
                for (session, expected, error) in runtime.session_store.renew_turns(&sessions).await
                {
                    if runtime
                        .session_store
                        .lease_token_matches(&session, expected)
                    {
                        runtime.send_session_error(
                            &session,
                            format!("Session lease renewal failed: {error}"),
                        );
                        cancelling.insert(session.clone());
                        let (response, cancelled) = tokio::sync::oneshot::channel();
                        runtime.sessions.send(
                            &runtime,
                            &session,
                            super::session::SessionMessage::Cancel {
                                discard_queue: true,
                                expected_lease: Some(expected),
                                response: Some(response),
                            },
                        );
                        cancellations.spawn(async move {
                            let result = match cancelled.await {
                                Ok(result) => {
                                    result.map_err(|error| color_eyre::eyre::eyre!(error))
                                }
                                Err(_) => Ok(false),
                            };
                            (session, result)
                        });
                    }
                }
            }
        })
    }

    pub(crate) fn spawn_session_observers(&self) -> JoinHandle<()> {
        let runtime = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut expired_leases = ExpiredLeases::default();
            loop {
                interval.tick().await;
                for (session, error) in runtime.agent_manager.publish_streaming_snapshots().await {
                    runtime.send_session_report_error(&session, error);
                }
                let watched = runtime.observed_sessions.watched();
                expired_leases
                    .retain(|session| watched.iter().any(|(watched, _)| watched == session));
                for (session, observed) in watched {
                    let previous = observed.observation;
                    let observation = match runtime.session_store.observe(&session).await {
                        Ok(Some(observation)) => observation,
                        Ok(None) => {
                            runtime.observed_sessions.remove(&session);
                            runtime.send_event(Event::HistoryUpdated {
                                session_id: session,
                            });
                            continue;
                        }
                        Err(error) => {
                            runtime.send_session_error(&session, error);
                            continue;
                        }
                    };
                    if expired_leases.ready_for_takeover(
                        &session,
                        observation.lease_expired,
                        Instant::now(),
                    ) {
                        match runtime.session_store.owns_turn(&session).await {
                            Ok(false) => {
                                runtime.recover_expired_session(session).await;
                                continue;
                            }
                            Ok(true) => {}
                            Err(error) => runtime.send_session_error(&session, error),
                        }
                    }
                    if observation.revision == previous.revision
                        && observation.lease_active == previous.lease_active
                        && observation.turn_timer == previous.turn_timer
                    {
                        continue;
                    }
                    let interest = match observed.interest {
                        Interest::Open => Interest::Open,
                        Interest::Listed(_) => {
                            match runtime.session_store.foreign_activity_of(&session).await {
                                Ok(activity) => Interest::Listed(activity),
                                Err(error) => {
                                    runtime.send_session_error(&session, error);
                                    continue;
                                }
                            }
                        }
                    };
                    let interest_changed = interest != observed.interest;
                    let shown_change = interest == Interest::Open
                        || interest_changed
                        || observation.lease_active != previous.lease_active;
                    runtime.observed_sessions.update(
                        &session,
                        &observed.interest,
                        Observed {
                            interest,
                            observation: observation.clone(),
                        },
                    );
                    if !shown_change {
                        continue;
                    }
                    match runtime.session_store.owns_turn(&session).await {
                        Ok(false) => {
                            if (observation.turn_timer != previous.turn_timer
                                || observation.lease_active != previous.lease_active)
                                && let Some(timer) = stored_turn_timer(&session, &observation)
                            {
                                runtime.send_event(Event::TurnTimingChanged {
                                    session_id: session.clone(),
                                    timer,
                                });
                            }
                            if observation.revision != previous.revision
                                || observation.lease_active != previous.lease_active
                                || interest_changed
                            {
                                runtime.send_event(Event::HistoryUpdated {
                                    session_id: session,
                                });
                            }
                        }
                        Ok(true) => {}
                        Err(error) => runtime.send_session_error(&session, error),
                    }
                }
            }
        })
    }
}

impl RuntimeCore {
    pub(crate) async fn sweep_expired_leases(&self) {
        let sessions = match self.session_store.expired_leases().await {
            Ok(sessions) => sessions,
            Err(error) => {
                self.send_service_error(error);
                return;
            }
        };
        for session_id in sessions {
            self.recover_expired_session(session_id).await;
        }
    }

    async fn recover_expired_session(&self, session_id: SessionId) {
        if self.session_store.claim_turn(&session_id).await.is_err() {
            return;
        }
        let recovered = async {
            self.recover_session_executions(&session_id).await?;
            self.agent_manager
                .recover_interrupted_session(&session_id)
                .await
        }
        .await;
        if let Err(error) = recovered {
            self.send_session_report_error(&session_id, error);
        }
        self.release_turn(&session_id).await;
        self.send_event(Event::HistoryUpdated { session_id });
    }
}

// The owner of an expired lease may be alive and about to renew it, for example right after the
// machine resumes from suspend, so an observer waits two renewal intervals before taking over.
const LEASE_TAKEOVER_GRACE: Duration = LEASE_RENEWAL_INTERVAL.saturating_mul(2);

#[derive(Default)]
pub(crate) struct ExpiredLeases(HashMap<SessionId, Instant>);

impl ExpiredLeases {
    pub(crate) fn ready_for_takeover(
        &mut self,
        session: &SessionId,
        expired: bool,
        now: Instant,
    ) -> bool {
        if !expired {
            self.0.remove(session);
            return false;
        }
        let since = *self.0.entry(session.clone()).or_insert(now);
        if now.saturating_duration_since(since) < LEASE_TAKEOVER_GRACE {
            return false;
        }
        self.0.remove(session);
        true
    }

    fn retain(&mut self, mut keep: impl FnMut(&SessionId) -> bool) {
        self.0.retain(|session, _| keep(session));
    }
}

pub(crate) fn stored_turn_timer(
    session_id: &SessionId,
    observation: &kraai_persistence::SessionObservation,
) -> Option<crate::TurnTimer> {
    let timer = observation.turn_timer.as_deref()?;
    let mut timer: crate::TurnTimer = serde_json::from_str(timer)
        .inspect_err(|error| tracing::warn!(%session_id, %error, "Ignoring unreadable turn timer"))
        .ok()?;
    if !observation.lease_active {
        let lease_expired_at = std::time::UNIX_EPOCH
            + Duration::from_nanos(u64::try_from(observation.lease_expires_at).unwrap_or_default());
        timer.finish(crate::timing::instant_at(lease_expired_at));
    }
    Some(timer)
}
