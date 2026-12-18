use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use color_eyre::eyre::{Result, eyre};
use futures::stream::{self, BoxStream};
use kraai_provider_core::{
    Model, ModelConfig, Provider, ProviderManager, ProviderRequest, ProviderRequestContext,
    ProviderStreamEvent,
};
use kraai_types::{AssistantPhase, ModelId, ProviderId, SessionId, TokenUsage};

use super::super::stream_driver::StreamDriveResult;
use super::harness::{RuntimeTestHarness, create_session_with_profile};

#[derive(Clone, Copy)]
enum Retry {
    /// The first attempt overflows mid-stream, and compaction cannot save its entries.
    UnsavedCompaction,
    /// The first attempt is refused for overflow, and compaction succeeds.
    RefusedThenCompacted,
    /// The first attempt is empty, and recording the retry's layout fails.
    UnrecordedNotice,
}

struct RetryingProvider {
    retry: Retry,
    database: Arc<OnceLock<PathBuf>>,
    conversation: Mutex<Vec<ProviderRequest>>,
}

fn reported() -> TokenUsage {
    TokenUsage {
        input_tokens: 100,
        cache_read_tokens: 4_000,
        output_tokens: 10,
        ..TokenUsage::default()
    }
}

/// Makes every write of `kind` records fail.
fn reject_writes(database: &OnceLock<PathBuf>, kind: &str) {
    let path = database.get().expect("database path");
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch(&format!(
            "CREATE TRIGGER reject_insert BEFORE INSERT ON records WHEN NEW.kind = '{kind}'
             BEGIN SELECT RAISE(ABORT, 'rejected'); END;
             CREATE TRIGGER reject_update BEFORE UPDATE ON records WHEN NEW.kind = '{kind}'
             BEGIN SELECT RAISE(ABORT, 'rejected'); END;"
        ))
        .unwrap();
}

fn accept_writes(database: &OnceLock<PathBuf>) {
    let path = database.get().expect("database path");
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch("DROP TRIGGER reject_insert; DROP TRIGGER reject_update;")
        .unwrap();
}

#[async_trait]
impl Provider for RetryingProvider {
    fn get_provider_id(&self) -> ProviderId {
        ProviderId::new("mock")
    }

    fn provider_type(&self) -> &'static str {
        "mock"
    }

    async fn list_models(&self) -> Vec<Model> {
        vec![super::harness::mock_model()]
    }

    async fn register_model(&mut self, _model: ModelConfig) -> Result<()> {
        Ok(())
    }

    async fn generate_reply_stream(
        &self,
        _model_id: &ModelId,
        request: ProviderRequest,
        _request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        let delta = |text: &str| {
            Ok(ProviderStreamEvent::TextDelta {
                item_id: String::from("answer"),
                phase: AssistantPhase::FinalAnswer,
                delta: text.into(),
            })
        };
        let overflow = || {
            color_eyre::Report::from(kraai_provider_core::ProviderError::ContextWindowExceeded(
                String::from("too long"),
            ))
        };
        if serde_json::to_string(&request.messages)?.contains("Summarize this conversation") {
            if matches!(self.retry, Retry::UnsavedCompaction) {
                reject_writes(&self.database, "context");
            }
            return Ok(Box::pin(stream::iter([delta("summary of the work")])));
        }
        let attempt = {
            let mut conversation = self.conversation.lock().map_err(|e| eyre!("{e}"))?;
            conversation.push(request);
            conversation.len()
        };
        let answered = || -> BoxStream<'static, Result<ProviderStreamEvent>> {
            Box::pin(stream::iter([
                delta("done"),
                Ok(ProviderStreamEvent::Usage(reported())),
            ]))
        };
        match (self.retry, attempt) {
            (Retry::UnsavedCompaction, 1) => {
                Ok(Box::pin(stream::iter([delta("partial"), Err(overflow())])))
            }
            (Retry::RefusedThenCompacted, 1) => Err(overflow()),
            (Retry::UnrecordedNotice, 1) => Ok(Box::pin(stream::empty())),
            (Retry::UnrecordedNotice, _) => {
                reject_writes(&self.database, "context_layouts");
                Ok(answered())
            }
            _ => Ok(answered()),
        }
    }
}

struct SharedProvider(Arc<RetryingProvider>);

#[async_trait]
impl Provider for SharedProvider {
    fn get_provider_id(&self) -> ProviderId {
        self.0.get_provider_id()
    }

    fn provider_type(&self) -> &'static str {
        "mock"
    }

    async fn list_models(&self) -> Vec<Model> {
        self.0.list_models().await
    }

    async fn register_model(&mut self, _model: ModelConfig) -> Result<()> {
        Ok(())
    }

    async fn generate_reply_stream(
        &self,
        model_id: &ModelId,
        request: ProviderRequest,
        request_context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        self.0
            .generate_reply_stream(model_id, request, request_context)
            .await
    }
}

struct Retried {
    harness: RuntimeTestHarness,
    session_id: SessionId,
    /// The recorded layout once the turn ended, and once the next request was prepared.
    before: kraai_persistence::RequestLayout,
    after: kraai_persistence::RequestLayout,
    /// The digest the reply's usage is bound to.
    bound: Option<u64>,
    conversation: Vec<ProviderRequest>,
    /// The digest of each conversation request.
    sent: Vec<u64>,
}

