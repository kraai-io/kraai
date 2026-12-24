use super::*;

#[derive(Default)]
struct Calls {
    compact: usize,
    generate: usize,
}

/// Answers a native compaction request like an endpoint that ignores it: with an ordinary reply.
struct IgnoresCompaction {
    calls: Arc<Mutex<Calls>>,
    rejects: bool,
}

fn reply(text: &str) -> BoxStream<'static, Result<ProviderStreamEvent>> {
    Box::pin(stream::iter(
        [
            ProviderStreamEvent::TextDelta {
                item_id: "reply".into(),
                phase: AssistantPhase::FinalAnswer,
                delta: text.into(),
            },
            ProviderStreamEvent::Usage(TokenUsage {
                input_tokens: 100,
                output_tokens: 10,
                ..Default::default()
            }),
            ProviderStreamEvent::Finished {
                stop_reason: kraai_provider_core::StopReason::EndTurn,
            },
        ]
        .map(Ok),
    ))
}

#[async_trait::async_trait]
impl Provider for IgnoresCompaction {
    fn get_provider_id(&self) -> ProviderId {
        ProviderId::new("test")
    }

    fn provider_type(&self) -> &'static str {
        "mock"
    }
    async fn list_models(&self) -> Vec<Model> {
        Vec::new()
    }
    async fn register_model(&mut self, _: ModelConfig) -> Result<()> {
        Ok(())
    }
    fn supports_native_compaction(&self, _: &ModelId) -> bool {
        true
    }
    async fn compact_stream(
        &self,
        _: &ModelId,
        _: ProviderRequest,
        _: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        self.calls.lock().unwrap().compact += 1;
        if self.rejects {
            return Err(kraai_provider_core::ProviderError::Request {
                status: 400,
                message: "unknown field compaction".into(),
            }
            .into());
        }
        Ok(reply("Here is my answer to the last message."))
    }
    async fn generate_reply_stream(
        &self,
        _: &ModelId,
        request: ProviderRequest,
        _: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        self.calls.lock().unwrap().generate += 1;
        ensure!(
            matches!(request.messages.last().map(|item| &**item), Some(ConversationItem::User { content }) if content.display_text().starts_with("Summarize this conversation")),
            "Fallback summarization must send the summary prompt"
        );
        Ok(reply("The user wants the filesystem preserved."))
    }
}

#[tokio::test]
async fn unsupported_native_compaction_falls_back_to_summarizing_once_per_model() {
    for rejects in [false, true] {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let mut providers = ProviderManager::new();
        providers.register_provider(
            ProviderId::new("test"),
            Box::new(IgnoresCompaction {
                calls: calls.clone(),
                rejects,
            }),
        );
        let (provider, model) = (ProviderId::new("test"), ModelId::new("model"));
        for _ in 0..2 {
            let root = data_dir();
            let context = prepare(
                &root,
                vec![
                    user("Preserve the filesystem"),
                    call("call"),
                    result("result", "call", "output"),
                ],
                3,
                vec![None; 3],
            );
            let outcome = context.run(&providers, &provider, &model).await.unwrap();
            assert!(outcome.request.messages.iter().any(|item| matches!(
                &**item,
                ConversationItem::Assistant { items } if items.iter().any(|item| matches!(
                    item,
                    AssistantItem::Text { text, .. } if text.ends_with("The user wants the filesystem preserved.")
                ))
            )));
            tokio::fs::remove_dir_all(root).await.unwrap();
        }
        let calls = calls.lock().unwrap();
        assert_eq!(
            (calls.compact, calls.generate),
            (1, 2),
            "rejects: {rejects}"
        );
        assert!(
            !providers
                .supports_native_compaction(&provider, &model)
                .unwrap()
        );
    }
}
