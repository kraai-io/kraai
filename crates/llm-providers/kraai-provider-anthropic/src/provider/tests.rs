use super::*;
use futures::TryStreamExt;
use kraai_provider_core::{DynamicValue, ScriptToolDefinition, StopReason};
use kraai_test_support::http;
use kraai_types::ConversationItem;
use serde_json::json;

fn config(base_url: &str) -> DynamicConfig {
    DynamicConfig::from([
        ("base_url".into(), DynamicValue::from(base_url)),
        ("api_key".into(), DynamicValue::from("fixture-key")),
    ])
}

fn model_config(id: &str, config: DynamicConfig) -> ModelConfig {
    ModelConfig {
        id: ModelId::new(id),
        provider_id: ProviderId::new("anthropic"),
        options: Vec::new(),
        remove_options: Vec::new(),
        config,
    }
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            let kind = event["type"].as_str().unwrap();
            format!("event: {kind}\ndata: {event}\n\n")
        })
        .collect()
}

fn reply(text: &str) -> String {
    sse(&[
        json!({"type":"message_start","message":{"id":"msg-1","usage":{"input_tokens":10,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
        json!({"type":"message_stop"}),
    ])
}

fn request(messages: Vec<ConversationItem>) -> ProviderRequest {
    ProviderRequest {
        messages: messages.into_iter().map(Into::into).collect(),
        script_tool: Some(ScriptToolDefinition::nushell()),
        options: Default::default(),
        measured: None,
    }
}

fn body(request: &str) -> Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[test]
fn base_url_defaults_to_anthropic_and_bad_urls_or_workspaces_are_rejected() {
    let pricing = (AnthropicFactory::pricing_policy().catalog)(&DynamicConfig::new());
    assert_eq!(pricing.api.as_deref(), Some(DEFAULT_BASE_URL));
    assert_eq!(pricing.provider.as_deref(), Some("anthropic"));
    assert!(AnthropicFactory::validate_provider_config(&config("http://proxy.test/v1")).is_empty());
    assert!(
        !AnthropicFactory::validate_provider_config(&config("https://proxy.test/v1?x=1"))
            .is_empty()
    );
    assert!(AnthropicFactory::create(ProviderId::new("anthropic"), config("file:///v1")).is_err());
    let mut numeric = config("http://proxy.test/v1");
    numeric.insert("workspace_id".into(), DynamicValue::from(7));
    assert_eq!(
        AnthropicFactory::validate_provider_config(&numeric)
            .into_iter()
            .map(|error| error.field)
            .collect::<Vec<_>>(),
        ["workspace_id"]
    );
}

#[tokio::test]
async fn models_are_listed_across_pages_and_messages_use_anthropic_headers() {
    let first = json!({"data":[{"id":"claude-a","display_name":"Claude A","max_input_tokens":200_000,"max_tokens":64_000,
        "capabilities":{"compaction":{"summarize":{"supported":true}}}}],
        "has_more":true,"last_id":"claude-a"});
    let second = json!({"data":[{"id":"claude-b","max_input_tokens":200_000,"max_tokens":64_000,
        "capabilities":{"compaction":{"summarize":{"supported":false}}}}],
        "has_more":false,"last_id":"claude-b"});
    let (base_url, server) = http::scripted(
        "/v1",
        vec![
            ("200 OK", first.to_string()),
            ("200 OK", second.to_string()),
            ("200 OK", reply("Hello.")),
        ],
    )
    .await
    .unwrap();
    let mut config = config(&base_url);
    config.insert("workspace_id".into(), DynamicValue::from(" wrkspc_test "));
    let mut provider = AnthropicProvider::new(ProviderId::new("anthropic"), &config).unwrap();
    provider
        .register_model(model_config(
            "proxied",
            DynamicConfig::from([("native_compaction".into(), DynamicValue::from(false))]),
        ))
        .await
        .unwrap();
    provider.refresh_model_list().await.unwrap();
    let mut ids: Vec<_> = provider
        .list_models()
        .await
        .into_iter()
        .map(|model| model.id.to_string())
        .collect();
    ids.sort();
    assert_eq!(ids, ["claude-a", "claude-b", "proxied"]);
    let support: Vec<_> = ["claude-a", "claude-b", "proxied", "unknown"]
        .map(|id| provider.supports_native_compaction(&ModelId::new(id)))
        .into();
    assert_eq!(support, [true, false, false, true]);

    let events = provider
        .generate_reply_stream(
            &ModelId::new("claude-a"),
            request(vec![ConversationItem::User {
                content: "Hi".into(),
            }]),
            &ProviderRequestContext::default(),
        )
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        events.last(),
        Some(&ProviderStreamEvent::Finished {
            stop_reason: StopReason::EndTurn
        })
    );

    let requests = server.await.unwrap().unwrap();
    let [page_one, page_two, messages] = requests.as_slice() else {
        panic!("expected three requests, got {}", requests.len());
    };
    assert!(page_one.starts_with("GET /v1/models?limit=1000 HTTP/1.1\r\n"));
    assert!(page_two.starts_with("GET /v1/models?limit=1000&after_id=claude-a HTTP/1.1\r\n"));
    assert!(messages.starts_with("POST /v1/messages HTTP/1.1\r\n"));
    for page in [page_one, page_two] {
        assert!(
            page.to_ascii_lowercase()
                .contains(&format!("anthropic-beta: {COMPACTION_BETA}\r\n"))
        );
    }
    for request in [page_one, page_two, messages] {
        let headers = request.to_ascii_lowercase();
        assert!(headers.contains("x-api-key: fixture-key\r\n"));
        assert!(headers.contains(&format!("anthropic-version: {API_VERSION}\r\n")));
        assert!(headers.contains("anthropic-workspace-id: wrkspc_test\r\n"));
        assert!(!headers.contains("authorization:"));
        assert!(!headers.contains("accept-encoding:"));
    }
    assert_eq!(body(messages)["max_tokens"], json!(64_000));
}

#[tokio::test]
async fn rejected_thinking_is_retried_without_it_and_left_out_of_later_requests() {
    let rejected = json!({"type":"error","error":{"type":"invalid_request_error",
        "message":"messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation."}});
    let (base_url, server) = http::scripted(
        "/v1",
        vec![
            ("400 Bad Request", rejected.to_string()),
            ("200 OK", reply("Done.")),
            ("200 OK", reply("Done again.")),
        ],
    )
    .await
    .unwrap();
    let mut provider =
        AnthropicProvider::new(ProviderId::new("anthropic"), &config(&base_url)).unwrap();
    provider
        .register_model(model_config(
            "claude-a",
            DynamicConfig::from([("max_output".into(), DynamicValue::from(1_000))]),
        ))
        .await
        .unwrap();
    let answer = |signature: &str, text: &str| ConversationItem::Assistant {
        items: vec![
            kraai_types::AssistantItem::Reasoning {
                provider_id: ProviderId::new("anthropic"),
                provider_type: "anthropic-messages".into(),
                payload: json!({"type":"thinking","thinking":"","signature":signature}),
            },
            kraai_types::AssistantItem::Text {
                phase: kraai_types::AssistantPhase::FinalAnswer,
                text: text.into(),
            },
        ],
    };
    let user = |content: &str| ConversationItem::User {
        content: content.into(),
    };
    let mut history = vec![user("Hi"), answer("stale", "Hello."), user("Again")];
    for _ in 0..2 {
        provider
            .generate_reply_stream(
                &ModelId::new("claude-a"),
                request(history.clone()),
                &ProviderRequestContext::default(),
            )
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        history.extend([answer("fresh", "Done."), user("More")]);
    }
    let requests = server.await.unwrap().unwrap();
    let [first, retry, later] = requests.as_slice() else {
        panic!("expected three requests, got {}", requests.len());
    };
    assert_eq!(body(first)["messages"][1]["content"][0]["type"], "thinking");
    assert_eq!(
        body(retry)["messages"][1]["content"],
        json!([{"type":"text","text":"Hello."}])
    );
    let later = body(later);
    assert_eq!(
        later["messages"][1]["content"],
        json!([{"type":"text","text":"Hello."}])
    );
    assert_eq!(later["messages"][3]["content"][0]["signature"], "fresh");
}

#[tokio::test]
async fn thinking_the_api_dropped_is_left_out_until_what_precedes_it_changes() {
    let dropped = sse(&[
        json!({"type":"message_start","message":{"id":"msg-1","usage":{"input_tokens":10},
        "input_transformations":[
            {"type":"thinking_dropped","path":"messages.3.content.0","reason":"prefix_binding_mismatch"},
            {"type":"thinking_dropped","path":"messages.1.content.0","reason":"model_binding_mismatch"}
        ]}}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
        json!({"type":"message_stop"}),
    ]);
    let (base_url, server) = http::scripted(
        "/v1",
        vec![
            ("200 OK", dropped),
            ("200 OK", reply("Done.")),
            ("200 OK", reply("Done.")),
        ],
    )
    .await
    .unwrap();
    let mut provider =
        AnthropicProvider::new(ProviderId::new("anthropic"), &config(&base_url)).unwrap();
    provider
        .register_model(model_config(
            "claude-a",
            DynamicConfig::from([("max_output".into(), DynamicValue::from(1_000))]),
        ))
        .await
        .unwrap();
    let answer = |signature: &str| ConversationItem::Assistant {
        items: vec![
            kraai_types::AssistantItem::Reasoning {
                provider_id: ProviderId::new("anthropic"),
                provider_type: "anthropic-messages".into(),
                payload: json!({"type":"thinking","thinking":"","signature":signature}),
            },
            kraai_types::AssistantItem::Text {
                phase: kraai_types::AssistantPhase::FinalAnswer,
                text: "Ok.".into(),
            },
        ],
    };
    let user = |content: &str| ConversationItem::User {
        content: content.into(),
    };
    let history = vec![
        user("Hi"),
        answer("kept"),
        user("Again"),
        answer("stale"),
        user("More"),
    ];
    let other_profile = [ConversationItem::System {
        text: "Other profile".into(),
    }]
    .into_iter()
    .chain(history.clone())
    .collect::<Vec<_>>();
    let ids = |signatures: [&str; 2]| signatures.map(kraai_provider_core::reasoning_id).to_vec();
    for (messages, dropped) in [
        (history.clone(), Some(ids(["stale", "kept"]))),
        (
            history,
            Some(vec![kraai_provider_core::reasoning_id("stale")]),
        ),
        (other_profile, None),
    ] {
        let events = provider
            .generate_reply_stream(
                &ModelId::new("claude-a"),
                request(messages),
                &ProviderRequestContext::default(),
            )
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let reported = events.into_iter().find_map(|event| {
            let kraai_provider_core::ProviderStreamEvent::ReasoningDropped(ids) = event else {
                return None;
            };
            Some(ids)
        });
        assert_eq!(reported, dropped);
    }
    let requests = server.await.unwrap().unwrap();
    let [first, later, changed] = requests.as_slice() else {
        panic!("expected three requests, got {}", requests.len());
    };
    assert_eq!(
        body(changed)["messages"][3]["content"][0]["signature"],
        "stale"
    );
    assert_eq!(
        body(first)["messages"][3]["content"][0]["signature"],
        "stale"
    );
    let later = body(later);
    assert_eq!(later["messages"][1]["content"][0]["signature"], "kept");
    assert_eq!(
        later["messages"][3]["content"],
        json!([{"type":"text","text":"Ok."}])
    );
}

#[tokio::test]
async fn the_api_key_does_not_follow_a_redirect_to_another_origin() {
    let (base_url, server) = http::scripted(
        "/v1",
        vec![(
            "307 Temporary Redirect\r\nLocation: http://127.0.0.1:9/v1/messages",
            String::new(),
        )],
    )
    .await
    .unwrap();
    let mut provider =
        AnthropicProvider::new(ProviderId::new("anthropic"), &config(&base_url)).unwrap();
    provider
        .register_model(model_config(
            "claude-a",
            DynamicConfig::from([("max_output".into(), DynamicValue::from(1_000))]),
        ))
        .await
        .unwrap();
    let error = provider
        .generate_reply_stream(
            &ModelId::new("claude-a"),
            request(vec![ConversationItem::User {
                content: "Hi".into(),
            }]),
            &ProviderRequestContext::default(),
        )
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("307"), "{error}");
    assert_eq!(server.await.unwrap().unwrap().len(), 1);
}

#[tokio::test]
async fn an_overlong_prompt_is_a_context_overflow() {
    let error = json!({"type":"error","error":{"type":"invalid_request_error",
        "message":"prompt is too long: 210000 tokens > 200000 maximum"}});
    let (base_url, _server) = http::scripted("/v1", vec![("400 Bad Request", error.to_string())])
        .await
        .unwrap();
    let mut provider =
        AnthropicProvider::new(ProviderId::new("anthropic"), &config(&base_url)).unwrap();
    provider
        .register_model(model_config(
            "claude-a",
            DynamicConfig::from([("max_output".into(), DynamicValue::from(1_000))]),
        ))
        .await
        .unwrap();
    let error = provider
        .generate_reply_stream(
            &ModelId::new("claude-a"),
            request(vec![ConversationItem::User {
                content: "Hi".into(),
            }]),
            &ProviderRequestContext::default(),
        )
        .await
        .err()
        .unwrap();
    assert!(kraai_provider_core::is_context_overflow_error(&error));
}

#[tokio::test]
async fn image_limits_follow_the_context_size_unless_configured() {
    let limits = |settings: DynamicConfig| async {
        let mut config = config("http://proxy.test/v1");
        config.extend(settings);
        assert!(AnthropicFactory::validate_provider_config(&config).is_empty());
        let mut provider = AnthropicProvider::new(ProviderId::new("anthropic"), &config).unwrap();
        for (id, max_context) in [("small", 200_000), ("large", 1_000_000)] {
            let settings = DynamicConfig::from([("max_context".into(), max_context.into())]);
            provider
                .register_model(model_config(id, settings))
                .await
                .unwrap();
        }
        [
            provider.image_limits(&ModelId::new("small")).await,
            provider.image_limits(&ModelId::new("large")).await,
        ]
    };
    let defaults = limits(DynamicConfig::new()).await;
    assert_eq!(defaults.map(|limits| limits.count), [100, 600]);
    let configured = limits(DynamicConfig::from([
        ("max_request_images".into(), 7.into()),
        ("max_request_image_bytes".into(), 5000.into()),
    ]))
    .await;
    assert_eq!(
        configured,
        [ImageLimits {
            count: 7,
            bytes: 5000,
            each: Some(crate::request::IMAGE_BOUNDS),
        }; 2]
    );
}
