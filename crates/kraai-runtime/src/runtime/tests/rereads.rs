use kraai_execution_types::ScriptExecutionStatus;
use kraai_types::{ConversationItem, SessionId};

use super::harness::{RuntimeTestHarness, ScriptedChunk, create_session_with_profile};
use crate::Event;

const READ: &str = "# permissions=workspace-write\nopen --raw lib.rs";

async fn finish_pending_script(
    harness: &RuntimeTestHarness,
    session_id: &SessionId,
    count: usize,
    stdout: &str,
) {
    harness
        .events
        .wait_for("script approval", |events| {
            events
                .iter()
                .filter(|event| matches!(event, Event::ScriptApprovalRequested { session_id: id, .. } if id == session_id))
                .count()
                >= count
        })
        .await;
    let stdout = stdout.as_bytes().to_vec();
    harness
        .runtime
        .with_session_actor(session_id, move |actor| {
            Box::pin(async move {
                let pending = actor.take_pending_approval().expect("pending script");
                let store = actor.runtime.execution_store.clone();
                store
                    .mark_running(&pending.request.id)
                    .await
                    .expect("start execution");
                let record = store
                    .finish(
                        &pending.request.id,
                        kraai_persistence::ScriptExecutionCompletion {
                            status: ScriptExecutionStatus::Completed,
                            exit_code: Some(0),
                            sandbox_denied: false,
                            sandbox_hint: None,
                            error: None,
                            stdout,
                            stderr: Vec::new(),
                            output_bytes: Default::default(),
                        },
                    )
                    .await
                    .expect("finish execution");
                let output = store.read_output(&record.id).await.expect("read output");
                actor
                    .finish_script(super::super::script_execution::CompletedScriptExecution {
                        record,
                        output,
                    })
                    .await
                    .expect("finish script");
            })
        })
        .await;
}

fn script_results(items: &[ConversationItem]) -> Vec<String> {
    items
        .iter()
        .filter(|item| matches!(item, ConversationItem::ScriptResult { .. }))
        .map(|item| item.display_text().into_owned())
        .collect()
}

#[tokio::test]
async fn rereading_an_unchanged_file_sends_the_model_a_pointer() {
    let harness = RuntimeTestHarness::new(vec![
        vec![ScriptedChunk::native_call("call-1", READ)],
        vec![ScriptedChunk::native_call("call-2", READ)],
        vec![ScriptedChunk::plain("done")],
    ])
    .await;
    let file: String = (1..=40)
        .map(|line| format!("pub fn function_{line}() -> usize {{ {line} * 1000 }}\n"))
        .collect();
    tokio::fs::write(harness.data_dir.join("workspace/lib.rs"), &file)
        .await
        .unwrap();
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    harness
        .handle
        .send_message(
            session_id.clone(),
            "read it".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    finish_pending_script(&harness, &session_id, 1, &file).await;
    finish_pending_script(&harness, &session_id, 2, &file).await;
    let events = harness
        .events
        .wait_for("turn completed", |events| {
            events.iter().any(|event| matches!(event, Event::TurnCompleted { session_id: id } if id == &session_id))
        })
        .await;

    let requests = harness.provider_requests.lock().unwrap().clone();
    let sent = script_results(&requests[2].messages);
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains(&file));
    assert!(!sent[1].contains(&file));
    assert!(
        sent[1].contains("[lib.rs lines 1-40 unchanged since you read them 1 tool result ago]")
    );

    let shown: Vec<_> = events
        .iter()
        .filter_map(|event| {
            if let Event::ScriptResultReady { output, .. } = event {
                Some(output.display_text().into_owned())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(shown.len(), 2);
    assert!(shown.iter().all(|text| text.contains(&file)));
    harness.shutdown().await;
}
