use super::auth::{map_provider_auth_status, pending_auth_target};
use super::types::{ProvidersView, RunningScript, RuntimeRequest, ScriptPhase, UiMode};
use super::{App, INPUT_HISTORY_LIMIT, StartupSync};
use kraai_runtime::Event;
use kraai_types::MessageId;
use std::time::{Duration, Instant};

impl App {
    pub(super) fn handle_runtime_event(&mut self, event: Event) {
        self.apply_runtime_event(event, true);
    }

    pub(super) fn apply_runtime_event(&mut self, event: Event, apply_state: bool) {
        if !apply_state
            && !matches!(
                &event,
                Event::SessionError { .. }
                    | Event::StreamStart { .. }
                    | Event::ItemStarted { .. }
                    | Event::ItemDelta { .. }
                    | Event::StreamRestarted { .. }
                    | Event::StreamComplete { .. }
                    | Event::StreamError { .. }
                    | Event::ContinuationFailed { .. }
                    | Event::ScriptApprovalRequested { .. }
                    | Event::ScriptStarted { .. }
                    | Event::ScriptOutputTail { .. }
            )
        {
            return;
        }

        match event {
            Event::TurnCompleted { session_id } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.clear_running_scripts();
                }
                self.request(RuntimeRequest::GetSessionSnapshot { session_id });
            }
            Event::ScriptPrepared { .. } => {}
            Event::ScriptStarted {
                session_id,
                call_id,
                timeout_millis,
            } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    let started = Instant::now();
                    self.state.turn.running_scripts.insert(
                        call_id,
                        RunningScript {
                            started,
                            timeout: Duration::from_millis(timeout_millis),
                            tail: Vec::new(),
                        },
                    );
                    self.state.turn.script_clock = Some(started);
                    self.state.chat.invalidate_cards();
                }
            }
            Event::ScriptOutputTail {
                session_id,
                call_id,
                lines,
            } => {
                if self.state.current_session_id.as_ref() == Some(&session_id)
                    && let Some(script) = self.state.turn.running_scripts.get_mut(&call_id)
                {
                    script.tail = lines;
                    self.state.chat.invalidate_cards();
                }
            }
            Event::RequestUsageUpdated {
                session_id,
                request,
            } => {
                self.update_costs(
                    &session_id,
                    std::collections::BTreeMap::from([(request.message_id.clone(), *request)]),
                );
            }
            Event::TurnTimingChanged { session_id, timer } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    let now = Instant::now();
                    if timer.elapsed(now).is_some() {
                        self.state.feedback.completion_until = None;
                        self.state.turn.cancelled = false;
                    } else if self.state.turn.timer.elapsed(now).is_some()
                        && timer.last_duration().is_some()
                    {
                        self.state.feedback.completion_until = Some(now + Duration::from_secs(1));
                    }
                    self.state.turn.timer = timer;
                }
            }
            Event::ModelsUpdated => {
                if self.startup_sync != StartupSync::WaitingForRuntime {
                    self.request(RuntimeRequest::ListModels);
                }
            }
            Event::ConfigLoaded => {
                self.state.config_loaded = true;
                if self.startup_sync != StartupSync::WaitingForRuntime {
                    self.request_sync();
                }
            }
            Event::ServiceError { error } => {
                self.set_error(format!("Runtime error: {error}"));
            }
            Event::SessionError { session_id, error } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.set_error(format!("Session error: {error}"));
                    self.request_sync_for_session(&session_id);
                } else {
                    self.refresh_sessions_if_needed();
                }
            }
            Event::StreamStart { session_id, .. } => {
                self.mark_session_model_active(&session_id);
                self.refresh_sessions_if_needed();
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    return;
                }
                if !apply_state {
                    return;
                }
                self.state.turn.is_streaming = true;
                self.state.turn.retry_until = None;
                self.state.turn.profile_locked = true;
                self.state.turn.script_phase = ScriptPhase::Idle;
                self.state.turn.profile_lock_stale_after_terminal_event = false;
                self.last_statusline_animation_tick = None;
            }
            Event::ItemStarted {
                session_id,
                message_id,
                item_index,
                item,
            } => {
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    return;
                }
                if !apply_state {
                    return;
                }
                if !self.apply_item_started(&message_id, item_index, item) {
                    self.request_sync_for_session(&session_id);
                }
            }
            Event::ItemDelta {
                session_id,
                message_id,
                item_index,
                delta,
            } => {
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    return;
                }
                if apply_state && !self.apply_item_delta(&message_id, item_index, &delta) {
                    self.request_sync_for_session(&session_id);
                }
            }
            Event::ReasoningDelta { .. } => {}
            Event::MessageUpserted {
                session_id,
                message,
            } => {
                if matches!(message.content, kraai_types::ConversationItem::User { .. }) {
                    self.request(RuntimeRequest::ListUserInputHistory {
                        limit: INPUT_HISTORY_LIMIT,
                    });
                }
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.upsert_message(*message);
                }
            }
            Event::MessagesRemoved {
                session_id,
                message_ids,
            } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.remove_messages(&message_ids);
                }
            }
            Event::SessionStateChanged {
                session_id,
                activity,
                ..
            } => {
                self.refresh_sessions_if_needed();
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.state.turn.is_streaming =
                        activity == kraai_runtime::SessionActivity::Streaming;
                    self.state.turn.script_phase = match activity {
                        kraai_runtime::SessionActivity::AwaitingApproval => {
                            ScriptPhase::AwaitingApproval
                        }
                        kraai_runtime::SessionActivity::ExecutingScript => ScriptPhase::Executing,
                        kraai_runtime::SessionActivity::Idle
                        | kraai_runtime::SessionActivity::Streaming => ScriptPhase::Idle,
                    };
                }
            }
            Event::StreamComplete {
                session_id,
                message_id,
            } => {
                let message_id = MessageId::new(message_id);
                self.state.usage.mark_completed(message_id);
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    if apply_state {
                        self.state.turn.is_streaming = false;
                        self.state.turn.retry_until = None;
                        self.last_statusline_animation_tick = None;
                    }
                    self.request_sync_for_session(&session_id);
                }
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    self.request_sync_for_session(&session_id);
                }
                self.refresh_sessions_if_needed();
            }
            Event::StreamError {
                session_id, error, ..
            } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    if apply_state {
                        self.state.turn.is_streaming = false;
                        self.state.turn.retry_until = None;
                        self.last_statusline_animation_tick = None;
                        self.state.turn.profile_lock_stale_after_terminal_event =
                            self.state.turn.profile_locked;
                    }
                    self.set_error(format!("Stream error: {error}"));
                    self.request_sync_for_session(&session_id);
                }
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    self.request_sync_for_session(&session_id);
                }
                self.refresh_sessions_if_needed();
            }
            Event::StreamCancelled { session_id, .. } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.state.turn.is_streaming = false;
                    self.state.turn.retry_until = None;
                    self.last_statusline_animation_tick = None;
                    self.state.turn.profile_lock_stale_after_terminal_event =
                        self.state.turn.profile_locked;
                    self.state.feedback.completion_until = None;
                    self.state.turn.cancelled = true;
                    self.request_sync_for_session(&session_id);
                }
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    self.request_sync_for_session(&session_id);
                }
                self.refresh_sessions_if_needed();
            }
            Event::StreamRestarted {
                session_id,
                message_id,
                ..
            } => {
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    return;
                }
                if apply_state {
                    self.discard_streamed_content(&message_id);
                }
            }
            Event::ProviderRetryScheduled {
                session_id,
                delay_seconds,
                ..
            } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.state.turn.retry_until =
                        Instant::now().checked_add(Duration::from_secs(delay_seconds));
                    self.state.turn.profile_lock_stale_after_terminal_event = false;
                }
            }
            Event::ContextStateChanged { .. } | Event::ContextCompactionChanged { .. } => {}
            Event::ContinuationFailed { session_id, error } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    if apply_state {
                        self.state.turn.is_streaming = false;
                        self.state.turn.retry_until = None;
                        self.last_statusline_animation_tick = None;
                        self.state.turn.profile_lock_stale_after_terminal_event =
                            self.state.turn.profile_locked;
                    }
                    self.set_error(format!("Continuation failed: {error}"));
                    self.request_sync_for_session(&session_id);
                } else {
                    self.refresh_sessions_if_needed();
                }
            }
            Event::HistoryUpdated { session_id } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    self.request_sync_for_session(&session_id);
                } else {
                    if self.state.models.session_saves.contains_key(&session_id)
                        || self
                            .state
                            .usage
                            .cost_recovery_sessions
                            .contains(&session_id)
                    {
                        self.request_sync_for_session(&session_id);
                    }
                    self.refresh_sessions_if_needed();
                }
            }
            Event::ProviderAuthUpdated { status } => {
                let status = map_provider_auth_status(status);
                let settled = pending_auth_target(&status).is_none();
                if self.apply_provider_auth_status(status)
                    && self.state.mode == UiMode::Providers
                    && self.state.providers.view == ProvidersView::Provider
                    && settled
                {
                    self.provider_feedback("Sign-in updated");
                }
            }
            Event::McpAuthUpdated { status } => {
                self.apply_mcp_auth_status(status);
            }
            Event::ScriptApprovalRequested { session_id, script } => {
                if self.state.current_session_id.as_ref() != Some(&session_id) {
                    self.refresh_sessions_if_needed();
                    return;
                }
                if !apply_state {
                    return;
                }
                self.state.turn.pending_script = Some(script);
                self.enter_script_decision_phase();
            }
            Event::ScriptResultReady {
                session_id,
                call_id,
                ..
            } => {
                if self.state.current_session_id.as_ref() == Some(&session_id) {
                    if self.state.turn.running_scripts.remove(&call_id).is_some() {
                        self.state.chat.invalidate_cards();
                    }
                    self.state.turn.pending_script = None;
                    self.state.turn.script_phase = ScriptPhase::Idle;
                    self.state.turn.profile_lock_stale_after_terminal_event = false;
                } else {
                    self.refresh_sessions_if_needed();
                }
            }
        }
    }
}
