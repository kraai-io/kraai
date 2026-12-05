use super::*;
use crate::ModelCatalog;

fn entries(ids: &[&str]) -> Vec<OpenAiModelEntry> {
    ids.iter()
        .map(|id| {
            serde_json::from_value(serde_json::json!({"id": id, "owned_by": "system"})).unwrap()
        })
        .collect()
}

#[tokio::test]
async fn tool_capable_listing_keeps_configured_models_and_catalog_text_models_with_tools() {
    let catalog = ModelCatalog::new(None);
    catalog
        .install(
            serde_json::to_vec(&serde_json::json!({
                "openai": {"api": "https://api.openai.com/v1", "models": {
                    "chat": {"tool_call": true},
                    "typed-chat": {"type": "chat", "tool_call": true},
                    "image": {"type": "image", "tool_call": true},
                    "embedding": {"type": "embedding", "tool_call": false},
                    "silent": {}
                }}
            }))
            .unwrap(),
            1,
        )
        .await
        .unwrap();
    let configs = BTreeMap::from([(ModelId::new("custom"), ConfiguredModelMetadata::default())]);
    let view = catalog.view().await;
    let listed = |listing| {
        ModelResolver {
            configs: &configs,
            listing,
            provider: Some("openai"),
            api: "https://api.openai.com/v1",
            protocol: ModelOptionsProtocol::OpenAiResponses,
        }
        .resolve(
            &entries(&[
                "chat",
                "typed-chat",
                "image",
                "embedding",
                "silent",
                "unknown",
                "custom",
            ]),
            Some(&view),
        )
        .into_keys()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
    };
    assert_eq!(
        listed(ModelListing::ToolCapable),
        ["chat", "custom", "typed-chat"]
    );
    assert_eq!(listed(ModelListing::Configured), ["custom"]);
    assert_eq!(
        listed(ModelListing::Discovered),
        [
            "chat",
            "custom",
            "embedding",
            "image",
            "silent",
            "typed-chat",
            "unknown"
        ]
    );
}