async fn retried_turn(retry: Retry) -> Retried {
    let database = Arc::new(OnceLock::new());
    let provider = Arc::new(RetryingProvider {
        retry,
        database: Arc::clone(&database),
        conversation: Mutex::default(),
    });
    let mut providers = ProviderManager::new();
    providers.register_provider(
        ProviderId::new("mock"),
        Box::new(SharedProvider(Arc::clone(&provider))),
    );
    let harness = RuntimeTestHarness::new_with_parts(providers).await;
    database
        .set(harness.data_dir.join("kraai.sqlite3"))
        .expect("database path is set once");
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    harness
        .runtime
        .session_store
        .claim_turn(&session_id)
        .await
        .unwrap();
    let agent = Arc::clone(&harness.runtime.agent_manager);
    let request = agent
        .prepare_start_stream(
            &session_id,
            "hello".into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    let message_id = request.message_id.clone();
    let result = super::harness::drive_stream(
        harness.runtime.clone(),
        session_id.clone(),
        agent.cloned_provider_manager(),
        request,
    )
    .await;
    assert!(
        matches!(result, StreamDriveResult::Completed(_)),
        "{result:?}"
    );
    if matches!(retry, Retry::UnsavedCompaction | Retry::UnrecordedNotice) {
        accept_writes(&database);
    }
    agent.complete_message(&message_id).await.unwrap();
    agent.clear_active_turn(&session_id);
    let conversation = provider.conversation.lock().unwrap().clone();
    let mut sent = Vec::new();
    for request in &conversation {
        let digest = agent
            .record_request_sent(
                &session_id,
                &ProviderId::new("mock"),
                &ModelId::new("mock-model"),
                None,
                request,
            )
            .await;
        sent.push(digest);
    }
    let before = submitted(&harness, &session_id).await;
    let bound = agent
        .get_chat_history(&session_id)
        .await
        .unwrap()
        .remove(&message_id)
        .and_then(|message| message.generation)
        .and_then(|generation| generation.request_digest);
    agent
        .prepare_start_stream(
            &session_id,
            "next".into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    let after = submitted(&harness, &session_id).await;
    Retried {
        harness,
        session_id,
        before,
        after,
        bound,
        conversation,
        sent,
    }
}

async fn layouts(
    harness: &RuntimeTestHarness,
    session_id: &SessionId,
) -> kraai_persistence::ModelLayouts {
    harness
        .runtime
        .context_state_store
        .load(session_id)
        .await
        .unwrap()
        .layouts(&ProviderId::new("mock"), &ModelId::new("mock-model"))
        .cloned()
        .expect("a recorded layout")
}

async fn submitted(
    harness: &RuntimeTestHarness,
    session_id: &SessionId,
) -> kraai_persistence::RequestLayout {
    layouts(harness, session_id)
        .await
        .submitted
        .expect("a recorded layout")
}

async fn observation(harness: &RuntimeTestHarness) -> Option<kraai_persistence::CacheObservation> {
    harness
        .runtime
        .context_state_store
        .cache_observation(&ProviderId::new("mock"), &ModelId::new("mock-model"))
        .await
        .unwrap()
}

/// A retry whose layout was never recorded reports usage for another request than the one the
/// recorded layout describes, so the next request neither learns from it nor marks the earlier
/// layout as measured.
#[tokio::test]
async fn usage_of_a_retry_whose_layout_was_not_recorded_is_not_learned() {
    for retry in [Retry::UnsavedCompaction, Retry::UnrecordedNotice] {
        let Retried {
            harness,
            session_id,
            before,
            after,
            bound,
            conversation,
            sent,
        } = retried_turn(retry).await;
        let [first_attempt, retry_attempt] = sent[..] else {
            panic!("expected two conversation requests, got {}", sent.len());
        };
        assert_ne!(first_attempt, retry_attempt);
        assert_eq!(bound, Some(retry_attempt));
        assert!(super::harness::describes(&before, &conversation[0]));
        assert!(!before.observed);
        assert_eq!(after, before);
        assert_eq!(observation(&harness).await, None);
        assert_eq!(layouts(&harness, &session_id).await.measured, None);
        harness.shutdown().await;
    }
}

#[tokio::test]
async fn usage_of_a_recorded_retry_after_a_refused_request_is_learned() {
    let Retried {
        harness,
        session_id,
        before,
        after,
        bound,
        conversation,
        sent,
    } = retried_turn(Retry::RefusedThenCompacted).await;
    let [_, retry_attempt] = sent[..] else {
        panic!("expected two conversation requests, got {}", sent.len());
    };
    assert_eq!(bound, Some(retry_attempt));
    assert!(super::harness::describes(&before, &conversation[1]));
    assert!(!before.observed);
    assert!(after.observed);
    assert!(
        observation(&harness)
            .await
            .is_some_and(|observation| observation.tokens_permille.is_some())
    );
    assert!(layouts(&harness, &session_id).await.measured.is_some());
    harness.shutdown().await;
}
