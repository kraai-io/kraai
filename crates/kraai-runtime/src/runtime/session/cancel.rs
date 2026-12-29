use color_eyre::eyre::{Result, eyre};
use kraai_execution_types::{DomainError, ScriptExecutionStatus};
use kraai_persistence::SessionStore;
use kraai_types::SessionId;

use super::actor::{
    CancelRequest, Responder, SessionActor, SessionMessage, StreamJob, TurnState,
    cancelled_before_start,
};
use crate::api::Event;
use crate::{RuntimeError, RuntimeResult};

impl SessionActor {
    pub(in crate::runtime) async fn cancel(
        &mut self,
        discard_queue: bool,
        expected_lease: Option<i64>,
        response: Option<Responder<bool>>,
    ) {
        if let Some(expected) = expected_lease
            && !self
                .runtime
                .session_store
                .lease_token_matches(&self.session_id, expected)
        {
            answer(response, Ok(false));
            return;
        }
        let dropped = discard_queue && self.discard_held_sends();
        let discarded = match self.discard_queue(discard_queue).await {
            Ok(discarded) => discarded,
            Err(error) => {
                answer(response, Err(error));
                return;
            }
        };
        match std::mem::replace(&mut self.state, TurnState::Idle) {
            TurnState::AwaitingApproval(pending) => {
                let result = self
                    .end_pending_script(
                        *pending,
                        ScriptExecutionStatus::Cancelled,
                        "Script cancelled before approval",
                    )
                    .await;
                answer(response, result.map(|()| true));
            }
            state @ TurnState::RunningScript(_) => {
                self.state = state;
                self.cancel_running_script(response);
            }
            TurnState::Preparing(mut preparation) => {
                match &mut preparation.cancel {
                    Some(cancel) => cancel.merge(discarded, response),
                    None => preparation.cancel = Some(CancelRequest::new(discarded, response)),
                }
                self.state = TurnState::Preparing(preparation);
            }
            TurnState::Compacting(mut job) => {
                job.cancel.cancel();
                job.cancel_waiters.extend(response);
                self.state = TurnState::Compacting(job);
            }
            TurnState::Streaming(job) => {
                self.cancel_stream_job(job, CancelRequest::new(discarded, response))
                    .await;
            }
            TurnState::Idle => {
                let active = self.runtime.agent_manager.is_turn_active(&self.session_id);
                let cancelled = active || discarded;
                if cancelled {
                    self.finish_turn().await;
                    self.drain().await;
                }
                answer(response, Ok(cancelled || dropped));
            }
        }
    }

    fn discard_held_sends(&mut self) -> bool {
        let mut discarded = false;
        if let Some(wait) = self.catalog_wait.take() {
            wait.reject(cancelled_before_start());
            discarded = true;
        }
        for message in std::mem::take(&mut self.deferred) {
            if let SessionMessage::Send { response, .. } = message {
                let _ = response.send(Err(cancelled_before_start()));
                discarded = true;
            } else {
                self.deferred.push_back(message);
            }
        }
        discarded
    }

    async fn discard_queue(&self, discard: bool) -> Result<bool> {
        let store = &self.runtime.session_store;
        if !discard || !(store.exclusive() || store.owns_turn(&self.session_id).await?) {
            return Ok(false);
        }
        self.runtime
            .session_store
            .clear_queued_messages(&self.session_id)
            .await
    }

    pub(super) async fn cancel_stream_job(&mut self, job: StreamJob, cancel: CancelRequest) {
        // The stream keeps running until the cancellation is durable, so a failed save can be retried.
        let cancelled = match self
            .runtime
            .agent_manager
            .cancel_streaming_message(&job.message_id)
            .await
        {
            Ok(cancelled) => cancelled,
            Err(error) => {
                if matches!(
                    self.runtime.session_store.owns_turn(&self.session_id).await,
                    Ok(false)
                ) {
                    job.cancel.cancel();
                    self.runtime
                        .stream_tasks
                        .wait_session(&self.session_id)
                        .await;
                    self.finish_turn().await;
                    self.runtime.send_session_error(&self.session_id, error);
                    cancel.answer(Ok(true));
                } else {
                    self.state = TurnState::Streaming(job);
                    cancel.answer(Err(error.into()));
                }
                return;
            }
        };
        job.cancel.cancel();
        if cancelled.is_some() {
            self.runtime
                .stream_tasks
                .wait_session(&self.session_id)
                .await;
        }
        self.finish_turn().await;
        let Some(cancelled) = cancelled else {
            let discarded = cancel.discarded;
            cancel.answer(Ok(discarded));
            return;
        };
        self.runtime.send_event(Event::StreamCancelled {
            session_id: cancelled.session_id,
            message_id: cancelled.message_id.to_string(),
        });
        self.drain().await;
        cancel.answer(Ok(true));
    }

