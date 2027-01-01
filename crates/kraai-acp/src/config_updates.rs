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
    catalog_generation: AtomicU64,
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
    updated: NotifyOnDrop,
}

impl Drop for Publication {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

struct NotifyOnDrop {
    refresh: Arc<SessionRefresh>,
    new_session_catalog: Option<u64>,
}

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        if let Some(generation) = self.new_session_catalog
            && self
                .refresh
                .updates
                .catalog_generation
                .load(Ordering::Acquire)
                == generation
            && !self.refresh.pending.load(Ordering::Acquire)
        {
            return;
        }
        self.refresh.request();
    }
}

pub(crate) async fn lock(session: &Session) -> Publication {
    Publication {
        current: session.configuration.clone().lock_owned().await,
        generation: session.config_generation.clone(),
        updated: NotifyOnDrop {
            refresh: session.config_refresh.clone(),
            new_session_catalog: None,
        },
    }
}

pub(crate) async fn lock_new(session: &Session) -> Publication {
    let mut guard = lock(session).await;
    guard.updated.new_session_catalog = Some(
        session
            .config_refresh
            .updates
            .catalog_generation
            .load(Ordering::Acquire),
    );
    guard
}

pub(crate) struct PreparedSession<T> {
    pub response: T,
    pub session: Arc<Session>,
    pub release: oneshot::Sender<()>,
    pub _turn: OwnedRwLockWriteGuard<()>,
    pub publication: Publication,
}

impl<T> PreparedSession<T> {
    pub fn respond(self, send: impl FnOnce(T) -> Result<()>) -> Result<()> {
        send(self.response)?;
        self.session.ready.store(true, Ordering::Release);
        drop(self.publication);
        let _ = self.release.send(());
        Ok(())
    }
}

pub(crate) async fn run(
    server: &Server,
    connection: &Connection,
    mut updates: tokio::sync::watch::Receiver<kraai_runtime::RuntimeHandle>,
    mut events: broadcast::Receiver<()>,
) -> Result<()> {
    loop {
        let refresh_all = tokio::select! {
            () = server.config_updated.wake.notified() => false,
            changed = updates.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                events = updates.borrow_and_update().subscribe_config();
                true
            }
            Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) = events.recv() => {
                events = events.resubscribe();
                true
            }
        };
        if refresh_all {
            server
                .config_updated
                .catalog_generation
                .fetch_add(1, Ordering::AcqRel);
        }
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
        let runtime = updates.borrow().clone();
        let models = match runtime.list_models().await {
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
            let config = match config::options_with_models(
                &runtime,
                &id,
                &models,
                connection.client,
            )
            .await
            {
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
