use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use kraai_persistence::{ForeignSessionActivity, SessionObservation};
use kraai_types::SessionId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Interest {
    Open,
    Listed(Option<ForeignSessionActivity>),
}

#[derive(Clone)]
pub(crate) struct Observed {
    pub(crate) interest: Interest,
    pub(crate) observation: SessionObservation,
}

/// `None` is a session that a client left to open another. Reading a snapshot of it does not open
/// it again.
#[derive(Default)]
pub(crate) struct ObservedSessions(Mutex<BTreeMap<SessionId, Option<Observed>>>);

impl ObservedSessions {
    pub(crate) fn open(
        &self,
        session: SessionId,
        observation: SessionObservation,
        keep: impl Fn(&SessionId) -> bool,
    ) {
        let mut sessions = self.lock();
        for (session, observed) in &mut *sessions {
            if !keep(session) {
                *observed = None;
            }
        }
        sessions.insert(
            session,
            Some(Observed {
                interest: Interest::Open,
                observation,
            }),
        );
    }

    pub(crate) fn close(&self, session: SessionId, observation: SessionObservation) {
        let listed = Observed {
            interest: Interest::Listed(None),
            observation,
        };
        self.lock()
            .entry(session)
            .and_modify(|observed| match observed {
                Some(observed) => observed.interest = Interest::Listed(None),
                None => *observed = Some(listed.clone()),
            })
            .or_insert_with(|| Some(listed.clone()));
    }

    pub(crate) fn snapshot(&self, session: &SessionId, observation: SessionObservation) {
        let open = Observed {
            interest: Interest::Open,
            observation,
        };
        self.lock()
            .entry(session.clone())
            .and_modify(|observed| match observed {
                Some(observed) if observed.interest == Interest::Open => {
                    *observed = open.clone();
                }
                Some(_) => {}
                None => {
                    *observed = Some(Observed {
                        interest: Interest::Listed(None),
                        observation: open.observation.clone(),
                    });
                }
            })
            .or_insert_with(|| Some(open.clone()));
    }

    pub(crate) fn update(&self, session: &SessionId, previous: &Interest, observed: Observed) {
        if let Some(Some(current)) = self.lock().get_mut(session)
            && current.interest == *previous
        {
            *current = observed;
        }
    }

    pub(crate) fn remove(&self, session: &SessionId) {
        self.lock().remove(session);
    }

    pub(crate) fn watched(&self) -> Vec<(SessionId, Observed)> {
        self.lock()
            .iter()
            .filter_map(|(session, observed)| Some((session.clone(), observed.clone()?)))
            .collect()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<SessionId, Option<Observed>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
