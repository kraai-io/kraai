use color_eyre::eyre::Result;
use kraai_agent::PendingStreamRequest;
use kraai_persistence::{QueuedEntry, QueuedMessage};
use kraai_types::{MessageContent, ModelSelection};
use tokio_util::sync::CancellationToken;

use super::actor::{
    CatalogWait, Preparation, PreparationOrigin, Responder, SessionActor, SessionMessage,
    StreamKind, TurnState,
};
use crate::api::Event;
use crate::{RuntimeError, RuntimeResult, SubmitMessageOutcome};

enum PrepareRequest {
    Start {
        message: MessageContent,
        selection: ModelSelection,
    },
    Queue {
        entries: Vec<QueuedEntry>,
        selection: ModelSelection,
    },
    Continuation,
}

impl SessionActor {
    pub(in crate::runtime) async fn send(
        &mut self,
        message: MessageContent,
        selection: ModelSelection,
        queue: bool,
        cancel: CancellationToken,
        response: Responder<SubmitMessageOutcome>,
    ) {
        if self.stopping {
            let _ = response.send(Err(RuntimeError::unavailable("Runtime is stopping")));
            return;
        }
        if cancel.is_cancelled() {
            let _ = response.send(Err(super::actor::cancelled_before_start()));
            return;
        }
        let providers = self.runtime.agent_manager.cloned_provider_manager();
        if !providers.model_catalog_is_ready() {
            let mailbox = self.mailbox();
            let cancelled = cancel.clone();
            let task = tokio::spawn(async move {
                tokio::select! {
                    () = providers.model_catalog_ready() => {}
                    () = cancelled.cancelled() => {}
                }
                let _ = mailbox.send(SessionMessage::CatalogReady);
            });
            self.catalog_wait = Some(CatalogWait {
                message,
                selection,
                queue,
                cancel,
                response,
                task,
            });
            return;
        }
        if let Err(error) = self.validate_submission(&message, &selection).await {
            let _ = response.send(Err(error));
            return;
        }
        let busy = !matches!(self.state, TurnState::Idle)
            || self.runtime.agent_manager.is_turn_active(&self.session_id);
        let queued = match self
            .runtime
            .session_store
            .has_queued_messages(&self.session_id)
            .await
        {
            Ok(queued) => queued,
            Err(error) => {
                let _ = response.send(Err(RuntimeError::from(error)));
                return;
            }
        };
        if (busy || queued) && !queue {
            let _ = response.send(Err(RuntimeError::conflict(
                "Session is running a turn or has queued messages",
            )));
            return;
        }
        if busy || queued {
            let position = async {
                self.ensure_lease().await?;
                self.runtime
                    .session_store
                    .enqueue_message(
                        &self.session_id,
                        &QueuedMessage {
                            content: message,
                            selection,
                        },
                    )
                    .await
            }
            .await;
            match position {
                Ok(position) => {
                    self.runtime.event_tx.clear_outcome(&self.session_id);
                    if !busy {
                        self.drain().await;
                        self.publish_state();
                    }
                    let _ = response.send(Ok(SubmitMessageOutcome::Queued { position }));
                }
                Err(error) => {
                    let _ = response.send(Err(RuntimeError::from(error)));
                }
            }
            return;
        }
        if let Err(error) = self.ensure_lease().await {
            let _ = response.send(Err(RuntimeError::from(error)));
            return;
        }
        self.runtime.event_tx.clear_outcome(&self.session_id);
        self.begin_preparation(
            StreamKind::Initial,
            PreparationOrigin::Send(response),
            PrepareRequest::Start { message, selection },
            false,
            false,
        );
    }

    pub(super) async fn catalog_ready(&mut self) {
        let Some(CatalogWait {
            message,
            selection,
            queue,
            cancel,
            response,
            ..
        }) = self.catalog_wait.take()
        else {
            return;
        };
        self.send(message, selection, queue, cancel, response).await;
    }

    async fn validate_selection(&self, selection: &ModelSelection) -> RuntimeResult<()> {
        self.runtime
            .agent_manager
            .validate_model_options(
                &selection.provider_id,
                &selection.model_id,
                &selection.options,
                true,
            )
            .await
            .map_err(RuntimeError::from)
    }

