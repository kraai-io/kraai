use super::*;
use futures::TryStreamExt;
use kraai_provider_core::{DynamicValue, ScriptToolDefinition, StopReason};
use kraai_test_support::http;
use kraai_types::{ConversationItem, ScriptCall, ToolCallId};
use serde_json::{Value, json};

fn config(base_url: &str) -> DynamicConfig {
    DynamicConfig::from([
        ("base_url".into(), DynamicValue::from(base_url)),
        ("api_key".into(), DynamicValue::from("fixture-key")),
    ])
}

#[test]
fn base_url_defaults_to_openai_and_rejects_urls_that_cannot_take_a_path() {
    let pricing = (OpenAiResponsesFactory::pricing_policy().catalog)(&DynamicConfig::new());
    assert_eq!(pricing.api.as_deref(), Some(DEFAULT_BASE_URL));
    assert_eq!(pricing.provider.as_deref(), Some("openai"));
    let proxied =
        (OpenAiResponsesFactory::pricing_policy().catalog)(&config("http://proxy.test/v1/"));
    assert_eq!(proxied.api.as_deref(), Some("http://proxy.test/v1"));
    assert_eq!(proxied.provider.as_deref(), Some("openai"));
    for url in [
        "",
        "  ",
        "http://proxy.test/v1",
        "https://api.openai.com/v1/",
    ] {
        assert!(
            OpenAiResponsesFactory::validate_provider_config(&config(url)).is_empty(),
            "{url}"
        );
    }
    for url in [
        "file:///tmp/v1",
        "https://proxy.test/v1?key=value",
        "https://proxy.test/v1#fragment",
    ] {
        assert!(
            !OpenAiResponsesFactory::validate_provider_config(&config(url)).is_empty(),
            "{url}"
        );
        assert!(OpenAiResponsesFactory::create(ProviderId::new("openai"), config(url)).is_err());
    }
}

#[tokio::test]
async fn requests_go_to_the_responses_endpoint_with_a_raw_script_tool() {
    let models = json!({"object": "list", "data": [
        {"id": "gpt-test", "object": "model", "owned_by": "system"},
        {"id": "tts-test", "object": "model", "owned_by": "system"}
    ]})
    .to_string();
    let events = [
        json!({"type": "response.output_item.done", "item": {
            "type": "custom_tool_call", "call_id": "call-1", "name": "kraai_nushell", "input": "ls | length"
        }}),
        json!({"type": "response.completed", "response": {"usage": {
            "input_tokens": 100, "output_tokens": 20
        }}}),
    ]
    .into_iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect::<String>();
    let (base_url, server) = http::scripted("/v1", vec![("200 OK", models), ("200 OK", events)])
        .await
        .unwrap();
    let mut provider =
        OpenAiResponsesProvider::new(ProviderId::new("openai"), &config(&base_url)).unwrap();
    let id = ModelId::new("gpt-test");
    provider
        .register_model(ModelConfig {
            id: id.clone(),
            provider_id: ProviderId::new("openai"),
            options: Vec::new(),
            remove_options: Vec::new(),
            config: DynamicConfig::new(),
        })
        .await
        .unwrap();
    provider.refresh_model_list().await.unwrap();
    assert_eq!(
        provider
            .list_models()
            .await
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>(),
        std::slice::from_ref(&id)
    );
    let events = provider
        .generate_reply_stream(
            &id,
            ProviderRequest {
                measured: None,
                messages: [
                    ConversationItem::System {
                        text: "Be brief.".into(),
                    },
                    ConversationItem::User {
                        content: "Count the files.".into(),
                    },
                ]
                .map(kraai_provider_core::RequestItem::from)
                .into(),
                script_tool: Some(ScriptToolDefinition::nushell()),
                options: Default::default(),
            },
            &ProviderRequestContext::with_prompt_cache_key("session".into()),
        )
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        events.first(),
        Some(&ProviderStreamEvent::ScriptCall(ScriptCall {
            call_id: ToolCallId::new("call-1"),
            name: ScriptToolDefinition::NAME.into(),
            input: "ls | length".into(),
            arguments_error: None,
            rewrite: None,
        }))
    );
    assert_eq!(
        events.last(),
        Some(&ProviderStreamEvent::Finished {
            stop_reason: StopReason::ToolCall
        })
    );

    let requests = server.await.unwrap().unwrap();
    let [list, generate] = requests.as_slice() else {
        panic!("expected two requests, got {}", requests.len());
    };
    assert!(list.starts_with("GET /v1/models HTTP/1.1\r\n"));
    assert!(generate.starts_with("POST /v1/responses HTTP/1.1\r\n"));
    for request in [list, generate] {
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer fixture-key\r\n")
        );
    }
    let (headers, body) = generate.split_once("\r\n\r\n").unwrap();
    let headers = headers.to_ascii_lowercase();
    for name in ["session-id", "x-client-request-id"] {
        assert_eq!(
            headers
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{name}: "))),
            Some("session"),
            "{name}"
        );
    }
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(
        body,
        json!({
            "model": "gpt-test",
            "input": [
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_text", "text": "Be brief."}
                ]},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "Count the files."}
                ]}
            ],
            "tools": [{
                "type": "custom",
                "name": ScriptToolDefinition::NAME,
                "description": ScriptToolDefinition::nushell().description
            }],
            "tool_choice": "auto",
            "parallel_tool_calls": false,
            "stream": true,
            "store": false,
            "prompt_cache_key": "session"
        })
    );
}

#[tokio::test]
async fn reasoning_requests_keep_the_model_default_reasoning_context() {
    let events = format!(
        "data: {}\n\n",
        json!({"type": "response.completed", "response": {"usage": {"input_tokens": 1, "output_tokens": 1}}})
    );
    let (base_url, server) = http::scripted("/v1", vec![("200 OK", events)])
        .await
        .unwrap();
    let mut provider =
        OpenAiResponsesProvider::new(ProviderId::new("openai"), &config(&base_url)).unwrap();
    let id = ModelId::new("gpt-test");
    provider
        .register_model(ModelConfig {
            id: id.clone(),
            provider_id: ProviderId::new("openai"),
            options: vec![kraai_provider_core::reasoning_effort_option(
                ModelOptionsProtocol::OpenAiResponses,
                ["low", "high"].map(String::from),
            )],
            remove_options: Vec::new(),
            config: DynamicConfig::new(),
        })
        .await
        .unwrap();
    let options = kraai_types::ModelOptionValues::from([(
        kraai_types::REASONING_EFFORT_OPTION_ID.into(),
        kraai_types::ModelOptionValue::Choice("high".into()),
    )]);
    provider
        .generate_reply_stream(
            &id,
            ProviderRequest {
                measured: None,
                messages: [ConversationItem::User {
                    content: "Hello".into(),
                }]
                .map(kraai_provider_core::RequestItem::from)
                .into(),
                script_tool: None,
                options,
            },
            &ProviderRequestContext::default(),
        )
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let requests = server.await.unwrap().unwrap();
    let (_, body) = requests.first().unwrap().split_once("\r\n\r\n").unwrap();
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body.get("reasoning"), Some(&json!({"effort": "high"})));
    assert_eq!(
        body.get("include"),
        Some(&json!(["reasoning.encrypted_content"]))
    );
}
