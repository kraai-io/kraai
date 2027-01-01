use super::*;
use kraai_provider_core::ModelOptionsProtocol;
use kraai_types::{
    AssistantItem, ConversationItem, ModelId, ModelOptionValue, ModelOptionValues, ScriptCall,
    ToolCallId,
};

fn model(max_output: Option<usize>) -> Model {
    Model {
        id: ModelId::new("claude-test"),
        name: "Claude Test".into(),
        max_context: Some(200_000),
        price: None,
        max_output,
        supports_images: false,
        options: kraai_provider_core::DiscoveredModelOptions::default()
            .definitions(ModelOptionsProtocol::AnthropicMessages)
            .into_iter()
            .chain([kraai_types::ModelOptionDefinition {
                id: "mode:fast".into(),
                label: "fast".into(),
                description: None,
                required: false,
                active_when: None,
                binding: None,
                kind: kraai_types::ModelOptionKind::Boolean {
                    enabled: kraai_types::ModelRequestPatch {
                        body: [("speed".into(), json!("fast"))].into(),
                        headers: [(BETA_HEADER.into(), "fast-mode-2026-02-01".into())].into(),
                    },
                    disabled: kraai_types::ModelRequestPatch::default(),
                },
            }])
            .collect(),
    }
}

fn request(
    messages: Vec<ConversationItem>,
    tool: bool,
    options: ModelOptionValues,
) -> ProviderRequest {
    ProviderRequest {
        messages: messages.into_iter().map(Into::into).collect(),
        script_tool: tool.then(ScriptToolDefinition::nushell),
        options,
        measured: None,
    }
}

fn user() -> ConversationItem {
    ConversationItem::User {
        content: "Hello".into(),
    }
}

async fn prepared(request: ProviderRequest, compact: bool) -> Result<Prepared> {
    prepare(
        &ProviderId::new("anthropic"),
        &model(Some(64_000)),
        request,
        &ProviderRequestContext::default(),
        compact,
    )
    .await
}

#[tokio::test]
async fn requests_stream_with_automatic_caching_and_one_tool_call_at_a_time() {
    let prepared = prepared(
        request(
            vec![
                ConversationItem::System {
                    text: "Be brief.".into(),
                },
                user(),
            ],
            true,
            ModelOptionValues::default(),
        ),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        prepared.body,
        json!({
            "model": "claude-test",
            "max_tokens": 64_000,
            "system": [{"type":"text","text":"Be brief."}],
            "messages": [{"role":"user","content":[{"type":"text","text":"Hello"}]}],
            "stream": true,
            "cache_control": {"type":"ephemeral"},
            "tools": [{
                "name": ScriptToolDefinition::NAME,
                "description": ScriptToolDefinition::nushell().description,
                "input_schema": ScriptToolDefinition::input_schema(),
            }],
            "tool_choice": {"type":"auto","disable_parallel_tool_use":true},
        })
    );
    assert!(prepared.headers.is_empty());
    assert_eq!(
        prepared.tool_name.as_deref(),
        Some(ScriptToolDefinition::NAME)
    );
}

#[tokio::test]
async fn tool_history_keeps_the_tool_declared_when_tools_are_off() {
    let messages = vec![
        user(),
        ConversationItem::Assistant {
            items: vec![AssistantItem::ScriptCall(ScriptCall {
                call_id: ToolCallId::new("toolu_1"),
                name: ScriptToolDefinition::NAME.into(),
                input: "ls".into(),
                arguments_error: None,
                rewrite: None,
            })],
        },
    ];
    let prepared = prepared(
        request(messages, false, ModelOptionValues::default()),
        false,
    )
    .await
    .unwrap();
    assert_eq!(prepared.body["tool_choice"], json!({"type":"none"}));
    assert_eq!(
        prepared.body["tools"][0]["name"],
        ScriptToolDefinition::NAME
    );
    assert_eq!(prepared.tool_name, None);
}

