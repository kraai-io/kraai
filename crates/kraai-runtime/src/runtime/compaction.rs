use kraai_agent::{CompactionOutcome, ContextCompaction};
use kraai_provider_core::{ProviderManager, ProviderRequest};
use kraai_types::{ModelId, ProviderId, SessionId};

use super::core::emit_event;
use crate::api::{ContextCompactionState, Event};
use crate::handle::RuntimeEventSender;

/// Reports the compaction as cancelled when dropped before it finished.
struct Progress<'a> {
    event_tx: &'a RuntimeEventSender,
    session_id: &'a SessionId,
    compaction_id: String,
    finished: bool,
}

impl<'a> Progress<'a> {
    fn start(event_tx: &'a RuntimeEventSender, session_id: &'a SessionId) -> Self {
        let progress = Self {
            event_tx,
            session_id,
            compaction_id: ulid::Ulid::generate().to_string(),
            finished: false,
        };
        progress.emit(ContextCompactionState::Running);
        progress
    }

    fn finish(mut self, state: ContextCompactionState) {
        self.finished = true;
        self.emit(state);
    }

    fn emit(&self, state: ContextCompactionState) {
        emit_event(
            self.event_tx,
            Event::ContextCompactionChanged {
                session_id: self.session_id.clone(),
                compaction_id: self.compaction_id.clone(),
                state,
            },
        );
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.emit(ContextCompactionState::Cancelled);
        }
    }
}

pub(super) async fn run(
    event_tx: &RuntimeEventSender,
    session_id: &SessionId,
    compaction: &ContextCompaction,
    request: &ProviderRequest,
    providers: &ProviderManager,
    (provider_id, model_id): (&ProviderId, &ModelId),
) -> Result<CompactionOutcome, String> {
    let progress = Progress::start(event_tx, session_id);
    let result = compaction
        .run(request, providers, provider_id, model_id)
        .await
        .map_err(|error| format!("{error:#}"));
    progress.finish(match &result {
        Ok(outcome) => ContextCompactionState::Completed {
            context_tokens: outcome.context_tokens,
        },
        Err(error) => ContextCompactionState::Failed {
            error: error.clone(),
        },
    });
    result
}
