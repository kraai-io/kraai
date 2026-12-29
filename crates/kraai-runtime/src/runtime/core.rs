use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kraai_agent::AgentManager;
use kraai_persistence::{ContextStateStore, ScriptExecutionStore};
use kraai_provider_core::ProviderRegistry;
use kraai_types::SessionId;
use tokio::sync::{Mutex, mpsc};

use crate::api::Event;
use crate::api::RuntimeStartupState;
use crate::handle::{Command, RuntimeEventSender};

pub(crate) fn emit_event(event_tx: &RuntimeEventSender, event: Event) {
    event_tx.send(event);
}

#[derive(Clone)]
pub(crate) struct RuntimeCore {
    pub(crate) event_tx: RuntimeEventSender,
    pub(crate) command_tx: mpsc::Sender<Command>,
    pub(super) sessions: Arc<super::session::SessionActors>,
    pub(crate) agent_manager: Arc<AgentManager>,
    pub(crate) observed_sessions: Arc<super::observed_sessions::ObservedSessions>,
    pub(crate) session_store: Arc<kraai_persistence::SqliteSessionStore>,
    pub(crate) image_store: Arc<kraai_persistence::FileImageStore>,
    pub(crate) execution_store: Arc<dyn ScriptExecutionStore>,
    pub(crate) context_state_store: Arc<dyn ContextStateStore>,
    pub(crate) provider_registry: ProviderRegistry,
    pub(super) stream_tasks: Arc<super::stream_tasks::StreamTasks>,
    pub(crate) config_reload: Arc<Mutex<()>>,
    pub(crate) stopping: Arc<AtomicBool>,
    pub(crate) provider_auth: Arc<Vec<Arc<dyn kraai_provider_core::ProviderAuth>>>,
    pub(crate) config: Arc<RuntimeConfig>,
    pub(crate) startup_tx: tokio::sync::watch::Sender<RuntimeStartupState>,
    pub(crate) model_lists: Arc<super::model_lists::ModelListSync>,
}

#[derive(Clone)]
pub(crate) struct RuntimeConfig {
    pub(crate) provider_config_path: PathBuf,
    pub(crate) nushell_host_path: Option<PathBuf>,
    pub(crate) script_runtime_roots: Option<Vec<PathBuf>>,
    pub(crate) use_current_executable_as_nushell_host: bool,
    pub(crate) script_output_root: PathBuf,
    pub(crate) script_denied_paths: Vec<PathBuf>,
}

impl RuntimeConfig {
    pub(crate) fn script_output_dir(&self, session_id: &SessionId) -> PathBuf {
        self.script_output_root.join(session_id.as_str())
    }
}

impl RuntimeCore {
    pub(crate) fn send_event(&self, event: Event) {
        emit_event(&self.event_tx, event);
    }

    pub(crate) fn send_service_error(&self, error: impl std::fmt::Display) {
        self.send_event(Event::ServiceError {
            error: crate::RuntimeError::internal(error),
        });
    }

    pub(crate) fn send_session_error(&self, session_id: &SessionId, error: impl std::fmt::Display) {
        self.send_event(Event::SessionError {
            session_id: session_id.clone(),
            error: crate::RuntimeError::internal(error),
        });
    }

    pub(crate) fn send_session_report_error(
        &self,
        session_id: &SessionId,
        error: impl Into<crate::RuntimeError>,
    ) {
        self.send_event(Event::SessionError {
            session_id: session_id.clone(),
            error: error.into(),
        });
    }

    pub(crate) async fn run(
        self,
        command_rx: mpsc::Receiver<Command>,
        shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) {
        tracing::info!("Starting event loop");

        let mut background_tasks = vec![
            self.spawn_config_watcher(),
            self.spawn_provider_auth_forwarder(),
            self.spawn_model_catalog_forwarder(),
            self.spawn_mcp_auth_forwarder(),
            self.spawn_turn_timer_persistence(),
            self.spawn_model_list_sync(),
        ];
        if !self.session_store.exclusive() {
            background_tasks.push(self.spawn_lease_heartbeat());
            background_tasks.push(self.spawn_session_observers());
        }
        let startup = async {
            self.load_providers_config_and_emit().await?;
            self.prepare_history().await
        }
        .await;
        match startup {
            Ok(()) => {
                self.startup_tx.send_replace(RuntimeStartupState::ready());
            }
            Err(error) => {
                let error = format!("Failed to start runtime: {error:#}");
                self.startup_tx
                    .send_replace(RuntimeStartupState::Failed(error.clone()));
                self.send_service_error(error);
            }
        }
        self.serve(command_rx, shutdown_rx).await;
        for task in background_tasks {
            task.abort();
            let _ = task.await;
        }
        if let Err(error) = self.session_store.sqlite_database().close().await {
            tracing::warn!(error = %format!("{error:#}"), "Failed to close the database");
        }
        tracing::info!("Event loop terminated");
    }

