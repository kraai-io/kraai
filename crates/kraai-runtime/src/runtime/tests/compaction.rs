use std::time::Duration;

use async_trait::async_trait;
use color_eyre::eyre::Result;
use futures::stream::{self, BoxStream};
use kraai_provider_core::{
    Model, ModelConfig, Provider, ProviderManager, ProviderRequest, ProviderRequestContext,
    ProviderStreamEvent,
};
use kraai_test_support::hang_guard;
use kraai_types::{AssistantPhase, ConversationItem, ModelId, ProviderId};
use tokio_util::sync::CancellationToken;

use super::harness::{RuntimeTestHarness, create_session_with_profile};
use crate::{ContextCompactionState, Event};

struct TestSummarizer {
    fail: bool,
    entered: CancellationToken,
    dropped: CancellationToken,
}

#[tokio::test]
async fn failed_compaction_preserves_the_underlying_provider_error() {
    let mut providers = ProviderManager::new();
    providers.register_provider(
        ProviderId::new("mock"),
        Box::new(TestSummarizer {
            fail: true,
            entered: CancellationToken::new(),
            dropped: CancellationToken::new(),
        }),
    );
    let harness = RuntimeTestHarness::new_with_parts(providers).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let (request, providers) = {
        let agent = &harness.runtime.agent_manager;
        let previous = agent
            .prepare_start_stream(
                &session_id,
                "old detail ".repeat(9000).into(),
                ModelId::new("mock-model"),
                ProviderId::new("mock"),
                Default::default(),
            )
            .await
            .unwrap();
        let digest = agent
            .record_request_sent(
                &session_id,
                &previous.provider_id,
                &previous.model_id,
                Some(&previous.saved_context),
                &previous.provider_request,
            )
            .await;
        agent
            .set_streaming_message_usage(
                &previous.message_id,
                kraai_types::TokenUsage {
                    input_tokens: 32768,
                    ..Default::default()
                },
                digest,
                Vec::new(),
            )
            .await
            .unwrap();
        agent.complete_message(&previous.message_id).await.unwrap();
        agent.clear_active_turn(&session_id);
        let request = agent
            .prepare_start_stream(
                &session_id,
                String::from("continue").into(),
                ModelId::new("mock-model"),
                ProviderId::new("mock"),
                Default::default(),
            )
            .await
            .unwrap();
        (request, agent.cloned_provider_manager())
    };
    let result = super::harness::drive_stream(
        harness.runtime.clone(),
        session_id.clone(),
        providers,
        request,
    )
    .await;
    let super::super::stream_driver::StreamDriveResult::FailedToStart { error } = result else {
        panic!("expected compaction failure, got {result:?}");
    };
    assert!(error.contains("Context compaction failed"));
    assert!(error.contains("summary provider rejected request"));
    harness.shutdown().await;
}

#[async_trait]
impl Provider for TestSummarizer {
    fn get_provider_id(&self) -> ProviderId {
        ProviderId::new("mock")
    }

    fn provider_type(&self) -> &'static str {
        "mock"
    }

    async fn list_models(&self) -> Vec<Model> {
        vec![Model {
            options: Default::default(),
            supports_images: true,
            id: ModelId::new("mock-model"),
            name: String::from("Mock model"),
            max_context: Some(32768),
            price: None,
            max_output: None,
        }]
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
        let is_summary = request.messages.iter().any(|message| {
            matches!(&**message, ConversationItem::User { content } if content.display_text().contains("Summarize this conversation"))
        });
        if is_summary {
            assert!(request.script_tool.is_some());
            if self.fail {
                return Err(color_eyre::eyre::eyre!("summary provider rejected request"));
            }
            let _drop_guard = self.dropped.clone().drop_guard();
            self.entered.cancel();
            std::future::pending::<()>().await;
        }
        Ok(Box::pin(stream::iter([Ok(
            ProviderStreamEvent::TextDelta {
                item_id: String::from("answer"),
                phase: AssistantPhase::FinalAnswer,
                delta: String::from("done"),
            },
        )])))
    }
}

