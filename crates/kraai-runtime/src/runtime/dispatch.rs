use std::collections::HashMap;

use color_eyre::eyre::{Result, eyre};
use tokio::sync::oneshot;

use super::config::canonicalize_workspace_dir;
use super::core::RuntimeCore;
use super::session::{ActivityKind, SessionMessage};
use crate::api::{
    AgentProfileCatalog, Model, RuntimeError, RuntimeResult, Session, SessionContextUsage,
    WorkspaceState,
};
use crate::handle::Command;
use crate::settings::read_settings_document;
use kraai_types::ModelSelection;

fn respond<T, E: Into<RuntimeError>>(
    response: oneshot::Sender<RuntimeResult<T>>,
    result: std::result::Result<T, E>,
) {
    let _ = response.send(result.map_err(Into::into));
}

pub(super) async fn respond_read<T, E: Into<RuntimeError>>(
    mut response: oneshot::Sender<RuntimeResult<T>>,
    read: impl Future<Output = std::result::Result<T, E>>,
) {
    tokio::select! {
        biased;
        () = response.closed() => {}
        result = read => respond(response, result),
    }
}

impl RuntimeCore {
    fn provider_auth(
        &self,
        provider_type: &str,
    ) -> Result<std::sync::Arc<dyn kraai_provider_core::ProviderAuth>> {
        self.provider_auth
            .iter()
            .find(|auth| auth.provider_type() == provider_type)
            .cloned()
            .ok_or_else(|| {
                eyre!(kraai_execution_types::DomainError::not_found(format!(
                    "Provider type {provider_type} has no account sign-in"
                )))
            })
    }

    async fn history_page(
        &self,
        session_id: &kraai_types::SessionId,
        from: Option<kraai_types::MessageId>,
        limit: usize,
    ) -> Result<crate::HistoryPage> {
        let from = match from {
            Some(from) => Some(from),
            None => self.agent_manager.get_tip(session_id).await?,
        };
        let Some(from) = from else {
            return Ok(crate::HistoryPage {
                messages: std::collections::BTreeMap::new(),
                older_history: None,
            });
        };
        let (messages, older_history) = self
            .agent_manager
            .history_page(&from, limit.min(kraai_agent::SNAPSHOT_HISTORY_LIMIT))
            .await?;
        Ok(crate::HistoryPage {
            messages: messages
                .into_iter()
                .map(|message| {
                    (
                        message.id.clone(),
                        super::client_view::client_message(message),
                    )
                })
                .collect(),
            older_history,
        })
    }

    pub(crate) fn dispatch(&self, command: Command) {
        self.dispatch_as(command, None);
    }

