use super::super::*;
use super::common::{cleanup_dir, test_manager};
use super::file_context::{Build, build_with, open, say, submit, texts};
use kraai_execution_types::{ScriptExecutionOutcome, ScriptExecutionStatus, ScriptRewrites};
use kraai_script_protocol::{ToolCallResultView, render_tool_call_result};
use kraai_types::MessageContent;

pub(super) fn read_result(stdout: &str) -> ConversationItem {
    let text = render_tool_call_result(ToolCallResultView {
        status: ScriptExecutionStatus::Completed,
        exit_code: Some(0),
        elapsed_millis: None,
        stdout: stdout.as_bytes(),
        stderr: b"",
        output_bytes: Default::default(),
        diagnostic: None,
        stdout_file: None,
        stderr_file: None,
        sandbox_blocked: None,
        sandbox_hint: None,
        rewrites: &ScriptRewrites::default(),
        notices: &[],
    });
    ConversationItem::ScriptResult {
        call_id: ToolCallId::new("call"),
        output: MessageContent::from(text),
        outcome: ScriptExecutionOutcome {
            status: ScriptExecutionStatus::Completed,
            exit_code: Some(0),
        },
        abridged: None,
    }
}

pub(super) async fn replace(
    manager: &AgentManager,
    id: &MessageId,
    content: ConversationItem,
    model: Option<&str>,
) {
    let mut message = manager.message_store.get(id).await.unwrap().unwrap();
    message.content = content;
    message.generation = model.map(|model| MessageGeneration {
        options: Default::default(),
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new(model),
        max_context: None,
        usage: None,
        dropped_reasoning: Vec::new(),
        request_digest: None,
    });
    manager.message_store.save(&message).await.unwrap();
}

#[tokio::test]
async fn switching_models_drops_open_file_reads_the_other_models_reasoning_kept() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("lib.rs");
    let source: String = (0..40)
        .map(|line| format!("fn compute_{line}() -> usize {{ {line} * 1000 }}\n"))
        .collect();
    tokio::fs::write(&path, &source).await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    let read = say(&manager, &session, ChatRole::User, "read").await;
    replace(&manager, &read, read_result(&source), None).await;
    open(&manager, &session, &path).await;
    let reply = say(&manager, &session, ChatRole::Assistant, "work").await;
    let reasoning = ConversationItem::Assistant {
        items: vec![AssistantItem::Reasoning {
            provider_id: ProviderId::new("mock"),
            provider_type: "mock".into(),
            payload: serde_json::json!({"encrypted_content": "e"}),
        }],
    };
    replace(&manager, &reply, reasoning, Some("mock-model")).await;
    say(&manager, &session, ChatRole::User, "next").await;

    let left_out = "left out because the file was open";
    let same = build_with(&manager, &session, Build::default()).await;
    assert!(!texts(&same.request).join("\n").contains(left_out));
    submit(&manager, &session, "mock-model", &same).await;

    let switched = build_with(
        &manager,
        &session,
        Build {
            model: "new-model",
            ..Build::default()
        },
    )
    .await;
    assert!(texts(&switched.request).join("\n").contains(left_out));
    cleanup_dir(root).await;
}