    async fn validate_submission(
        &self,
        message: &MessageContent,
        selection: &ModelSelection,
    ) -> RuntimeResult<()> {
        self.validate_selection(selection).await?;
        if message.images().count() > kraai_execution_types::image::MAX_IMAGE_ATTACHMENTS {
            return Err(RuntimeError::invalid_argument("Too many image attachments"));
        }
        if message
            .images()
            .try_fold(0u64, |total, image| total.checked_add(image.byte_length))
            .is_none_or(|total| total > kraai_execution_types::image::MAX_IMAGE_ATTACHMENT_BYTES)
        {
            return Err(RuntimeError::invalid_argument(
                "Image attachments exceed the request byte limit",
            ));
        }
        for image in message.images() {
            self.runtime
                .image_store
                .read(image)
                .await
                .map_err(RuntimeError::internal)?;
        }
        Ok(())
    }

    async fn start_continuation(&mut self, retried: bool) {
        let prepared = async {
            let queued = self
                .runtime
                .session_store
                .queued_messages(&self.session_id)
                .await?;
            self.ensure_lease().await?;
            Ok::<_, color_eyre::Report>(queued)
        }
        .await;
        let queued = match prepared {
            Ok(queued) => queued,
            Err(error) => {
                self.finish_turn().await;
                self.runtime.send_event(Event::ContinuationFailed {
                    session_id: self.session_id.clone(),
                    error: format!("{error:#}"),
                });
                return;
            }
        };
        let intercepted = !queued.is_empty();
        let request = match queued.last().map(|entry| entry.message.selection.clone()) {
            Some(selection) => PrepareRequest::Queue {
                entries: queued,
                selection,
            },
            None => PrepareRequest::Continuation,
        };
        self.begin_preparation(
            StreamKind::Continuation,
            PreparationOrigin::Continue,
            request,
            intercepted,
            retried,
        );
    }

    pub(in crate::runtime) async fn continue_turn(&mut self) {
        if self.stopping {
            return;
        }
        self.start_continuation(false).await;
    }

    pub(in crate::runtime) async fn drain(&mut self) {
        if self.stopping
            || !matches!(self.state, TurnState::Idle)
            || self.runtime.agent_manager.is_turn_active(&self.session_id)
        {
            return;
        }
        let queued = match self
            .runtime
            .session_store
            .queued_messages(&self.session_id)
            .await
        {
            Ok(queued) => queued,
            Err(error) => {
                self.runtime
                    .send_session_report_error(&self.session_id, error);
                return;
            }
        };
        let Some(selection) = queued.last().map(|entry| entry.message.selection.clone()) else {
            return;
        };
        if let Err(error) = self.ensure_lease().await {
            self.runtime
                .send_session_report_error(&self.session_id, error);
            return;
        }
        self.begin_preparation(
            StreamKind::Initial,
            PreparationOrigin::Queue,
            PrepareRequest::Queue {
                entries: queued,
                selection,
            },
            false,
            false,
        );
    }

    pub(super) async fn ensure_lease(&self) -> Result<()> {
        if self
            .runtime
            .session_store
            .owns_turn(&self.session_id)
            .await?
        {
            return Ok(());
        }
        self.runtime
            .session_store
            .claim_turn(&self.session_id)
            .await?;
        if let Err(error) = self
            .runtime
            .recover_session_executions(&self.session_id)
            .await
        {
            self.runtime.release_turn(&self.session_id).await;
            return Err(error);
        }
        Ok(())
    }

    fn begin_preparation(
        &mut self,
        kind: StreamKind,
        origin: PreparationOrigin,
        request: PrepareRequest,
        intercepted: bool,
        retried: bool,
    ) {
        if self.runtime.event_tx.disconnecting(&self.session_id) {
            origin.fail(RuntimeError::unavailable("Runtime client disconnected"));
            return;
        }
        let generation = self.generation();
        let agent = self.runtime.agent_manager.clone();
        let session_id = self.session_id.clone();
        let mailbox = self.mailbox();
        self.runtime
            .stream_tasks
            .spawn(&self.session_id, async move {
                let outcome = match request {
                    PrepareRequest::Start { message, selection } => agent
                        .prepare_start_stream(
                            &session_id,
                            message,
                            selection.model_id,
                            selection.provider_id,
                            selection.options,
                        )
                        .await
                        .map(Some),
                    PrepareRequest::Queue { entries, selection } => {
                        agent
                            .prepare_queued_stream(&session_id, entries, selection)
                            .await
                    }
                    PrepareRequest::Continuation => {
                        agent.prepare_continuation_stream(&session_id).await
                    }
                };
                let _ = mailbox.send(SessionMessage::Prepared {
                    generation,
                    outcome: outcome.map(|request| request.map(Box::new)),
                });
            });
        self.state = TurnState::Preparing(Preparation {
            generation,
            kind,
            origin,
            intercepted,
            retried,
            cancel: None,
        });
    }