#[tokio::test]
async fn compaction_requests_add_their_beta_next_to_option_betas_and_thinking() {
    let options = ModelOptionValues::from([
        ("mode:fast".into(), ModelOptionValue::Boolean(true)),
        (
            kraai_types::REASONING_EFFORT_OPTION_ID.into(),
            ModelOptionValue::Choice("high".into()),
        ),
    ]);
    let prepared = prepared(request(vec![user()], true, options), true)
        .await
        .unwrap();
    assert_eq!(prepared.body["compaction"], json!({"type":"summarize"}));
    assert_eq!(prepared.body["speed"], json!("fast"));
    assert_eq!(
        prepared.body["thinking"],
        json!({
            "type":"adaptive",
            "display":"summarized",
            "block_binding":{"prefix_mismatch_behavior":"drop_block"}
        })
    );
    assert_eq!(prepared.body["output_config"], json!({"effort":"high"}));
    assert_eq!(
        prepared.headers.get(BETA_HEADER).map(String::as_str),
        Some("fast-mode-2026-02-01,compact-2026-09-04,thinking-binding-controls-2026-08-01")
    );
}

#[tokio::test]
async fn a_model_without_an_output_limit_needs_one_configured() {
    let error = prepare(
        &ProviderId::new("anthropic"),
        &Model {
            max_context: None,
            ..model(None)
        },
        request(vec![user()], true, ModelOptionValues::default()),
        &ProviderRequestContext::default(),
        false,
    )
    .await
    .err()
    .unwrap();
    assert!(error.to_string().contains("max_output"), "{error}");
    assert!(!kraai_provider_core::is_context_overflow_error(&error));
}

#[tokio::test]
async fn a_full_context_is_an_overflow_so_the_conversation_compacts() {
    let mut full = request(vec![user()], true, ModelOptionValues::default());
    full.measured = Some(kraai_provider_core::MeasuredInput {
        items: 1,
        tokens: 200_000,
    });
    let error = prepare(
        &ProviderId::new("anthropic"),
        &model(Some(64_000)),
        full,
        &ProviderRequestContext::default(),
        false,
    )
    .await
    .err()
    .unwrap();
    assert!(
        kraai_provider_core::is_context_overflow_error(&error),
        "{error}"
    );
}