#[tokio::test]
async fn stalled_compaction_allows_other_sessions_and_cancels_without_losing_history() {
    let entered = CancellationToken::new();
    let dropped = CancellationToken::new();
    let mut providers = ProviderManager::new();
    providers.register_provider(
        ProviderId::new("mock"),
        Box::new(TestSummarizer {
            fail: false,
            entered: entered.clone(),
            dropped: dropped.clone(),
        }),
    );
    let harness = RuntimeTestHarness::new_with_parts(providers).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let other_session = create_session_with_profile(&harness.handle, "test-profile").await;
    {
        let agent = &harness.runtime.agent_manager;
        let request = agent
            .prepare_start_stream(
                &session_id,
                "old detail ".repeat(9000).into(),
                ModelId::new("mock-model"),
                ProviderId::new("mock"),
                Default::default(),
            )
            .await
            .unwrap();
        let digest = agent
            .record_request_sent(
                &session_id,
                &request.provider_id,
                &request.model_id,
                Some(&request.saved_context),
                &request.provider_request,
            )
            .await;
        agent
            .set_streaming_message_usage(
                &request.message_id,
                kraai_types::TokenUsage {
                    input_tokens: 27000,
                    ..Default::default()
                },
                digest,
                Vec::new(),
            )
            .await
            .unwrap();
        agent.complete_message(&request.message_id).await.unwrap();
        agent.clear_active_turn(&session_id);
    }
    harness
        .handle
        .send_message(
            session_id.clone(),
            String::from("continue"),
            String::from("mock-model"),
            String::from("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    hang_guard(entered.cancelled()).await.unwrap();
    hang_guard(harness.handle.send_message(
        other_session.clone(),
        String::from("hello"),
        String::from("mock-model"),
        String::from("mock"),
        Default::default(),
    ))
    .await
    .unwrap()
    .unwrap();
    harness.events.wait_for("other session response", |events| {
        events.iter().any(|event| matches!(event, Event::StreamComplete { session_id, .. } if session_id == &other_session))
    }).await;
    assert!(
        hang_guard(harness.handle.cancel_stream(session_id.clone()),)
            .await
            .unwrap()
            .unwrap()
    );
    hang_guard(dropped.cancelled()).await.unwrap();
    harness.events.wait_for("cancelled summary usage", |events| {
        events.iter().any(|event| matches!(event, Event::RequestUsageUpdated { session_id: id, request } if id == &session_id && request.message_id.as_str().starts_with("compaction-")))
    }).await;
    let snapshot = harness
        .handle
        .get_session_snapshot(session_id)
        .await
        .unwrap();
    assert!(!snapshot.session.is_running);
    assert!(snapshot.history.values().any(|message| {
        matches!(&message.content, ConversationItem::User { content: text } if text.display_text().len() == 99000)
    }));
    harness.shutdown().await;
}

#[tokio::test]
async fn summary_usage_cannot_cross_a_snapshot_barrier() {
    let entered = CancellationToken::new();
    let dropped = CancellationToken::new();
    let mut providers = ProviderManager::new();
    providers.register_provider(
        ProviderId::new("mock"),
        Box::new(TestSummarizer {
            fail: false,
            entered: entered.clone(),
            dropped: dropped.clone(),
        }),
    );
    let harness = RuntimeTestHarness::new_with_parts(providers).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let (request, providers) = {
        let agent = &harness.runtime.agent_manager;
        let previous = agent
            .prepare_start_stream(
                &session_id,
                "old detail ".repeat(9000).into(),
                ModelId::new("mock-model"),
                ProviderId::new("mock"),
                Default::default(),
            )
            .await
            .unwrap();
        let digest = agent
            .record_request_sent(
                &session_id,
                &previous.provider_id,
                &previous.model_id,
                Some(&previous.saved_context),
                &previous.provider_request,
            )
            .await;
        agent
            .set_streaming_message_usage(
                &previous.message_id,
                kraai_types::TokenUsage {
                    input_tokens: 32768,
                    ..Default::default()
                },
                digest,
                Vec::new(),
            )
            .await
            .unwrap();
        agent.complete_message(&previous.message_id).await.unwrap();
        agent.clear_active_turn(&session_id);
        let request = agent
            .prepare_start_stream(
                &session_id,
                String::from("continue").into(),
                ModelId::new("mock-model"),
                ProviderId::new("mock"),
                Default::default(),
            )
            .await
            .unwrap();
        (request, agent.cloned_provider_manager())
    };
    let barrier = harness.runtime.sessions.barrier(&session_id);
    let snapshot_guard = barrier.write().await;
    let task = tokio::spawn(super::harness::drive_stream(
        harness.runtime.clone(),
        session_id.clone(),
        providers,
        request,
    ));
    harness.events.wait_for("compaction preparation", |events| {
        events.iter().any(|event| matches!(event, Event::ContextCompactionChanged { session_id: id, state: ContextCompactionState::Running, .. } if id == &session_id))
    }).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), entered.cancelled())
            .await
            .is_err()
    );
    assert!(!harness.events.snapshot().iter().any(|event| {
        matches!(event, Event::RequestUsageUpdated { request, .. } if request.message_id.as_str().starts_with("compaction-"))
    }));
    drop(snapshot_guard);
    hang_guard(entered.cancelled()).await.unwrap();
    harness.events.wait_for("summary usage after snapshot", |events| {
        events.iter().any(|event| matches!(event, Event::RequestUsageUpdated { request, .. } if request.message_id.as_str().starts_with("compaction-")))
    }).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    hang_guard(dropped.cancelled()).await.unwrap();
    harness.shutdown().await;
}

