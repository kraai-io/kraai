use std::collections::btree_map::Entry;

use super::*;
use crate::handle::Request;
use crate::{RuntimeError, RuntimeResult};

type Environment = Arc<BTreeMap<String, String>>;

#[derive(PartialEq, Eq)]
enum Attachment {
    Open,
    Closed,
    Disconnecting,
}

pub(super) struct Controller {
    pub(super) connection: u64,
    environment: Environment,
    pending: usize,
    established: bool,
    attachment: Attachment,
}

pub(crate) struct Reservation {
    session: SessionId,
    connection: u64,
    establish: bool,
    metadata: bool,
}

impl RuntimeEventSender {
    pub(crate) fn reserve(
        &self,
        request: &Request,
        connection: u64,
        environment: &Environment,
    ) -> RuntimeResult<Option<Reservation>> {
        let Some(session) = request.session_id() else {
            return Ok(None);
        };
        let establish = matches!(
            request,
            Request::SendMessage { .. } | Request::CompactSession { .. }
        ) || matches!(request, Request::SetSessionMcpServers { config, .. } if !config.servers.is_empty());
        let approval = matches!(
            request,
            Request::ApproveScript { .. } | Request::DenyScript { .. }
        );
        let close = matches!(request, Request::CloseSession { .. });
        let load = matches!(request, Request::LoadSession { .. });
        if !approval
            && !close
            && !load
            && !matches!(
                request,
                Request::SendMessage { .. }
                    | Request::CompactSession { .. }
                    | Request::SetSessionMcpServers { .. }
                    | Request::CancelStream { .. }
                    | Request::CancelTurn { .. }
                    | Request::UndoLastUserMessage { .. }
                    | Request::DeleteSession { .. }
                    | Request::SetWorkspaceDir { .. }
                    | Request::SetSessionModel { .. }
                    | Request::SetSessionProfile { .. }
            )
        {
            return Ok(None);
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if close || load || establish {
            state.routes.set_open(connection, session, !close);
        }
        let owner = match state.controllers.entry(session.clone()) {
            Entry::Occupied(entry) if entry.get().connection == connection => entry.into_mut(),
            _ if close || load => return Ok(None),
            Entry::Occupied(_) => {
                return Err(RuntimeError::conflict(
                    "Session is controlled by another frontend",
                ));
            }
            Entry::Vacant(_) if approval => {
                return Err(RuntimeError::conflict(
                    "Only the frontend running this turn can respond to approvals",
                ));
            }
            Entry::Vacant(entry) => entry.insert(Controller {
                connection,
                environment: environment.clone(),
                pending: 0,
                established: false,
                attachment: Attachment::Open,
            }),
        };
        if close || load || establish {
            owner.attachment = if close {
                Attachment::Closed
            } else {
                Attachment::Open
            };
        }
        owner.pending += 1;
        drop(state);
        Ok(Some(Reservation {
            session: session.clone(),
            connection,
            establish,
            metadata: matches!(
                request,
                Request::SetSessionModel { .. }
                    | Request::SetSessionProfile { .. }
                    | Request::SetWorkspaceDir { .. }
                    | Request::DeleteSession { .. }
            ),
        }))
    }

    pub(crate) fn settle(&self, reservation: Reservation, accepted: bool) -> Option<SessionId> {
        let Reservation {
            session,
            connection,
            establish,
            metadata,
        } = reservation;
        let mut changed = accepted && metadata;
        let mut release = false;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(owner) = state.controllers.get_mut(&session)
            && owner.connection == connection
        {
            owner.pending -= 1;
            if owner.attachment == Attachment::Disconnecting {
                return None;
            }
            changed |= !owner.established && accepted && establish;
            owner.established |= accepted && establish;
            if owner.pending == 0 {
                if !owner.established {
                    state.controllers.remove(&session);
                    changed = true;
                } else {
                    release = owner.attachment == Attachment::Closed;
                }
            }
        }
        drop(state);
        if changed {
            self.notify_observers(session.clone(), connection);
        }
        release.then_some(session)
    }

    pub(crate) fn release_closed<T>(
        &self,
        session: &SessionId,
        detach: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let owner = state.controllers.get(session)?;
        if owner.attachment == Attachment::Closed && owner.pending == 0 {
            let origin = owner.connection;
            let result = detach();
            state.controllers.remove(session);
            drop(state);
            self.notify_observers(session.clone(), origin);
            return result;
        }
        None
    }

    pub(crate) fn read_only(&self, session: &SessionId, connection: Option<u64>) -> bool {
        connection.is_some_and(|id| {
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .controllers
                .get(session)
                .is_some_and(|owner| owner.connection != id)
        })
    }

    pub(crate) fn disconnecting(&self, session: &SessionId) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .controllers
            .get(session)
            .is_some_and(|owner| owner.attachment == Attachment::Disconnecting)
    }

    pub(crate) fn begin_disconnect(&self, connection: u64) -> Vec<SessionId> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.routes.remove(connection);
        state
            .controllers
            .iter_mut()
            .filter(|(_, owner)| owner.connection == connection)
            .map(|(session, owner)| {
                owner.attachment = Attachment::Disconnecting;
                session.clone()
            })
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
            drop(state);
            self.notify_observers(session.clone(), connection);
        }
    }

    pub(crate) fn client_environment(&self, session: &SessionId) -> Option<Environment> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .controllers
            .get(session)
            .map(|owner| owner.environment.clone())
    }

    #[cfg(test)]
    pub(crate) fn install_test_environment(
        &self,
        session: &SessionId,
        environment: Option<Environment>,
    ) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(environment) = environment {
            state.controllers.insert(
                session.clone(),
                Controller {
                    connection: 0,
                    environment,
                    pending: 0,
                    established: true,
                    attachment: Attachment::Open,
                },
            );
        } else {
            state.controllers.remove(session);
        }
        drop(state);
    }
}

#[cfg(test)]
mod tests;
