use super::*;
use std::sync::Arc;

use kraai_execution_types::{ImageAttachment, ScriptExecutionOutcome, ScriptExecutionStatus};
use kraai_provider_core::{ImageResolver, ProviderRequestContext};
use kraai_types::{AssistantPhase, ScriptCall, ToolCallId};

fn provider() -> ProviderId {
    ProviderId::new("anthropic")
}

fn call(id: &str, input: &str, arguments_error: Option<&str>) -> ConversationItem {
    ConversationItem::Assistant {
        items: vec![AssistantItem::ScriptCall(ScriptCall {
            call_id: ToolCallId::new(id),
            name: "kraai_nushell".into(),
            input: input.into(),
            arguments_error: arguments_error.map(String::from),
            rewrite: None,
        })],
    }
}

fn result(id: &str, output: &str) -> ConversationItem {
    ConversationItem::ScriptResult {
        call_id: ToolCallId::new(id),
        output: output.into(),
        outcome: ScriptExecutionOutcome {
            status: ScriptExecutionStatus::Completed,
            exit_code: Some(0),
        },
        abridged: None,
    }
}

fn normalize(items: Vec<ConversationItem>) -> Conversation {
    normalize_conversation(&items, &provider(), &ResolvedImages::default()).unwrap()
}

#[test]
fn history_maps_to_alternating_turns_with_tool_results_first() {
    let conversation = normalize(vec![
        ConversationItem::System {
            text: "Be brief.".into(),
        },
        ConversationItem::FileContext {
            text: "AGENTS.md".into(),
        },
        ConversationItem::User {
            content: "Count the files.".into(),
        },
        ConversationItem::Assistant {
            items: vec![
                AssistantItem::Reasoning {
                    provider_id: provider(),
                    provider_type: "anthropic-messages".into(),
                    payload: json!({"type":"thinking","thinking":"Count.","signature":"sig"}),
                },
                AssistantItem::Reasoning {
                    provider_id: ProviderId::new("other"),
                    provider_type: "anthropic-messages".into(),
                    payload: json!({"type":"reasoning","encrypted_content":"x"}),
                },
                AssistantItem::Text {
                    phase: AssistantPhase::Commentary,
                    text: String::new(),
                },
                AssistantItem::Text {
                    phase: AssistantPhase::Commentary,
                    text: "Counting.".into(),
                },
            ],
        },
        call("toolu_1", "ls | length", None),
        ConversationItem::FileContext {
            text: "src/main.rs".into(),
        },
        result("toolu_1", "3"),
        ConversationItem::System {
            text: "The user is away.".into(),
        },
    ]);
    assert_eq!(
        conversation.system,
        vec![json!({"type":"text","text":"Be brief."})]
    );
    assert!(conversation.has_tool_history);
    assert!(!conversation.has_compaction);
    assert_eq!(
        conversation.messages,
        vec![
            json!({"role":"user","content":[
                {"type":"text","text":"AGENTS.md"},
                {"type":"text","text":"Count the files."}
            ]}),
            json!({"role":"assistant","content":[
                {"type":"thinking","thinking":"Count.","signature":"sig"},
                {"type":"text","text":"Counting."},
                {"type":"tool_use","id":"toolu_1","name":"kraai_nushell","input":{"input":"ls | length"}}
            ]}),
            json!({"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_1","content":"3"},
                {"type":"text","text":"src/main.rs"}
            ]}),
            json!({"role":"system","content":"The user is away."}),
        ]
    );
}

#[test]
fn compaction_goes_first_and_other_providers_compactions_are_dropped() {
    let block = json!({"type":"compaction","content":"Summary.","signature":"sig"});
    let conversation = normalize(vec![
        ConversationItem::System {
            text: "Be brief.".into(),
        },
        ConversationItem::User {
            content: "Earlier request".into(),
        },
        ConversationItem::Compaction {
            provider_id: ProviderId::new("other"),
            provider_type: "anthropic-messages".into(),
            payload: json!({"type":"compaction","encrypted_content":"x"}),
        },
        ConversationItem::Compaction {
            provider_id: provider(),
            provider_type: "anthropic-messages".into(),
            payload: block.clone(),
        },
        ConversationItem::User {
            content: "Continue.".into(),
        },
    ]);
    assert!(conversation.has_compaction);
    assert_eq!(
        conversation.messages,
        vec![
            json!({"role":"assistant","content":[block]}),
            json!({"role":"user","content":[
                {"type":"text","text":"Earlier request"},
                {"type":"text","text":"Continue."}
            ]}),
        ]
    );
}

#[test]
fn malformed_calls_replay_their_object_or_their_text() {
    let conversation = normalize(vec![
        ConversationItem::User {
            content: "Go.".into(),
        },
        call("toolu_1", r#"{"script":"ls"}"#, Some("bad field")),
        result("toolu_1", "error"),
        call("toolu_2", r#"{"input": "ls"#, Some("cut off")),
        result("toolu_2", "error"),
    ]);
    let inputs: Vec<_> = conversation
        .messages
        .iter()
        .filter(|message| message["role"] == "assistant")
        .map(|message| message["content"][0]["input"].clone())
        .collect();
    assert_eq!(
        inputs,
        vec![json!({"script":"ls"}), json!({"input":r#"{"input": "ls"#})]
    );
}

struct Pixels;

#[async_trait::async_trait]
impl ImageResolver for Pixels {
    async fn resolve(
        &self,
        _: &ImageAttachment,
        _: Option<kraai_execution_types::image::ImageBounds>,
    ) -> Result<Vec<u8>> {
        Ok(vec![1, 2, 3])
    }
}

#[tokio::test]
async fn images_become_base64_blocks() {
    let image = ImageAttachment {
        id: "a".repeat(64),
        mime_type: "image/png".into(),
        width: 1,
        height: 1,
        byte_length: 3,
    };
    let items = vec![ConversationItem::User {
        content: MessageContent(vec![
            ContentPart::Text {
                text: "Look.".into(),
            },
            ContentPart::Image { image },
        ]),
    }];
    let context = ProviderRequestContext::default().with_image_resolver(Arc::new(Pixels));
    let images = ResolvedImages::resolve(&items, None, &context)
        .await
        .unwrap();
    let conversation = normalize_conversation(&items, &provider(), &images).unwrap();
    assert_eq!(
        conversation.messages,
        vec![json!({"role":"user","content":[
            {"type":"text","text":"Look."},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AQID"}}
        ]})]
    );
}