struct OverflowingProvider {
    requests: std::sync::Mutex<Vec<&'static str>>,
    conversation: std::sync::Mutex<Vec<ProviderRequest>>,
    in_stream: bool,
    always_overflow: bool,
}

impl OverflowingProvider {
    fn overflow() -> color_eyre::Report {
        kraai_provider_core::ProviderError::ContextWindowExceeded(String::from("too long")).into()
    }
}

#[async_trait]
impl Provider for OverflowingProvider {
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
        let text = serde_json::to_string(&request.messages)?;
        let kind = if text.contains("Summarize this conversation") {
            "summary"
        } else if text.contains("summary of the work") {
            "compacted"
        } else {
            "original"
        };
        self.requests
            .lock()
            .map_err(|error| color_eyre::eyre::eyre!("{error}"))?
            .push(kind);
        if kind != "summary" {
            self.conversation
                .lock()
                .map_err(|error| color_eyre::eyre::eyre!("{error}"))?
                .push(request);
        }
        let delta = |text: &str| {
            Ok(ProviderStreamEvent::TextDelta {
                item_id: String::from("answer"),
                phase: AssistantPhase::FinalAnswer,
                delta: text.into(),
            })
        };
        match kind {
            "summary" => Ok(Box::pin(stream::iter([delta("summary of the work")]))),
            "compacted" if !self.always_overflow => Ok(Box::pin(stream::iter([delta("done")]))),
            _ if self.in_stream => Ok(Box::pin(stream::iter([
                delta("partial"),
                Err(Self::overflow()),
            ]))),
            _ => Err(Self::overflow()),
        }
    }
}

struct Overflowed {
    result: super::super::stream_driver::StreamDriveResult,
    requests: Vec<&'static str>,
    conversation: Vec<ProviderRequest>,
    sent: Option<kraai_persistence::RequestLayout>,
}

async fn drive_overflowing(in_stream: bool, always_overflow: bool) -> Overflowed {
    let provider = std::sync::Arc::new(OverflowingProvider {
        requests: std::sync::Mutex::default(),
        conversation: std::sync::Mutex::default(),
        in_stream,
        always_overflow,
    });
    let mut providers = ProviderManager::new();
    providers.register_provider(
        ProviderId::new("mock"),
        Box::new(SharedProvider(provider.clone())),
    );
    let harness = RuntimeTestHarness::new_with_parts(providers).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    harness
        .runtime
        .session_store
        .claim_turn(&session_id)
        .await
        .unwrap();
    let agent = &harness.runtime.agent_manager;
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
    assert!(!request.compact_first);
    let result = super::harness::drive_stream(
        harness.runtime.clone(),
        session_id.clone(),
        agent.cloned_provider_manager(),
        request,
    )
    .await;
    let sent = super::harness::sent_layout(&harness.runtime, &session_id).await;
    harness.shutdown().await;
    let requests = provider
        .requests
        .lock()
        .unwrap_or_else(|error| panic!("{error}"))
        .clone();
    let conversation = provider
        .conversation
        .lock()
        .unwrap_or_else(|error| panic!("{error}"))
        .clone();
    Overflowed {
        result,
        requests,
        conversation,
        sent,
    }
}

struct SharedProvider(std::sync::Arc<OverflowingProvider>);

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

#[tokio::test]
async fn context_overflow_compacts_once_and_retries_the_request() {
    for in_stream in [false, true] {
        let Overflowed {
            result,
            requests,
            conversation,
            sent,
        } = drive_overflowing(in_stream, false).await;
        assert!(
            matches!(
                result,
                super::super::stream_driver::StreamDriveResult::Completed(_)
            ),
            "{result:?}"
        );
        assert_eq!(requests, ["original", "summary", "compacted"]);
        let compacted = conversation.last().unwrap();
        assert!(super::harness::describes(&sent.unwrap(), compacted));
    }
    for in_stream in [false, true] {
        let Overflowed {
            result,
            requests,
            conversation,
            sent,
        } = drive_overflowing(in_stream, true).await;
        if in_stream {
            assert!(super::harness::describes(&sent.unwrap(), &conversation[1]));
        } else {
            assert_eq!(sent, None);
        }
        let (super::super::stream_driver::StreamDriveResult::FailedToStart { error }
        | super::super::stream_driver::StreamDriveResult::FailedDuringStream { error }) = result
        else {
            panic!("expected the second overflow to fail, got {result:?}");
        };
        assert!(
            error.starts_with("The conversation still exceeds the context window after compaction"),
            "{error}"
        );
        assert!(error.contains("too long"));
        assert_eq!(requests, ["original", "summary", "compacted"]);
    }
}
