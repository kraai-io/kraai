use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use agent_client_protocol::{Result, v1::schema as acp};
use tokio::sync::{Notify, OwnedMutexGuard, OwnedRwLockWriteGuard, broadcast, oneshot};

use crate::{Server, config, session::Session, transport::Connection};

pub(crate) type PublishedConfig = Option<Vec<acp::SessionConfigOption>>;

#[derive(Default)]
pub(crate) struct ConfigUpdates {
    wake: Notify,
}

pub(crate) struct SessionRefresh {
    updates: Arc<ConfigUpdates>,
    pending: AtomicBool,
}

impl SessionRefresh {
    pub(crate) fn new(updates: Arc<ConfigUpdates>) -> Self {
        Self {
            updates,
            pending: AtomicBool::new(false),
        }
    }

    pub(crate) fn request(&self) {
        self.pending.store(true, Ordering::Release);
        self.updates.wake.notify_one();
    }
}

pub(crate) struct Publication {
    pub current: OwnedMutexGuard<PublishedConfig>,
    generation: Arc<AtomicU64>,
    _updated: NotifyOnDrop,
}

impl Drop for Publication {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

struct NotifyOnDrop(Arc<SessionRefresh>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.request();
    }
}

pub(crate) async fn lock(session: &Session) -> Publication {
    Publication {
        current: session.configuration.clone().lock_owned().await,
        generation: session.config_generation.clone(),
        _updated: NotifyOnDrop(session.config_refresh.clone()),
    }
}

pub(crate) struct PreparedSession<T> {
    pub response: T,
    pub session: Arc<Session>,
    pub release: oneshot::Sender<()>,
    pub _turn: OwnedRwLockWriteGuard<()>,
    pub _publication: Publication,
}

impl<T> PreparedSession<T> {
    pub fn respond(self, send: impl FnOnce(T) -> Result<()>) -> Result<()> {
        send(self.response)?;
        let _ = self.release.send(());
        self.session.ready.store(true, Ordering::Release);
        Ok(())
    }
}

pub(crate) async fn run(
    server: &Server,
    connection: &Connection,
    mut events: broadcast::Receiver<()>,
) -> Result<()> {
    loop {
        let refresh_all = tokio::select! {
            () = server.config_updated.wake.notified() => false,
            event = events.recv() => {
                if matches!(event, Err(broadcast::error::RecvError::Closed)) {
                    return Ok(());
                }
                events = events.resubscribe();
                true
            }
        };
        let sessions = server
            .sessions
            .lock()
            .await
            .iter()
            .filter(|(_, session)| session.ready.load(Ordering::Acquire))
            .filter(|(_, session)| {
                session.config_refresh.pending.swap(false, Ordering::AcqRel) || refresh_all
            })
            .map(|(id, session)| {
                (
                    id.clone(),
                    session.clone(),
                    session.config_generation.load(Ordering::Acquire),
                )
            })
            .collect::<Vec<_>>();
        if sessions.is_empty() {
            continue;
        }
        let models = match server.runtime.list_models().await {
            Ok(models) => models,
            Err(error) => {
                tracing::warn!(%error, "Could not refresh ACP model configuration");
                continue;
            }
        };
        for (id, session, generation) in sessions {
            let Ok(mut published) = session.configuration.try_lock() else {
                continue;
            };
            if session.config_generation.load(Ordering::Acquire) != generation {
                continue;
            }
            if !session.ready.load(Ordering::Acquire) {
                continue;
            }
            let config = match config::options_with_models(&server.runtime, &id, &models).await {
                Ok(config) => config,
                Err(error) => {
                    tracing::warn!(%error, session_id = %id, "Could not refresh ACP session configuration");
                    continue;
                }
            };
            if published.as_ref() != Some(&config) {
                config::notify(
                    connection,
                    acp::SessionId::new(id.to_string()),
                    config.clone(),
                )?;
                *published = Some(config);
            }
        }
    }
}

#[cfg(test)]
mod tests;
