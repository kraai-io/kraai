use color_eyre::eyre::Result;

use super::super::script_execution::{CompletedScriptExecution, PendingScriptApproval};
use super::actor::{ActivityKind, SessionActor, TurnState};

impl SessionActor {
    pub(in crate::runtime) fn activity(&self) -> ActivityKind {
        self.state.kind()
    }

    pub(in crate::runtime) fn take_pending_approval(&mut self) -> Option<PendingScriptApproval> {
        match std::mem::replace(&mut self.state, TurnState::Idle) {
            TurnState::AwaitingApproval(pending) => Some(*pending),
            state @ (TurnState::Idle
            | TurnState::Preparing(_)
            | TurnState::Streaming(_)
            | TurnState::RunningScript(_)) => {
                self.state = state;
                None
            }
        }
    }

    pub(in crate::runtime) async fn finish_script(
        &mut self,
        completed: CompletedScriptExecution,
    ) -> Result<()> {
        self.finalize_script_turn(completed).await
    }
}

impl SessionActor {
    pub(in crate::runtime) fn begin_test_preparation(&mut self) {
        let generation = self.generation();
        self.state = TurnState::Preparing(super::actor::Preparation {
            generation,
            kind: super::actor::StreamKind::Initial,
            origin: super::actor::PreparationOrigin::Queue,
            intercepted: false,
            retried: false,
            cancel: None,
        });
    }

    pub(in crate::runtime) fn end_test_preparation(&mut self) {
        if let TurnState::Preparing(preparation) =
            std::mem::replace(&mut self.state, TurnState::Idle)
            && let Some(cancel) = preparation.cancel
        {
            let discarded = cancel.discarded;
            cancel.answer(Ok(discarded));
        }
    }

    pub(in crate::runtime) fn start_test_stream(
        &mut self,
        providers: kraai_provider_core::ProviderManager,
        request: kraai_agent::PendingStreamRequest,
    ) {
        self.start_stream(super::actor::StreamKind::Initial, providers, request);
    }

    pub(in crate::runtime) fn test_mailbox(
        &self,
    ) -> tokio::sync::mpsc::UnboundedSender<super::SessionMessage> {
        self.mailbox()
    }

    pub(in crate::runtime) async fn request_snapshot(
        &mut self,
    ) -> tokio::sync::oneshot::Receiver<crate::RuntimeResult<crate::SessionSnapshot>> {
        let (response, snapshot) = tokio::sync::oneshot::channel();
        self.snapshot(response).await;
        snapshot
    }

    pub(in crate::runtime) fn begin_test_script(
        &mut self,
    ) -> (u64, tokio_util::sync::CancellationToken) {
        let generation = self.generation();
        let cancel = tokio_util::sync::CancellationToken::new();
        self.state = TurnState::RunningScript(super::actor::ScriptJob {
            generation,
            cancel: cancel.clone(),
            cancel_waiters: Vec::new(),
        });
        (generation, cancel)
    }
}

impl SessionActor {
    pub(in crate::runtime) fn begin_test_catalog_wait(
        &mut self,
        message: kraai_types::MessageContent,
        selection: kraai_types::ModelSelection,
        cancel: tokio_util::sync::CancellationToken,
        response: super::actor::Responder<crate::SubmitMessageOutcome>,
    ) {
        let mailbox = self.mailbox();
        let cancelled = cancel.clone();
        let task = tokio::spawn(async move {
            cancelled.cancelled().await;
            let _ = mailbox.send(super::SessionMessage::CatalogReady);
        });
        self.catalog_wait = Some(super::actor::CatalogWait {
            message,
            selection,
            queue: false,
            cancel,
            response,
            task,
        });
    }

    pub(in crate::runtime) fn begin_test_preparation_after_catalog_wait(&mut self) {
        if let Some(wait) = self.catalog_wait.take() {
            wait.reject(super::actor::cancelled_before_start());
        }
        self.begin_test_preparation();
    }

    pub(in crate::runtime) fn deferred_messages(&self) -> usize {
        self.deferred.len()
    }
}
