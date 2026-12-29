use kraai_agent::{CompactionOutcome, ContextCompaction};
use kraai_provider_core::{ProviderManager, ProviderRequest};
use kraai_types::{ModelId, ProviderId, SessionId};

use super::core::emit_event;
use crate::api::{ContextCompactionState, Event};
use crate::handle::RuntimeEventSender;

pub(super) async fn run(
    event_tx: &RuntimeEventSender,
    session_id: &SessionId,
    compaction: &ContextCompaction,
    request: &ProviderRequest,
    providers: &ProviderManager,
    (provider_id, model_id): (&ProviderId, &ModelId),
) -> Result<CompactionOutcome, String> {
    let compaction_id = ulid::Ulid::generate().to_string();
    let changed = |state| {
        emit_event(
            event_tx,
            Event::ContextCompactionChanged {
                session_id: session_id.clone(),
                compaction_id: compaction_id.clone(),
                state,
            },
        );
    };
    changed(ContextCompactionState::Running);
    let result = compaction
        .run(request, providers, provider_id, model_id)
        .await
        .map_err(|error| format!("{error:#}"));
    changed(match &result {
        Ok(outcome) => ContextCompactionState::Completed {
            context_tokens: outcome.request.input_tokens(),
        },
        Err(error) => ContextCompactionState::Failed {
            error: error.clone(),
        },
    });
    result
}