    pub(crate) async fn prepare_history(&self) -> color_eyre::Result<()> {
        self.observe_history();
        if !self.session_store.exclusive() {
            self.sweep_expired_leases().await;
            return Ok(());
        }
        for session in self.session_store.resume_unfinished_turns().await? {
            self.recover_session_executions(&session).await?;
            self.agent_manager
                .recover_interrupted_session(&session)
                .await?;
            self.session_store.release_turn(&session).await?;
        }
        Ok(())
    }

    fn observe_history(&self) {
        let event_tx = self.event_tx.clone();
        self.agent_manager
            .set_history_observer(Arc::new(move |change| {
                let event = match change {
                    kraai_agent::HistoryChange::Upserted {
                        session_id,
                        message,
                    } => Event::MessageUpserted {
                        session_id,
                        message: Box::new(super::client_view::client_message(*message)),
                    },
                    kraai_agent::HistoryChange::Removed {
                        session_id,
                        message_ids,
                    } => Event::MessagesRemoved {
                        session_id,
                        message_ids,
                    },
                };
                emit_event(&event_tx, event);
            }));
    }

    pub(crate) async fn serve(
        &self,
        mut command_rx: mpsc::Receiver<Command>,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) {
        let mut shutdown_response = None;
        loop {
            let command = tokio::select! {
                command = command_rx.recv() => command,
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        None
                    } else {
                        continue;
                    }
                }
            };
            let Some(command) = command else {
                break;
            };
            if let Command::Shutdown { response } = command {
                shutdown_response = response;
                break;
            }
            self.dispatch(command);
        }

        self.stop_active_work().await;
        if !matches!(*self.startup_tx.borrow(), RuntimeStartupState::Failed(_)) {
            for session in self.session_store.owned_sessions() {
                self.release_turn(&session).await;
            }
        }
        self.shutdown_mcp().await;
        if let Some(response) = shutdown_response {
            let _ = response.send(Ok(()));
        }
    }

    pub(crate) async fn release_closed_session(&self, session: &SessionId) {
        if self.sessions.activity(session) == super::session::ActivityKind::Idle
            && !self.agent_manager.is_turn_active(session)
            && let Some(manager) = self
                .event_tx
                .release_closed(session, || self.agent_manager.take_session_mcp(session))
        {
            manager.shutdown().await;
        }
    }

    pub(crate) async fn stop_sessions(&self, sessions: &[SessionId]) {
        futures::future::join_all(
            sessions
                .iter()
                .map(|session| self.sessions.stop_one(session)),
        )
        .await;
    }

    pub(crate) async fn disconnect_session(&self, session: &SessionId) {
        self.stream_tasks.wait_session(session).await;
        match self.session_store.owns_turn(session).await {
            Ok(true) => {
                self.agent_manager.discard_streaming_state(session).await;
                if let Err(error) = self
                    .agent_manager
                    .recover_interrupted_session(session)
                    .await
                {
                    self.send_session_report_error(session, error);
                }
                self.finish_turn(session).await;
            }
            Err(error) => self.send_session_error(session, error),
            Ok(false) => {}
        }
        if let Some(manager) = self.agent_manager.take_session_mcp(session) {
            manager.shutdown().await;
        }
    }

    pub(crate) async fn stop_active_work(&self) {
        self.stopping.store(true, Ordering::Release);
        self.stop_model_list_refetches().await;
        self.sessions.stop().await;
        self.stream_tasks.close();
        self.stream_tasks.wait().await;
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(crate) async fn load_providers_config_and_emit(&self) -> color_eyre::Result<()> {
        let _reload = self.config_reload.lock().await;
        let config = self
            .read_and_validate_provider_config(&self.config.provider_config_path)
            .await?;
        let result = self
            .agent_manager
            .set_providers(config, self.provider_registry.clone())
            .await;
        let synced = match &result {
            Ok(()) => {
                self.model_lists.reset();
                Some(
                    self.sync_model_lists(
                        super::model_lists::unix_millis(),
                        super::model_lists::Refetch::Never,
                    )
                    .await,
                )
            }
            Err(_) => None,
        };
        result?;
        synced.transpose()?;
        tracing::info!("Loaded config");
        self.send_event(Event::ConfigLoaded);
        self.model_lists
            .request_sync(super::model_lists::SyncRequest::CONFIG_LOADED);
        Ok(())
    }
}
