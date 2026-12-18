use super::*;
use kraai_types::ScriptCall;
use kraai_types::ToolCallId;
use serde_json::json;

fn reasoning(provider_id: &ProviderId, provider_type: &str, text: &str) -> AssistantItem {
    AssistantItem::Reasoning {
        provider_id: provider_id.clone(),
        provider_type: provider_type.into(),
        payload: json!({"opaque": text}),
    }
}

fn compaction(provider_id: &ProviderId, provider_type: &str, text: &str) -> ConversationItem {
    ConversationItem::Compaction {
        provider_id: provider_id.clone(),
        provider_type: provider_type.into(),
        payload: json!({"opaque": text}),
    }
}

#[test]
fn provider_switch_discards_only_foreign_opaque_items() {
    let own = ProviderId::new("own");
    let other = ProviderId::new("other");
    let call = AssistantItem::ScriptCall(ScriptCall {
        call_id: ToolCallId::new("call"),
        name: "kraai_nushell".into(),
        input: "ls".into(),
        arguments_error: None,
        rewrite: None,
    });
    let result = ConversationItem::ScriptResult {
        outcome: kraai_execution_types::ScriptExecutionOutcome {
            status: kraai_execution_types::ScriptExecutionStatus::Completed,
            exit_code: Some(0),
        },
        call_id: ToolCallId::new("call"),
        output: "files".into(),
        abridged: None,
    };
    let prepared = prepare_history(
        [
            compaction(&other, "responses", "other provider"),
            compaction(&own, "chat", "own id, other type"),
            compaction(&own, "responses", "own"),
            ConversationItem::Assistant {
                items: vec![
                    reasoning(&other, "responses", "other provider"),
                    reasoning(&own, "chat", "own id, other type"),
                    reasoning(&own, "responses", "own"),
                    call.clone(),
                ],
            },
            result.clone(),
        ],
        &own,
        "responses",
    )
    .collect::<Vec<_>>();
    assert_eq!(
        prepared,
        vec![
            compaction(&own, "responses", "own"),
            ConversationItem::Assistant {
                items: vec![reasoning(&own, "responses", "own"), call]
            },
            result
        ]
    );
}
