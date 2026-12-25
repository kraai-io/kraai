use super::types;
use super::types::{RuntimeRequest, RuntimeResponse, ScriptPhase, UiMode};
use super::{App, StartupSync};

impl App {
    pub(super) fn handle_runtime_response(&mut self, response: RuntimeResponse) {
        let finished = self.refreshes.finish(&response);
        self.apply_runtime_response(response);
        self.continue_refresh(finished);
    }

    fn apply_runtime_response(&mut self, response: RuntimeResponse) {
        if let RuntimeResponse::ApproveScript {
            session_id,
            execution_id,
            ..
        }
        | RuntimeResponse::DenyScript {
            session_id,
            execution_id,
            ..
        } = &response
            && let Some(executions) = self
                .state
                .turn
                .submitted_script_decisions
                .get_mut(session_id)
        {
            executions.remove(execution_id);
            if executions.is_empty() {
                self.state
                    .turn
                    .submitted_script_decisions
                    .remove(session_id);
            }
        }
        match response {
            RuntimeResponse::StartupSyncComplete => {
                self.startup_sync = StartupSync::Complete;
            }
            RuntimeResponse::Models(Ok(models)) => {
                self.state.config_loaded = true;
                let highlighted = (self.state.mode == UiMode::Model)
                    .then(|| {
                        self.state
                            .filtered_models()
                            .get(self.state.sheet.index)
                            .map(|(provider, model)| ((*provider).to_owned(), model.id.clone()))
                    })
                    .flatten();
                let setting = self.state.highlighted_model_setting();
                self.state.models.by_provider = models;
                if let Some(id) = setting {
                    self.state.highlight_model_setting(&id);
                }
                if self.state.mode == UiMode::Model {
                    let filtered = self.state.filtered_models();
                    let index = highlighted.map_or(self.state.sheet.index, |(provider, id)| {
                        filtered
                            .iter()
                            .position(|(candidate, model)| *candidate == provider && model.id == id)
                            .unwrap_or(0)
                    });
                    self.state.sheet.index = index.min(filtered.len().saturating_sub(1));
                }
                self.ensure_selected_model();
                self.reconcile_model_options();
                self.settle_highlighted_model();
                self.reconcile_pending_session_model_options();
                self.maybe_send_startup_message();
            }
            RuntimeResponse::Models(Err(err)) => {
                self.set_error(format!("Failed loading models: {err}"));
            }
            RuntimeResponse::ModelListsRefresh | RuntimeResponse::ModelListRefetch(Ok(())) => {}
            RuntimeResponse::ModelListRefetch(Err(err)) => {
                self.set_error(format!("Failed refreshing models: {err}"));
            }
            RuntimeResponse::AgentProfileCatalog(result) => match result {
                Ok(catalog) => {
                    self.state.agents.profiles = catalog.profiles;
                    self.state.agents.warnings = catalog.warnings;
                    let selected_is_available = self
                        .state
                        .agents
                        .selected_profile_id
                        .as_ref()
                        .is_some_and(|selected| {
                            self.state
                                .agents
                                .profiles
                                .iter()
                                .any(|profile| &profile.id == selected)
                        });
                    if !selected_is_available {
                        self.state.agents.selected_profile_id = Some(catalog.default_profile_id);
                    }
                    self.state.highlight_selected_agent();
                    self.maybe_send_startup_message();
                }
                Err(error) => {
                    self.set_error(format!("Failed loading agent profiles: {error}"));
                }
            },
            RuntimeResponse::ProviderDefinitions(Ok(definitions)) => {
                self.state.providers.definitions = definitions;
            }
            RuntimeResponse::ProviderDefinitions(Err(err)) => {
                self.set_error(format!("Failed loading provider definitions: {err}"));
            }
            RuntimeResponse::Settings(Ok(settings)) => {
                self.state.providers.settings_draft = Some(settings);
                self.state.providers.settings_errors.clear();
            }
            RuntimeResponse::Settings(Err(err)) => {
                self.set_error(format!("Failed loading settings: {err}"));
            }
            RuntimeResponse::ProviderAuthStatuses(result) => match result {
                Ok(statuses) => {
                    for status in statuses {
                        self.apply_provider_auth_status(status);
                    }
                }
                Err(err) => self.set_error(format!("Provider sign-in failed: {err}")),
            },
            RuntimeResponse::ProviderAuthStatus(result) => match result {
                Ok(status) => {
                    self.apply_provider_auth_status(status);
                }
                Err(err) => self.set_error(format!("Provider sign-in failed: {err}")),
            },
            RuntimeResponse::McpAuthStatuses(result) => match result {
                Ok(statuses) => {
                    self.state.mcp.error = None;
                    for status in statuses {
                        self.apply_mcp_auth_status(status);
                    }
                    self.state.mcp.loaded = true;
                }
                Err(error) => self.state.mcp.error = Some(format!("MCP auth failed: {error}")),
            },
            RuntimeResponse::StartMcpLogin {
                server,
                request_id,
                result,
            } => match result {
                Ok(status) => {
                    let status = self.acknowledge_mcp_login(request_id, status);
                    self.apply_mcp_auth_status(status);
                }
                Err(error) => {
                    if self
                        .state
                        .mcp
                        .browser_intent
                        .get(&server)
                        .is_some_and(|intent| intent.request_id == request_id)
                    {
                        self.state.mcp.browser_intent.remove(&server);
                        self.state
                            .mcp
                            .feedback
                            .insert(server.clone(), format!("MCP login failed: {error}"));
                    }
                }
            },
            RuntimeResponse::McpAuthStatus(result) => match result {
                Ok(status) => self.apply_mcp_auth_status(status),
                Err(error) => self.state.mcp.error = Some(format!("MCP auth failed: {error}")),
            },
            RuntimeResponse::CreateSession {
                creation_id,
                result: Ok(session_id),
            } => {
                if self
                    .state
                    .sessions
                    .pending_submit
                    .as_ref()
                    .is_none_or(|pending| pending.creation_id != creation_id)
                {
                    return;
                }
                let draft_profile_id = self.state.agents.selected_profile_id.clone();
                let pending_submit =
                    self.state
                        .sessions
                        .pending_submit
                        .take()
                        .map(|mut pending_submit| {
                            pending_submit.session_id = Some(session_id.clone());
                            pending_submit
                        });
                if let Some(pending) = &pending_submit {
                    self.preserve_model_selection_after_creation(pending);
                }
                self.reset_session_state(Some(session_id.clone()));
                self.state.sessions.pending_submit = pending_submit;
                self.state.agents.selected_profile_id = draft_profile_id;
                self.request_sync_for_session(&session_id);

                if let Some(pending_submit) = self.state.sessions.pending_submit.take() {
                    self.dispatch_send_message(
                        session_id,
                        pending_submit.message,
                        pending_submit.model_id,
                        pending_submit.provider_id,
                        pending_submit.options,
                        types::SubmissionSource::Pending,
                    );
                }
            }
            RuntimeResponse::CreateSession {
                creation_id,
                result: Err(err),
            } => {
                if self
                    .state
                    .sessions
                    .pending_submit
                    .as_ref()
                    .is_none_or(|pending| pending.creation_id != creation_id)
                {
                    return;
                }
                if let Some(pending) = self.state.sessions.pending_submit.take() {
                    self.recover_session_message(pending.session_id, pending.message);
                }
                self.set_error(format!("Failed creating session: {err}"));
            }
            RuntimeResponse::SetSessionProfile {
                session_id,
                profile_id,
                result: Ok(()),
            } => {
                let is_foreground = self.state.current_session_id.as_ref() == Some(&session_id);
                self.request(RuntimeRequest::ListSessions);
                if is_foreground {
                    self.state.agents.selected_profile_id = Some(profile_id);
                    self.save_workspace_preferences();
                    self.request(RuntimeRequest::GetSessionSnapshot {
                        session_id: session_id.clone(),
                    });
                    if self.state.mode == UiMode::Agent {
                        self.close_sheet();
                    }
                }

                if self
                    .state
                    .sessions
                    .pending_submit
                    .as_ref()
                    .and_then(|pending| pending.session_id.as_ref())
                    == Some(&session_id)
                    && let Some(pending_submit) = self.state.sessions.pending_submit.take()
                {
                    self.dispatch_send_message(
                        session_id,
                        pending_submit.message,
                        pending_submit.model_id,
                        pending_submit.provider_id,
                        pending_submit.options,
                        types::SubmissionSource::Pending,
                    );
                }
            }
            RuntimeResponse::SetSessionModel {
                session_id,
                save_id,
                result,
            } => {
                self.handle_session_model_save(&session_id, save_id, result);
            }
            RuntimeResponse::SetSessionProfile {
                session_id,
                result: Err(err),
                ..
            } => {
                if self
                    .state
                    .sessions
                    .pending_submit
                    .as_ref()
                    .and_then(|pending| pending.session_id.as_ref())
                    == Some(&session_id)
                    && let Some(pending) = self.state.sessions.pending_submit.take()
                {
                    self.recover_session_message(pending.session_id, pending.message);
                }
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.state.turn.profile_lock_stale_after_terminal_event = false;
                    self.set_error(format!("Failed changing agent: {err}"));
                }
            }
            RuntimeResponse::PasteImage { request_id, result } => {
                self.finish_image_import(request_id, result);
            }
            RuntimeResponse::SendMessage { session_id, result } => {
                let Some(index) = self
                    .state
                    .sessions
                    .pending_messages
                    .iter()
                    .position(|pending| pending.session_id == session_id)
                else {
                    return;
                };
                let Some(pending) = self.state.sessions.pending_messages.remove(index) else {
                    return;
                };
                if let Err(err) = result {
                    self.recover_session_message(Some(session_id.clone()), pending.message);
                    self.request(RuntimeRequest::GetSessionSnapshot {
                        session_id: session_id.clone(),
                    });
                    if self.state.current_session_id.as_ref() != Some(&session_id) {
                        return;
                    }
                    self.state
                        .chat
                        .optimistic_messages
                        .retain(|message| Some(&message.local_id) != pending.local_id.as_ref());
                    self.state.chat.invalidate();
                    self.state.turn.is_streaming = false;
                    self.state.turn.profile_lock_stale_after_terminal_event = false;
                    self.set_error(format!("Send failed: {err}"));
                }
            }
            RuntimeResponse::SaveSettings(Ok(())) => {
                self.state.providers.settings_errors.clear();
                self.request(RuntimeRequest::ListModels);
            }
            RuntimeResponse::SaveSettings(Err(err)) => {
                self.state.providers.settings_errors = err
                    .violations
                    .iter()
                    .map(|violation| (violation.field.clone(), violation.message.clone()))
                    .collect();
                self.set_error(format!("Failed saving settings: {err}"));
            }
            RuntimeResponse::HistoryPage { session_id, result } => {
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    return;
                }
                match result {
                    Ok(page) => self.install_older_history(&session_id, page),
                    Err(err) => self.set_error(format!("Failed loading history: {err}")),
                }
            }
            RuntimeResponse::SessionSnapshot {
                session_id,
                model_save_id,
                result,
            } => match *result {
                Ok(snapshot) => {
                    self.observe_session_model_snapshot(&session_id, model_save_id, &snapshot);
                    self.session_snapshot_sequences
                        .insert(session_id.clone(), snapshot.event_sequence);
                    self.state.usage.accumulate_completed(&snapshot.history);
                    self.observe_session_activity_snapshot(&session_id, &snapshot);
                    self.update_costs(&session_id, snapshot.requests);
                    self.state.usage.cost_recovery_sessions.remove(&session_id);
                    if self.state.current_session_id.as_ref() == Some(&session_id) {
                        self.state.turn.timer = snapshot.turn_timer;
                        self.state.chat.tip_id = snapshot.session.tip_id.clone();
                        self.install_latest_history(
                            &session_id,
                            snapshot.history,
                            snapshot.older_history,
                        );
                        self.state.turn.context_usage = snapshot.context_usage;
                        if self
                            .state
                            .turn
                            .pending_script
                            .as_ref()
                            .map(|script| &script.execution_id)
                            != snapshot
                                .pending_script
                                .as_ref()
                                .map(|script| &script.execution_id)
                        {
                            self.state.turn.approval_scroll.set(0);
                            self.state.turn.approval_expanded = false;
                        }
                        self.state.turn.pending_script = snapshot.pending_script;
                        self.apply_agent_profiles_state(snapshot.profiles);
                        self.state.turn.is_streaming =
                            matches!(snapshot.activity, kraai_runtime::SessionActivity::Streaming);
                        self.state.turn.retry_until = snapshot.retry_wait_millis.and_then(|wait| {
                            std::time::Instant::now()
                                .checked_add(std::time::Duration::from_millis(wait))
                        });
                        if !matches!(
                            snapshot.activity,
                            kraai_runtime::SessionActivity::ExecutingScript
                        ) {
                            self.clear_running_scripts();
                        }
                        self.state.turn.script_phase = match snapshot.activity {
                            kraai_runtime::SessionActivity::AwaitingApproval => {
                                ScriptPhase::AwaitingApproval
                            }
                            kraai_runtime::SessionActivity::ExecutingScript => {
                                ScriptPhase::Executing
                            }
                            kraai_runtime::SessionActivity::Idle
                            | kraai_runtime::SessionActivity::Streaming => ScriptPhase::Idle,
                        };
                        self.state.turn.profile_locked = snapshot.session.profile_locked;
                        if let Some(existing) = self
                            .state
                            .sessions
                            .list
                            .iter_mut()
                            .find(|session| session.id == snapshot.session.id)
                        {
                            *existing = snapshot.session;
                        }
                        self.state.chat.invalidate();
                        self.reconcile_optimistic_messages();
                    }
                    self.flush_session_model_save(&session_id);
                }
                Err(error) => {
                    if self.state.current_session_id.as_ref() == Some(&session_id) {
                        self.set_error(format!("Failed loading session: {error}"));
                    }
                }
            },
            RuntimeResponse::UndoLastUserMessage { session_id, result } => {
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    return;
                }