    pub(super) async fn prepared(
        &mut self,
        generation: u64,
        outcome: kraai_agent::AgentResult<Option<Box<PendingStreamRequest>>>,
    ) {
        let preparation = match std::mem::replace(&mut self.state, TurnState::Idle) {
            TurnState::Preparing(preparation) if preparation.generation == generation => {
                preparation
            }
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
        let Preparation {
            kind,
            origin,
            intercepted,
            retried,
            cancel,
            ..
        } = preparation;
        match outcome {
            Ok(Some(request))
                if !self.stopping && !self.runtime.event_tx.disconnecting(&self.session_id) =>
            {
                let message_id = request.message_id.to_string();
                self.start_stream(kind, *request);
                origin.started(message_id);
                if let Some(cancel) = cancel
                    && let TurnState::Streaming(job) =
                        std::mem::replace(&mut self.state, TurnState::Idle)
                {
                    self.cancel_stream_job(job, cancel).await;
                }
            }
            Ok(Some(_)) => {
                origin.fail(RuntimeError::unavailable("Runtime is stopping"));
                if let Some(cancel) = cancel {
                    cancel.answer(Ok(true));
                }
            }
            Ok(None) => {
                self.finish_turn().await;
                origin.nothing_started();
                if let Some(cancel) = cancel {
                    let discarded = cancel.discarded;
                    cancel.answer(Ok(discarded));
                }
            }
            Err(error) => {
                if let Some(cancel) = cancel {
                    self.finish_turn().await;
                    origin.fail(RuntimeError::from(error));
                    cancel.answer(Ok(true));
                    return;
                }
                match origin {
                    PreparationOrigin::Continue if intercepted && !retried && !self.stopping => {
                        self.start_continuation(true).await;
                    }
                    PreparationOrigin::Continue => {
                        self.finish_turn().await;
                        if !intercepted {
                            self.drain().await;
                        }
                        self.runtime.send_event(Event::ContinuationFailed {
                            session_id: self.session_id.clone(),
                            error: error.to_string(),
                        });
                    }
                    PreparationOrigin::Send(response) => {
                        self.finish_turn().await;
                        let _ = response.send(Err(RuntimeError::from(error)));
                    }
                    PreparationOrigin::Queue => {
                        self.finish_turn().await;
                        self.runtime
                            .send_session_report_error(&self.session_id, error);
                    }
                }
            }
        }
    }
}

impl PreparationOrigin {
    fn started(self, message_id: String) {
        match self {
            Self::Send(response) => {
                let _ = response.send(Ok(SubmitMessageOutcome::Started { message_id }));
            }
            Self::Continue | Self::Queue => {}
        }
    }

    fn nothing_started(self) {
        match self {
            Self::Send(response) => {
                let _ = response.send(Err(RuntimeError::internal(
                    "Failed to prepare a new message stream",
                )));
            }
            Self::Continue | Self::Queue => {}
        }
    }

    fn fail(self, error: RuntimeError) {
        match self {
            Self::Send(response) => {
                let _ = response.send(Err(error));
            }
            Self::Continue | Self::Queue => {}
        }
    }
}

impl super::actor::CancelRequest {
    pub(super) fn new(discarded: bool, response: Option<Responder<bool>>) -> Self {
        Self {
            discarded,
            waiters: response.into_iter().collect(),
        }
    }

    pub(super) fn merge(&mut self, discarded: bool, response: Option<Responder<bool>>) {
        self.discarded |= discarded;
        self.waiters.extend(response);
    }

    pub(super) fn answer(self, result: RuntimeResult<bool>) {
        for waiter in self.waiters {
            let _ = waiter.send(result.clone());
        }
    }
}
