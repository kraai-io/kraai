use std::sync::atomic::Ordering;

use kraai_persistence::ScriptExecutionStore;
use serde_json::{Value, json};

use crate::support::{Harness, Reply, prompt};

pub(super) fn assert_one_cancelled_approval(replay: &[Value]) {
    assert!(
        !replay
            .iter()
            .any(|message| message["method"] == "session/request_permission")
    );
    let mut results = replay
        .iter()
        .filter(|message| message["params"]["update"]["sessionUpdate"] == "tool_call_update");
    let result = results.next().expect("missing recovered tool result");
    assert!(results.next().is_none(), "{replay:?}");
    assert_eq!(result["params"]["update"]["status"], "failed");
    assert!(
        result
            .pointer("/params/update/content/0/content/text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("status=\"cancelled\"")),
        "{result}"
    );
}

#[tokio::test]
async fn disconnect_cancels_pending_approval_before_replay_without_prompting() {
    let mut harness = Harness::new(vec![
        Reply::Script("# timeout=10min permissions=no-sandbox\nprint 'must-not-run'".into()),
        "After restart".into(),
    ])
    .await;
    harness.initialize().await;
    let session = harness.session().await;
    harness
        .send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":prompt(&session)}))
        .await;
    harness
        .until(|value| value.get("method") == Some(&json!("session/request_permission")))
        .await;
    harness.restart().await;
    harness.initialize().await;
    let values = harness
        .request(
            3,
            "session/load",
            json!({"sessionId":session,"cwd":harness.root.path(),"mcpServers":[]}),
        )
        .await;
    assert!(
        values
            .last()
            .and_then(|value| value.get("result"))
            .is_some()
    );
    assert_one_cancelled_approval(&values);
    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 1);
    let values = harness.request(4, "session/prompt", prompt(&session)).await;
    assert!(
        values
            .iter()
            .any(|value| value.pointer("/params/update/content/text")
                == Some(&json!("After restart")))
    );
    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 2);
    harness.stop().await;
    let persistence = kraai_persistence::Persistence::open(&harness.root.path().join("state/data"))
        .await
        .unwrap();
    let executions = persistence
        .executions()
        .list_for_session(&kraai_types::SessionId::new(session.as_str()))
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    assert_eq!(
        executions.first().and_then(|execution| execution.status),
        Some(kraai_execution_types::ScriptExecutionStatus::Cancelled)
    );
}