                match result {
                    Ok(Some(message)) => {
                        self.restore_message_draft(message);
                        self.request_sync_for_session(&session_id);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        self.set_error(format!("Failed to undo: {err}"));
                    }
                }
            }
            RuntimeResponse::LoadSession {
                load_id,
                session_id,
                result,
            } => {
                let pending = self.state.sessions.pending_load.as_ref();
                if pending.is_none_or(|(pending_id, _)| *pending_id != load_id) {
                    if !matches!(result, Ok(true)) {
                        return;
                    }
                    if self.state.current_session_id.as_ref() == Some(&session_id) {
                        self.request_sync_for_session(&session_id);
                    } else if pending.is_none_or(|(_, pending)| *pending != session_id) {
                        self.request(RuntimeRequest::CloseSession { session_id });
                    }
                    return;
                }
                self.state.sessions.pending_load = None;
                match result {
                    Ok(true) => {
                        self.reset_chat_session(Some(session_id));
                        self.request_sync();
                    }
                    Ok(false) => {
                        self.set_error(String::from("Session not found"));
                        self.reopen_current_session();
                    }
                    Err(err) => {
                        self.set_error(format!("Failed to load session: {err}"));
                        self.reopen_current_session();
                    }
                }
            }
            RuntimeResponse::CloseSession(result) => {
                if let Err(err) = result {
                    self.set_error(format!("Failed to leave the session: {err}"));
                }
            }
            RuntimeResponse::Sessions(Ok(sessions)) => {
                self.replace_sessions(sessions);
                self.sync_current_session_profile_from_sessions();
                self.refresh_session_model_saves();
                if self.event_lag_session_resync_pending {
                    self.sync_current_session_streaming_from_sessions();
                    self.event_lag_session_resync_pending = false;
                }
                if self.state.usage.cost_recovery_list_pending {
                    self.state.usage.cost_recovery_list_pending = false;
                    self.state.usage.cost_recovery_sessions = self
                        .state
                        .sessions
                        .list
                        .iter()
                        .map(|session| session.id.clone())
                        .collect();
                    for session_id in self.state.usage.cost_recovery_sessions.clone() {
                        self.request_sync_for_session(&session_id);
                    }
                }
            }
            RuntimeResponse::Sessions(Err(err)) => {
                self.set_error(format!("Failed loading sessions: {err}"));
            }
            RuntimeResponse::UserInputHistory(Ok(history)) => {
                self.state.composer.history = history;
                self.reset_input_history_navigation();
            }
            RuntimeResponse::UserInputHistory(Err(err)) => {
                self.set_error(format!("Failed loading input history: {err}"));
            }
            RuntimeResponse::DeleteSession {
                session_id,
                result: Ok(()),
            } => {
                self.state.sessions.deleting.remove(&session_id);
                self.state.sessions.list.retain(|s| s.id != session_id);
                self.state
                    .sessions
                    .failed_messages
                    .remove(&Some(session_id.clone()));
                self.state.models.session_saves.remove(&session_id);
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.reset_chat_session(None);
                }
            }
            RuntimeResponse::DeleteSession {
                session_id,
                result: Err(err),
            } => {
                self.state.sessions.deleting.remove(&session_id);
                self.set_error(format!("Failed deleting session: {err}"));
            }
            RuntimeResponse::ApproveScript {
                session_id,
                execution_id,
                result: Ok(()),
            } => {
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    return;
                }
                if self
                    .state
                    .turn
                    .pending_script
                    .as_ref()
                    .is_some_and(|script| script.execution_id == execution_id)
                {
                    self.state.turn.pending_script = None;
                    self.state.turn.script_phase = ScriptPhase::Executing;
                    self.state.turn.profile_lock_stale_after_terminal_event = false;
                }
            }
            RuntimeResponse::ApproveScript {
                session_id,
                result: Err(err),
                ..
            } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.set_error(format!("Failed approving script: {err}"));
                }
            }
            RuntimeResponse::DenyScript {
                session_id,
                execution_id,
                result: Ok(()),
            } => {
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    return;
                }
                if self
                    .state
                    .turn
                    .pending_script
                    .as_ref()
                    .is_some_and(|script| script.execution_id == execution_id)
                {
                    self.state.turn.pending_script = None;
                    self.state.turn.script_phase = ScriptPhase::Executing;
                }
            }
            RuntimeResponse::DenyScript {
                session_id,
                result: Err(err),
                ..
            } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.set_error(format!("Failed denying script: {err}"));
                }
            }
            RuntimeResponse::CancelStream(Ok(_)) => {}
            RuntimeResponse::CancelStream(Err(err)) => {
                self.set_error(format!("Failed cancelling stream: {err}"));
            }
        }
    }
}
