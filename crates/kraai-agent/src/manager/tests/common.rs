use super::super::*;
use futures::stream::BoxStream;
use kraai_provider_core::Provider;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) async fn open_persistence(data_dir: &Path) -> kraai_persistence::Persistence {
    kraai_persistence::Persistence::open_with_turn_lease(
        data_dir,
        kraai_test_support::OUTLIVES_ANY_TEST,
    )
    .await
    .unwrap()
}

/// A model of the mock provider that takes four images per request.
pub(super) const FEW_IMAGES: &str = "few-images";

pub(super) struct MockProvider {
    id: ProviderId,
}

#[async_trait::async_trait]
impl Provider for MockProvider {
    fn get_provider_id(&self) -> ProviderId {
        self.id.clone()
    }

    fn provider_type(&self) -> &'static str {
        "mock"
    }

    fn opaque_reasoning(&self, payload: &serde_json::Value) -> Option<u64> {
        let content = payload.get("encrypted_content")?.as_str()?;
        Some(kraai_provider_core::reasoning_id(content))
    }

    async fn image_limits(&self, model_id: &ModelId) -> kraai_provider_core::ImageLimits {
        kraai_provider_core::ImageLimits {
            count: if model_id.as_str() == FEW_IMAGES {
                4
            } else {
                100
            },
            bytes: u64::MAX,
            each: None,
        }
    }

    async fn list_models(&self) -> Vec<Model> {
        ["mock-model", "new-model"]
            .into_iter()
            .map(|id| Model {
                options: Default::default(),
                supports_images: true,
                id: ModelId::new(id),
                name: String::from("Mock Model"),
                max_context: None,
                price: None,
                max_output: None,
            })
            .collect()
    }

    async fn register_model(&mut self, _model: kraai_provider_core::ModelConfig) -> Result<()> {
        Ok(())
    }

    async fn generate_reply_stream(
        &self,
        _model_id: &ModelId,
        _request: ProviderRequest,
        _request_context: &kraai_provider_core::ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<kraai_provider_core::ProviderStreamEvent>>> {
        Ok(Box::pin(futures::stream::iter(vec![Ok(
            kraai_provider_core::ProviderStreamEvent::TextDelta {
                item_id: String::from("mock-message"),
                phase: AssistantPhase::FinalAnswer,
                delta: String::from("reply"),
            },
        )])))
    }
}

pub(super) fn test_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("agent-core-{name}-{nanos}-{}", Ulid::generate()))
}

pub(super) async fn test_manager() -> (AgentManager, PathBuf) {
    let data_dir = test_dir("manager");
    tokio::fs::create_dir_all(&data_dir).await.unwrap();

    let persistence = open_persistence(&data_dir).await;

    let mut providers = ProviderManager::new();
    providers.register_provider(
        ProviderId::new("mock"),
        Box::new(MockProvider {
            id: ProviderId::new("mock"),
        }),
    );
    providers.register_provider(
        ProviderId::new("mock-alternate"),
        Box::new(MockProvider {
            id: ProviderId::new("mock-alternate"),
        }),
    );

    let manager = AgentManager::new(
        providers,
        PathBuf::from("/tmp/default-workspace"),
        persistence,
        data_dir.clone(),
    );
    (manager, data_dir)
}

pub(super) async fn cleanup_dir(data_dir: PathBuf) {
    let _ = tokio::fs::remove_dir_all(data_dir).await;
}

pub(super) fn corrupt_message(data_dir: &Path, id: &MessageId, data: &str) {
    rusqlite::Connection::open(data_dir.join("kraai.sqlite3")).unwrap().execute(
        "INSERT INTO records(kind, id, data) VALUES ('message', ?1, ?2) ON CONFLICT(kind, id) DO UPDATE SET data = excluded.data",
        rusqlite::params![id.as_str(), data],
    ).unwrap();
}

pub(super) fn streamed_text(streamed: Option<StreamedItem>) -> Option<String> {
    match streamed? {
        StreamedItem::Started {
            item: AssistantItem::Text { text, .. },
            ..
        }
        | StreamedItem::Delta { delta: text, .. } => Some(text),
        StreamedItem::Started { .. } => None,
    }
}

/// Records the prepared request as sent, as the stream driver does once the provider accepts it.
pub(super) async fn record_sent(
    manager: &AgentManager,
    session: &SessionId,
    pending: &PendingStreamRequest,
) -> u64 {
    manager
        .record_request_sent(
            session,
            &pending.provider_id,
            &pending.model_id,
            Some(&pending.saved_context),
            &pending.provider_request,
        )
        .await
}

/// The digest a reply carries when it answered exactly the items before the assistant item
/// `reply` in `request`.
pub(super) fn answered(request: &ProviderRequest, reply: &str) -> Option<u64> {
    let item = request.messages.iter().position(|item| {
        matches!(&**item, ConversationItem::Assistant { .. }) && item.display_text() == reply
    })?;
    crate::context_plan::prefix_digests(&crate::context_plan::request_hashes(request))
        .get(item)
        .copied()
}