    pub(crate) fn dispatch_as(&self, command: Command, connection: Option<u64>) {
        let (session_id, message) = match command {
            Command::SendMessage {
                session_id,
                message,
                model_id,
                provider_id,
                options,
                queue,
                cancel,
                response,
            } => (
                session_id,
                SessionMessage::Send {
                    message,
                    selection: ModelSelection {
                        provider_id,
                        model_id,
                        options,
                    },
                    queue,
                    cancel,
                    response,
                },
            ),
            Command::CancelStream {
                session_id,
                response,
            } => (
                session_id,
                SessionMessage::Cancel {
                    discard_queue: false,
                    expected_lease: None,
                    response: Some(response),
                },
            ),
            Command::CancelTurn {
                session_id,
                response,
            } => (
                session_id,
                SessionMessage::Cancel {
                    discard_queue: true,
                    expected_lease: None,
                    response: Some(response),
                },
            ),
            Command::ApproveScript {
                session_id,
                execution_id,
                response,
            } => (
                session_id,
                SessionMessage::Approve {
                    execution_id,
                    response,
                },
            ),
            Command::DenyScript {
                session_id,
                execution_id,
                response,
            } => (
                session_id,
                SessionMessage::Deny {
                    execution_id,
                    response,
                },
            ),
            Command::GetPendingScript {
                session_id,
                response,
            } => (
                session_id,
                SessionMessage::PendingScript {
                    response,
                    connection,
                },
            ),
            Command::GetSessionSnapshot {
                session_id,
                response,
            } => (
                session_id,
                SessionMessage::Snapshot {
                    response,
                    connection,
                },
            ),
            Command::SetSessionMcpServers {
                session_id,
                config,
                response,
            } => (
                session_id,
                SessionMessage::SetMcpServers { config, response },
            ),
            Command::UndoLastUserMessage {
                session_id,
                response,
            } => (session_id, SessionMessage::Undo { response }),
            Command::CompactSession {
                session_id,
                selection,
                response,
            } => (
                session_id,
                SessionMessage::Compact {
                    selection,
                    response,
                },
            ),
            Command::DeleteSession {
                session_id,
                response,
            } => (session_id, SessionMessage::Delete { response }),
            command @ (Command::GetMcpAuthStatuses { .. }
            | Command::StartMcpLogin { .. }
            | Command::CancelMcpLogin { .. }
            | Command::LogoutMcp { .. }
            | Command::ListModels { .. }
            | Command::RefreshModelLists { .. }
            | Command::RefetchModelList { .. }
            | Command::LoadModelList { .. }
            | Command::ListProviderDefinitions { .. }
            | Command::GetSettings { .. }
            | Command::ListAgentProfiles { .. }
            | Command::GetAgentProfileCatalog { .. }
            | Command::SetSessionProfile { .. }
            | Command::SaveSettings { .. }
            | Command::CreateSession { .. }
            | Command::ForkSession { .. }
            | Command::ImportImage { .. }
            | Command::ReadImage { .. }
            | Command::LoadConfig
            | Command::LoadSession { .. }
            | Command::CloseSession { .. }
            | Command::ListSessions { .. }
            | Command::ListUserInputHistory { .. }
            | Command::GetWorkspaceState { .. }
            | Command::SetWorkspaceDir { .. }
            | Command::GetTip { .. }
            | Command::GetHistoryPage { .. }
            | Command::GetSessionContextUsage { .. }
            | Command::GetSessionModel { .. }
            | Command::SetSessionModel { .. }
            | Command::GetProviderAuthStatuses { .. }
            | Command::StartProviderLogin { .. }
            | Command::CancelProviderLogin { .. }
            | Command::LogoutProvider { .. }
            | Command::Shutdown { .. }) => {
                let runtime = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = runtime.handle_command(command).await {
                        runtime.send_service_error(error);
                    }
                });
                return;
            }
        };
        if self.is_stopping() {
            message.reject();
        } else {
            self.sessions.send(self, &session_id, message);
        }
    }

    pub(crate) async fn handle_command(&self, command: Command) -> Result<()> {
        match command {
            Command::ListModels { response } => {
                let models_map = self.agent_manager.list_models().await;
                let models: HashMap<String, Vec<Model>> = models_map
                    .into_iter()
                    .map(|(provider_id, model_list)| {
                        let models = model_list
                            .into_iter()
                            .map(|model| Model {
                                id: model.id.to_string(),
                                name: model.name,
                                max_context: model.max_context,
                                price: model.price,
                                options: model.options,
                            })
                            .collect();
                        (provider_id.to_string(), models)
                    })
                    .collect();
                let _ = response.send(Ok(models));
            }
            Command::RefreshModelLists { response } => {
                self.model_lists
                    .request_sync(super::model_lists::SyncRequest::REFRESH);
                let _ = response.send(Ok(()));
            }
            Command::RefetchModelList {
                provider_id,
                response,
            } => {
                let checked = self.check_lists_models(&provider_id);
                let listed = checked.is_ok();
                let _ = response.send(checked);
                if listed {
                    self.spawn_model_list_refetch(provider_id);
                }
            }
            Command::LoadModelList {
                provider_id,
                mut response,
            } => {
                tokio::select! {
                    () = response.closed() => {}
                    loaded = self.load_model_list(provider_id) => { let _ = response.send(loaded); }
                }
            }
            Command::ListProviderDefinitions { response } => {
                let _ = response.send(Ok(self.provider_registry.list_definitions()));
            }
            Command::GetSettings { response } => {
                respond(
                    response,
                    read_settings_document(
                        &self.config.provider_config_path,
                        &self.provider_registry,
                    )
                    .await,
                );
            }
            Command::ListAgentProfiles {
                session_id,
                response,
            } => {
                let profiles = self.agent_manager.list_agent_profiles(&session_id).await;
                respond(response, profiles);
            }
            Command::GetAgentProfileCatalog {
                workspace_dir,
                response,
            } => {
                let agent_manager = self.agent_manager.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let workspace_dir = workspace_dir
                        .as_deref()
                        .map(canonicalize_workspace_dir)
                        .transpose()?;
                    let agent = &agent_manager;
                    let (workspace_dir, profiles) =
                        agent.list_agent_profiles_for_workspace(workspace_dir.as_deref());
                    let default_profile_id = profiles
                        .selected_profile_id
                        .clone()
                        .ok_or_else(|| eyre!("Agent profile catalog has no default profile"))?;
                    Ok::<_, color_eyre::Report>(AgentProfileCatalog {
                        workspace_dir: workspace_dir.display().to_string(),
                        default_profile_id,
                        profiles: profiles.profiles,
                        warnings: profiles.warnings,
                    })
                })
                .await
                .unwrap_or_else(|error| Err(error.into()));
                respond(response, result);
            }
            Command::SetSessionProfile {
                session_id,
                profile_id,
                response,
            } => {
                let result = self
                    .agent_manager
                    .set_session_profile(&session_id, profile_id)
                    .await;
                respond(response, result);
            }
            Command::SaveSettings { settings, response } => {
                let result = self.save_settings_document(settings).await;
                let _ = response.send(result);
            }
            Command::CreateSession { request, response } => {
                let result = async {
                    let workspace_dir = request
                        .workspace_dir
                        .as_deref()
                        .map(canonicalize_workspace_dir)
                        .transpose()?;
                    self.agent_manager
                        .create_session_with(workspace_dir, request.profile_id)
                        .await
                }
                .await;
                respond(response, result);
            }
            Command::ForkSession {
                session_id,
                workspace_dir,
                response,
            } => {
                let result = async {
                    let workspace_dir = canonicalize_workspace_dir(&workspace_dir)?;
                    if !self.session_store.exclusive()
                        && self
                            .session_store
                            .observe(&session_id)
                            .await?
                            .is_some_and(|observation| observation.lease_expired)
                    {
                        self.recover_expired_session(session_id.clone()).await;
                    }
                    self.agent_manager
                        .fork_session(&session_id, workspace_dir)
                        .await
                }
                .await;
                respond(response, result);
            }
            Command::LoadConfig => {
                self.load_providers_config_and_emit().await?;
            }
            Command::ImportImage { bytes, response } => {
                let result = self
                    .image_store
                    .import(bytes)
                    .await
                    .map_err(RuntimeError::internal);
                let _ = response.send(result);
            }
            Command::ReadImage { image, response } => {
                respond_read(response, self.image_store.read(&image)).await;
            }
            Command::LoadSession {
                session_id,
                response,
            } => {
                let observation = if self.session_store.exclusive() {
                    None
                } else {
                    self.session_store.observe(&session_id).await?
                };
                let loaded = self.agent_manager.prepare_session(&session_id).await;
                if matches!(loaded, Ok(true))
                    && let Some(observation) = observation
                {
                    self.observed_sessions
                        .open(session_id, observation, |session| {
                            self.event_tx.has_session_subscribers(session)
                        });
                }
                respond(response, loaded);
            }
            Command::CloseSession {
                session_id,
                response,
            } => {
                if self.session_store.exclusive() {
                    let _ = response.send(Ok(()));
                    return Ok(());
                }
                let closed = self
                    .session_store
                    .observe(&session_id)
                    .await
                    .map(|observation| {
                        if !self.event_tx.has_session_subscribers(&session_id)
                            && let Some(observation) = observation
                        {
                            self.observed_sessions.close(session_id, observation);
                        }
                    });
                respond(response, closed);
            }
            Command::ListSessions { response } => {
                respond_read(response, async {
                    let agent = &self.agent_manager;
                    let sessions = agent.list_sessions().await?;
                    let streaming_sessions = agent.streaming_session_ids().await;
                    let mut sessions: Vec<_> = sessions
                        .into_iter()
                        .map(|session| {
                            let is_running = agent.is_turn_active(&session.id);
                            Session {
                                profile_locked: is_running,
                                waiting_for_approval: self.sessions.activity(&session.id)
                                    == ActivityKind::AwaitingApproval,
                                is_streaming: streaming_sessions.contains(&session.id),
                                is_running,
                                ..Session::from_session_meta(session)
                            }
                        })
                        .collect();
                    if !self.session_store.exclusive() {
                        let foreign = self.session_store.foreign_session_activity().await?;
                        for session in &mut sessions {
                            if let Some(activity) = foreign.get(&session.id) {
                                session.profile_locked = true;
                                session.is_running = true;
                                session.waiting_for_approval = activity.awaiting_approval;
                                session.is_streaming = activity.streaming;
                            }
                        }
                    }
                    sessions.retain(|session| {
                        session.tip_id.is_some()
                            || session.is_running
                            || session.is_streaming
                            || session.waiting_for_approval
                    });
                    Ok::<_, RuntimeError>(sessions)
                })
                .await;
            }
            Command::ListUserInputHistory { limit, response } => {
                respond_read(response, self.agent_manager.list_user_input_history(limit)).await;
            }
            Command::GetWorkspaceState {
                session_id,
                response,
            } => {
                let result = self
                    .agent_manager
                    .get_workspace_dir_state(&session_id)
                    .await
                    .map(|workspace_state| {
                        workspace_state.map(|(workspace_dir, applies_next_chat)| WorkspaceState {
                            workspace_dir: workspace_dir.display().to_string(),
                            applies_next_chat,
                        })
                    });
                respond(response, result);
            }
            Command::SetWorkspaceDir {
                session_id,
                workspace_dir,
                response,
            } => {
                let result = async {
                    let workspace_dir = canonicalize_workspace_dir(&workspace_dir)?;
                    self.agent_manager
                        .set_workspace_dir(&session_id, workspace_dir)
                        .await
                }
                .await;
                respond(response, result);
            }
            Command::GetTip {
                session_id,
                response,
            } => {
                let tip_id = self
                    .agent_manager
                    .get_tip(&session_id)
                    .await
                    .map(|tip_id| tip_id.map(|id| id.to_string()));
                respond(response, tip_id);
            }
            Command::GetHistoryPage {
                session_id,
                from,
                limit,
                response,
            } => respond_read(response, self.history_page(&session_id, from, limit)).await,
            Command::GetSessionContextUsage {
                session_id,
                response,
            } => {
                let usage = self
                    .agent_manager
                    .get_session_context_usage(&session_id)
                    .await
                    .map(|usage| {
                        usage.map(|usage| SessionContextUsage {
                            provider_id: usage.provider_id.to_string(),
                            model_id: usage.model_id.to_string(),
                            max_context: usage.max_context,
                            usage: usage.usage,
                        })
                    });
                respond(response, usage);
            }
            Command::GetSessionModel {
                session_id,
                response,
            } => {
                respond(
                    response,
                    self.agent_manager.get_session_model(&session_id).await,
                );
            }
            Command::SetSessionModel {
                session_id,
                selection,
                response,
            } => {
                respond(
                    response,
                    self.agent_manager
                        .set_session_model(&session_id, selection)
                        .await,
                );
            }
            Command::GetProviderAuthStatuses { response } => {
                let mut statuses = Vec::with_capacity(self.provider_auth.len());
                for auth in self.provider_auth.iter() {
                    statuses.push(auth.status().await);
                }
                let _ = response.send(Ok(statuses));
            }
            Command::GetMcpAuthStatuses { response } => {
                let mcp = self.agent_manager.mcp();
                let _ = response.send(Ok(mcp.auth_statuses().await));
            }
            Command::StartMcpLogin { server, response } => {
                let mcp = self.agent_manager.mcp();
                respond(response, mcp.start_login(&server).await);
            }
            Command::CancelMcpLogin { server, response } => {
                let mcp = self.agent_manager.mcp();
                respond(response, mcp.cancel_login(&server).await);
            }
            Command::LogoutMcp { server, response } => {
                let mcp = self.agent_manager.mcp();
                respond(response, mcp.logout(&server).await);
            }
            Command::StartProviderLogin {
                provider_type,
                method,
                response,
            } => {
                let result = match self.provider_auth(&provider_type) {
                    Ok(auth) => auth.start_login(method).await.map_err(Into::into),
                    Err(error) => Err(error),
                };
                respond(response, result);
            }
            Command::CancelProviderLogin {
                provider_type,
                response,
            } => {
                let result = match self.provider_auth(&provider_type) {
                    Ok(auth) => auth.cancel_login().await.map_err(Into::into),
                    Err(error) => Err(error),
                };
                respond(response, result);
            }
            Command::LogoutProvider {
                provider_type,
                response,
            } => {
                let result = match self.provider_auth(&provider_type) {
                    Ok(auth) => auth.logout().await.map_err(Into::into),
                    Err(error) => Err(error),
                };
                respond(response, result);
            }
            Command::Shutdown { .. }
            | Command::SendMessage { .. }
            | Command::CancelStream { .. }
            | Command::CancelTurn { .. }
            | Command::ApproveScript { .. }
            | Command::DenyScript { .. }
            | Command::GetPendingScript { .. }
            | Command::GetSessionSnapshot { .. }
            | Command::SetSessionMcpServers { .. }
            | Command::UndoLastUserMessage { .. }
            | Command::CompactSession { .. }
            | Command::DeleteSession { .. } => {
                return Err(eyre!("Session command reached global dispatch"));
            }
        }

        Ok(())
    }
}
