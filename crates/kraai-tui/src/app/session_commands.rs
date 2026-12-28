use super::commands::is_known_slash_command;
use super::types::{PendingSubmit, RuntimeRequest, ScriptPhase};
use super::workspace_preferences::WorkspacePreferences;
use super::{App, RuntimeRequestDelivery};
use super::{draft_images, types, workspace_preferences};
use kraai_runtime::AgentProfilesState;

impl App {
    pub(super) fn handle_submit(&mut self) {
        let raw_input = self.state.composer.text.trim().to_string();
        if raw_input.is_empty() && self.state.composer.images.len() == 0 {
            return;
        }

        let command_popup_dismissed = self.state.composer.command_popup_dismissed;
        self.state.composer.command_popup_dismissed = false;

        if self.state.composer.images.len() == 0
            && !command_popup_dismissed
            && let Some(command) = raw_input.strip_prefix('/')
            && is_known_slash_command(command)
        {
            self.handle_command(command.trim());
            return;
        }

        self.submit_message(raw_input);
    }

    pub(super) fn submit_message(&mut self, raw_input: String) {
        if self.state.composer.images.pending() {
            return;
        }
        if raw_input.trim().is_empty() && self.state.composer.images.len() == 0 {
            return;
        }

        let Some((model_id, provider_id)) = self.submission_model() else {
            return;
        };

        let is_queueing = self.state.turn.is_streaming
            || self.state.turn.script_phase == ScriptPhase::Executing
            || self.state.turn.pending_script.is_some();

        let message = self.compose_message(&raw_input);
        if message.images().count() > kraai_execution_types::image::MAX_IMAGE_ATTACHMENTS {
            return;
        }

        self.submit_content(
            message,
            model_id,
            provider_id,
            types::SubmissionSource::Composer {
                queued: is_queueing,
            },
        );
    }

    fn submit_content(
        &mut self,
        message: kraai_types::MessageContent,
        model_id: String,
        provider_id: String,
        source: types::SubmissionSource,
    ) {
        if let Some(session_id) = self.state.current_session_id.clone() {
            self.dispatch_send_message(
                session_id,
                message,
                model_id,
                provider_id,
                self.state.models.selected_options.clone(),
                source,
            );
            return;
        }

        if self.state.sessions.pending_submit.is_some() {
            return;
        }

        let creation_id = self.state.sessions.next_creation_id;
        self.state.sessions.next_creation_id = creation_id.wrapping_add(1);
        if self.request(RuntimeRequest::CreateSession {
            creation_id,
            profile_id: self.state.agents.selected_profile_id.clone(),
        }) == RuntimeRequestDelivery::Disconnected
        {
            if matches!(source, types::SubmissionSource::Pending) {
                self.recover_message_draft(message);
            }
            return;
        }
        self.state.sessions.pending_submit = Some(PendingSubmit {
            creation_id,
            session_id: None,
            message,
            model_id,
            provider_id,
            options: self.state.models.selected_options.clone(),
        });
        if matches!(source, types::SubmissionSource::Composer { .. }) {
            self.clear_message_draft();
        }
    }

    fn submission_model(&mut self) -> Option<(String, String)> {
        if !self.state.config_loaded {
            self.set_error(String::from("Config not loaded yet"));
            return None;
        }

        let Some(provider_id) = self.state.models.selected_provider_id.clone() else {
            self.set_error(String::from("No provider selected. Use /model"));
            return None;
        };
        let Some(model_id) = self.state.models.selected_model_id.clone() else {
            self.set_error(String::from("No model selected. Use /model"));
            return None;
        };
        if self.state.agents.selected_profile_id.is_none() {
            self.set_error(String::from("No agent selected. Use /agent"));
            return None;
        }

        if let Some(model) = self.state.selected_model()
            && let Err(errors) = kraai_types::validate_model_options(
                &model.options,
                &self.state.models.selected_options,
            )
        {
            let message = errors
                .into_iter()
                .map(|error| format!("{}: {}", error.option, error.message))
                .collect::<Vec<_>>()
                .join("; ");
            self.set_error(format!("Choose model options in /model: {message}"));
            return None;
        }
        Some((model_id, provider_id))
    }

    pub(super) fn handle_command(&mut self, command_line: &str) {
        let mut parts = command_line.split_whitespace();
        let Some(command) = parts.next() else {
            return;
        };

        match command {
            "quit" => {
                self.state.exit = true;
            }
            "model" => {
                self.set_input_text(String::new());
                self.open_model_sheet(parts.collect::<Vec<_>>().join(" "));
            }
            "error" => {
                self.set_input_text(String::new());
                self.open_error();
            }
            "agent" => {
                self.set_input_text(String::new());
                self.open_agent_sheet();
            }
            "providers" => {
                self.set_input_text(String::new());
                self.open_providers_sheet();
            }
            "mcp" => {
                self.set_input_text(String::new());
                self.open_mcp_sheet();
            }
            "sessions" => {
                self.set_input_text(String::new());
                self.open_sessions_sheet();
            }
            "new" => {
                self.start_new_chat();
            }
            "undo" => {
                let Some(session_id) = self.state.current_session_id.clone() else {
                    return;
                };
                if self.state.turn.blocks_user_commands() {
                    return;
                }
                self.request(RuntimeRequest::UndoLastUserMessage { session_id });
            }
            _ => {}
        }
    }

