use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures::FutureExt;
use kraai_agent::CompactionPreparation;
use kraai_types::{ModelSelection, SessionId};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::super::core::RuntimeCore;
use super::super::images::StoredImageResolver;
use super::super::stream_driver::auxiliary_usage_observer;
use super::actor::{Responder, SessionActor, SessionMessage, TurnState};
use crate::api::Event;
use crate::{RuntimeError, RuntimeResult};

pub(super) struct CompactionJob {
    pub(super) generation: u64,
    pub(super) cancel: CancellationToken,
    pub(super) cancel_waiters: Vec<Responder<bool>>,
    pub(super) response: Responder<bool>,
    pub(super) task: JoinHandle<()>,
}

impl CompactionJob {
    pub(super) fn answer(self, result: RuntimeResult<bool>) {
        let _ = self.response.send(result);
        for waiter in self.cancel_waiters {
            let _ = waiter.send(Ok(true));
        }
    }
}

pub(super) fn cancelled() -> RuntimeError {
    RuntimeError::conflict("Compaction was cancelled")
}

impl SessionActor {
    pub(super) async fn compact(&mut self, selection: ModelSelection, response: Responder<bool>) {
        if self.stopping {
            let _ = response.send(Err(RuntimeError::unavailable("Runtime is stopping")));
            return;
        }
        if self.runtime.event_tx.disconnecting(&self.session_id) {
            let _ = response.send(Err(RuntimeError::unavailable(
                "Runtime client disconnected",
            )));
            return;
        }
        let ready = async {
            if !matches!(self.state, TurnState::Idle)
                || self.catalog_wait.is_some()
                || self.runtime.agent_manager.is_turn_active(&self.session_id)
                || self
                    .runtime
                    .session_store
                    .has_queued_messages(&self.session_id)
                    .await?
            {
                return Err(RuntimeError::conflict(
                    "Cannot compact while the session has pending work",
                ));
            }
            Ok(self.ensure_lease().await?)
        }
        .await;
        if let Err(error) = ready {
            let _ = response.send(Err(error));
            return;
        }
        let generation = self.generation();
        let cancel = CancellationToken::new();
        let runtime = self.runtime.clone();
        let session_id = self.session_id.clone();
        let mailbox = self.mailbox();
        let token = cancel.clone();
        let task = self
            .runtime
            .stream_tasks
            .spawn(&self.session_id, async move {
                let result = tokio::select! {
                    biased;
                    () = token.cancelled() => Err(cancelled()),
                    result = AssertUnwindSafe(compact(&runtime, &session_id, selection)).catch_unwind() => {
                        result.unwrap_or_else(|_| {
                            Err(RuntimeError::internal("Compaction task panicked"))
                        })
                    }
                };
                runtime
                    .stream_tasks
                    .wait_auxiliary_session(&session_id)
                    .await;
                let _ = mailbox.send(SessionMessage::CompactionEnded { generation, result });
            });
        self.state = TurnState::Compacting(CompactionJob {
            generation,
            cancel,
            cancel_waiters: Vec::new(),
            response,
            task,
        });
    }

    pub(super) async fn compaction_ended(&mut self, generation: u64, result: RuntimeResult<bool>) {
        let job = match std::mem::replace(&mut self.state, TurnState::Idle) {
            TurnState::Compacting(job) if job.generation == generation => job,
            state @ (TurnState::Idle
            | TurnState::Preparing(_)
            | TurnState::Compacting(_)
            | TurnState::Streaming(_)
            | TurnState::AwaitingApproval(_)
            | TurnState::RunningScript(_)) => {
                self.state = state;
                return;
            }
        };
        self.finish_turn().await;
        job.answer(result);
        self.drain().await;
    }
}

async fn compact(
    runtime: &RuntimeCore,
    session_id: &SessionId,
    selection: ModelSelection,
) -> RuntimeResult<bool> {
    let CompactionPreparation {
        notifications,
        compaction,
    } = runtime
        .agent_manager
        .prepare_compaction(session_id, selection)
        .await?;
    if !notifications.is_empty() {
        runtime.send_event(Event::ContextStateChanged {
            session_id: session_id.clone(),
            notifications,
        });
    }
    let Some(pending) = compaction else {
        return Ok(false);
    };
    let compaction = pending
        .compaction
        .observe_usage(
            runtime.sessions.barrier(session_id),
            auxiliary_usage_observer(
                runtime.event_tx.clone(),
                session_id.clone(),
                runtime.stream_tasks.auxiliary_token(session_id),
            ),
        )
        .with_image_resolver(Arc::new(StoredImageResolver(
            runtime.agent_manager.image_store(),
        )));
    super::super::compaction::run(
        &runtime.event_tx,
        session_id,
        &compaction,
        &pending.request,
        &pending.providers,
        (&pending.selection.provider_id, &pending.selection.model_id),
    )
    .await
    .map_err(RuntimeError::internal)?;
    Ok(true)
}