    pub(super) async fn delete(&mut self, response: Responder<()>) -> bool {
        let stopped = matches!(
            self.state,
            TurnState::Compacting(_) | TurnState::Streaming(_)
        );
        match std::mem::replace(&mut self.state, TurnState::Idle) {
            state @ (TurnState::RunningScript(_) | TurnState::AwaitingApproval(_)) => {
                self.state = state;
                let _ = response.send(Err(RuntimeError::conflict(format!(
                    "Cannot delete session {} while a script is active",
                    self.session_id
                ))));
                return false;
            }
            state @ TurnState::Preparing(_) => {
                self.state = state;
                self.deferred
                    .push_back(super::actor::SessionMessage::Delete { response });
                return false;
            }
            TurnState::Compacting(mut job) => {
                job.cancel.cancel();
                let _ = (&mut job.task).await;
                job.answer(Err(super::compact::cancelled()));
            }
            TurnState::Streaming(job) => {
                job.cancel.cancel();
                let _ = job.task.await;
            }
            TurnState::Idle => {}
        }
        self.runtime
            .stream_tasks
            .wait_session(&self.session_id)
            .await;
        let result = self.delete_stored().await;
        let deleted = result.is_ok();
        if !deleted && stopped {
            self.finish_turn().await;
        }
        let _ = response.send(result);
        deleted
    }

    async fn delete_stored(&self) -> RuntimeResult<()> {
        let mut output_sessions = self
            .runtime
            .session_store
            .get(&self.session_id)
            .await?
            .map_or_else(Vec::new, |session| session.forked_from);
        output_sessions.push(self.session_id.clone());
        self.runtime
            .agent_manager
            .delete_session(&self.session_id)
            .await?;
        self.runtime.release_turn(&self.session_id).await;
        self.runtime.observed_sessions.remove(&self.session_id);
        self.runtime.event_tx.forget_session(&self.session_id);
        self.remove_script_output(output_sessions).await;
        Ok(())
    }

    async fn remove_script_output(&self, sessions: Vec<SessionId>) {
        let abandoned = match self.runtime.session_store.abandoned(sessions).await {
            Ok(abandoned) => abandoned,
            Err(error) => {
                tracing::warn!(session_id = %self.session_id, %error, "Failed to find unused script output");
                return;
            }
        };
        for session in abandoned {
            let output_dir = self.runtime.config.script_output_dir(&session);
            if let Err(error) = kraai_io::fs::remove_dir_all_durable_async(&output_dir).await {
                tracing::warn!("Failed to remove script output of session {session}: {error}");
            }
        }
    }

    pub(super) async fn set_mcp_servers(&mut self, config: kraai_mcp::McpConfig) -> Result<()> {
        if !matches!(self.state, TurnState::Idle)
            || self
                .runtime
                .session_store
                .has_queued_messages(&self.session_id)
                .await?
        {
            return Err(eyre!(DomainError::conflict(
                "Cannot change MCP servers while the session has pending work"
            )));
        }
        let environment = self.runtime.event_tx.client_environment(&self.session_id);
        let previous = self
            .runtime
            .agent_manager
            .replace_session_mcp_servers(&self.session_id, config, environment)
            .await?;
        if let Some(previous) = previous {
            previous.shutdown().await;
        }
        Ok(())
    }
}

fn answer(response: Option<Responder<bool>>, result: Result<bool>) {
    if let Some(response) = response {
        let _ = response.send(result.map_err(RuntimeError::from));
    }
}