    pub(super) fn ensure_selected_model(&mut self) {
        if self.state.models.selected_model_id.is_some() {
            return;
        }
        let previous_provider_id = self.state.models.selected_provider_id.clone();
        let selection = match previous_provider_id.as_ref() {
            Some(provider_id) => self
                .state
                .models
                .by_provider
                .get(provider_id)
                .and_then(|models| models.first())
                .map(|model| (provider_id, model)),
            None => self
                .state
                .models
                .by_provider
                .iter()
                .filter_map(|(provider, models)| models.first().map(|model| (provider, model)))
                .min_by(|(left, _), (right, _)| left.cmp(right)),
        };
        let Some((provider_id, model)) = selection else {
            return;
        };
        self.state.models.selected_provider_id = Some(provider_id.clone());
        self.state.models.selected_model_id = Some(model.id.clone());
        self.save_workspace_preferences_if_model_changed(previous_provider_id, None);
    }

    pub(super) fn set_input_text(&mut self, text: String) {
        self.reset_input_history_navigation();
        self.state.composer.command_filter = None;
        self.state.composer.images = draft_images::DraftImages::default();
        self.state.composer.text = text;
        self.state.composer.cursor = self.state.composer.text.len();
    }

    pub(super) fn maybe_send_startup_message(&mut self) {
        if self.startup_options.message.is_none()
            || !self.state.config_loaded
            || self.state.sessions.pending_submit.is_some()
            || self.state.turn.is_streaming
        {
            return;
        }

        if self.state.models.selected_provider_id.is_none()
            || self.state.models.selected_model_id.is_none()
            || self.state.agents.selected_profile_id.is_none()
        {
            return;
        }

        let Some((model_id, provider_id)) = self.submission_model() else {
            return;
        };
        if let Some(message) = self.startup_options.message.take()
            && !message.trim().is_empty()
        {
            self.submit_content(
                message.into(),
                model_id,
                provider_id,
                types::SubmissionSource::Pending,
            );
        }
    }

    pub(super) fn save_workspace_preferences(&mut self) {
        if !self.persist_workspace_preferences {
            return;
        }
        let preferences = WorkspacePreferences {
            provider_id: self.state.models.selected_provider_id.clone(),
            model_id: self.state.models.selected_model_id.clone(),
            agent_profile_id: self.state.agents.selected_profile_id.clone(),
            model_options: self.state.models.remembered_options.clone(),
        };

        if let Err(error) = workspace_preferences::save_for_current_workspace(&preferences) {
            tracing::warn!("Failed to save workspace preferences: {error}");
        }
    }

    fn save_workspace_preferences_if_model_changed(
        &mut self,
        previous_provider_id: Option<String>,
        previous_model_id: Option<String>,
    ) {
        if previous_provider_id != self.state.models.selected_provider_id
            || previous_model_id != self.state.models.selected_model_id
        {
            self.reconcile_model_options();
            self.save_workspace_preferences();
        }
    }

    pub(super) fn apply_agent_profiles_state(&mut self, state: AgentProfilesState) {
        self.state.agents.profiles = state.profiles;
        self.state.agents.warnings = state.warnings;
        self.state.agents.selected_profile_id = state.selected_profile_id;
        self.state.turn.profile_locked = state.profile_locked;
        self.state.turn.profile_lock_stale_after_terminal_event = false;
        self.state.highlight_selected_agent();
    }

    pub(super) fn sync_current_session_profile_from_sessions(&mut self) {
        let Some(session_id) = self.state.current_session_id.as_ref() else {
            self.state.turn.profile_locked = false;
            return;
        };
        if let Some(session) = self
            .state
            .sessions
            .list
            .iter()
            .find(|session| &session.id == session_id)
        {
            self.state.agents.selected_profile_id = session.selected_profile_id.clone();
            self.state.turn.profile_locked = session.profile_locked;
        }
    }

    pub(super) fn sync_current_session_streaming_from_sessions(&mut self) {
        let Some(session_id) = self.state.current_session_id.as_ref() else {
            self.state.turn.is_streaming = false;
            return;
        };
        if let Some(session) = self
            .state
            .sessions
            .list
            .iter()
            .find(|session| &session.id == session_id)
        {
            self.state.turn.is_streaming = session.is_streaming;
        }
    }
}