fn thinking_body(system: &str) -> Value {
    json!({"system": system, "messages": [
        {"role":"user","content":[{"type":"text","text":"Hi"}]},
        {"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"sig"}]},
        {"role":"assistant","content":[
            {"type":"redacted_thinking","data":"x"},
            {"type":"thinking","thinking":"","signature":"kept"},
            {"type":"text","text":"Hello"}
        ]},
        {"role":"system","content":"Note"}
    ]})
}

#[test]
fn thinking_drops_record_only_prefix_mismatches_at_sent_paths() {
    let stale = StaleThinking::default();
    let mut body = thinking_body("A");
    let kept = thinking_blocks(&body).pop().unwrap().2;
    let drops = ThinkingDrops::new(&body, vec![7], stale.clone());
    let ids = drops.record(Some(&json!([
        {"type":"thinking_dropped","path":"messages.1.content.0","reason":"prefix_binding_mismatch"},
        {"type":"thinking_dropped","path":"messages.2.content.0","reason":"prefix_binding_mismatch"},
        {"type":"thinking_dropped","path":"messages.2.content.1","reason":"model_binding_mismatch"},
        {"type":"thinking_dropped","path":"messages.9.content.0","reason":"prefix_binding_mismatch"},
        {"type":"thinking_mismatch_allowed","path":"messages.1.content.0","reason":"prefix_binding_mismatch"}
    ])));
    assert_eq!(
        ids,
        [
            7,
            reasoning_id("sig"),
            reasoning_id("x"),
            reasoning_id("kept")
        ]
    );
    stale.remove_from(&mut body);
    assert_eq!(
        body,
        json!({"system": "A", "messages": [
            {"role":"user","content":[{"type":"text","text":"Hi"}]},
            {"role":"assistant","content":[
                {"type":"thinking","thinking":"","signature":"kept"},
                {"type":"text","text":"Hello"}
            ]},
            {"role":"system","content":"Note"}
        ]})
    );

    assert_eq!(thinking_blocks(&body), [(1, 0, kept)]);
    let mut changed = thinking_body("B");
    stale.remove_from(&mut changed);
    assert_eq!(changed, thinking_body("B"));
}

#[test]
fn reject_all_strips_the_retry_and_suppresses_replays_with_the_same_prefix() {
    let stale = StaleThinking::default();
    let mut retry = thinking_body("A");
    assert!(!stale.reject_all(&mut retry).is_empty());
    assert!(thinking_blocks(&retry).is_empty());
    assert!(stale.reject_all(&mut retry).is_empty());
    let mut again = thinking_body("A");
    stale.remove_from(&mut again);
    assert_eq!(again, retry);
    let mut changed = thinking_body("B");
    stale.remove_from(&mut changed);
    assert_eq!(changed, thinking_body("B"));
}

#[test]
fn reject_all_strips_oversized_batches_but_remembers_only_the_latest_distinct_blocks() {
    fn body(ids: impl IntoIterator<Item = usize>) -> Value {
        let content = ids
            .into_iter()
            .map(|id| json!({"type":"redacted_thinking","data":id.to_string()}))
            .collect::<Vec<_>>();
        json!({"messages":[{"role":"assistant","content":content}]})
    }

    let stale = StaleThinking::default();
    let mut retry = body((0..STALE_THINKING_CAPACITY).chain([0, STALE_THINKING_CAPACITY]));
    assert!(!stale.reject_all(&mut retry).is_empty());
    assert_eq!(retry, json!({"messages":[]}));
    {
        let cache = stale.0.read().unwrap();
        assert_eq!(cache.blocks.len(), STALE_THINKING_CAPACITY);
        assert_eq!(cache.order.len(), STALE_THINKING_CAPACITY);
    }
    let mut replay = body([0, 1, STALE_THINKING_CAPACITY, STALE_THINKING_CAPACITY + 1]);
    stale.remove_from(&mut replay);
    assert_eq!(replay, body([0, STALE_THINKING_CAPACITY + 1]));
}

#[test]
fn signed_and_redacted_thinking_is_opaque() {
    assert!(
        opaque_reasoning(&json!({"type":"thinking","thinking":"","signature":"sig"})).is_some()
    );
    assert!(opaque_reasoning(&json!({"type":"redacted_thinking","data":"x"})).is_some());
    assert!(opaque_reasoning(&json!({"type":"thinking","thinking":"Plan"})).is_none());
    assert!(
        opaque_reasoning(&json!({"type":"thinking","thinking":"Plan","signature":""})).is_none()
    );
}

#[tokio::test]
async fn the_off_level_disables_thinking_without_sending_an_effort() {
    let options = ModelOptionValues::from([(
        kraai_types::REASONING_EFFORT_OPTION_ID.into(),
        ModelOptionValue::Choice(kraai_types::THINKING_OFF.into()),
    )]);
    let prepared = prepared(request(vec![user()], true, options), false)
        .await
        .unwrap();
    assert_eq!(prepared.body["thinking"], json!({"type":"disabled"}));
    assert_eq!(prepared.body.get("output_config"), None);
    assert_eq!(prepared.headers.get(BETA_HEADER), None);
}

#[derive(Default)]
struct RecordedBounds(std::sync::Mutex<Vec<Option<ImageBounds>>>);

#[async_trait::async_trait]
impl kraai_provider_core::ImageResolver for RecordedBounds {
    async fn resolve(
        &self,
        _: &kraai_execution_types::ImageAttachment,
        bounds: Option<ImageBounds>,
    ) -> Result<Vec<u8>> {
        self.0.lock().unwrap().push(bounds);
        Ok(vec![1, 2, 3])
    }
}

#[tokio::test]
async fn a_single_large_image_is_already_sent_within_the_many_image_limit() {
    let resolver = Arc::new(RecordedBounds::default());
    let message = ConversationItem::User {
        content: kraai_types::MessageContent(vec![kraai_types::ContentPart::Image {
            image: kraai_execution_types::ImageAttachment {
                id: "a".repeat(64),
                mime_type: "image/png".into(),
                width: 3840,
                height: 2160,
                byte_length: 5_000_000,
            },
        }]),
    };
    let prepared = prepare(
        &ProviderId::new("anthropic"),
        &Model {
            supports_images: true,
            ..model(Some(64_000))
        },
        request(vec![message], false, ModelOptionValues::default()),
        &ProviderRequestContext::default().with_image_resolver(resolver.clone()),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        prepared.body.pointer("/messages/0/content/0/source/data"),
        Some(&json!("AQID"))
    );
    assert_eq!(
        *resolver.0.lock().unwrap(),
        [Some(ImageBounds {
            side: 3000,
            bytes: 7_500_000
        })]
    );
}
