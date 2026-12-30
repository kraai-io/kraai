use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::support::{Harness, Reply, text_prompt, updates};

fn notice<'a>(response: &'a [Value], text: &str) -> Option<&'a Value> {
    updates(response, "tool_call").find(|update| {
        update
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|title| title.contains(text))
    })
}

#[tokio::test]
async fn output_limit_stop_is_shown_as_a_completed_notice() {
    let mut harness = Harness::new(vec![Reply::Truncated("Cut off".into())]).await;
    harness.initialize().await;
    let session = harness.session().await;

    let response = harness
        .request(2, "session/prompt", text_prompt(&session, "Run the task"))
        .await;
    assert_eq!(
        response
            .last()
            .and_then(|value| value.pointer("/result/stopReason")),
        Some(&json!("end_turn"))
    );
    let reply = updates(&response, "agent_message_chunk")
        .filter_map(|update| update.pointer("/content/text").and_then(Value::as_str))
        .collect::<String>();
    assert_eq!(reply, "Cut off");
    let notice = notice(&response, "output token limit").expect("missing notice");
    assert_eq!(notice.get("status"), Some(&json!("completed")));
    harness.stop().await
}

async fn compacting_turn(t3_code: bool) -> (Harness, Vec<Value>) {
    let mut harness = Harness::new(vec!["First".into(), "Summary".into(), "Second".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    harness
        .request(2, "session/prompt", text_prompt(&session, "Start"))
        .await;
    let tokens = harness
        .provider_payloads
        .lock()
        .await
        .first()
        .expect("missing first model request")
        .to_string()
        .len()
        / 4;
    harness
        .configure_model(&format!("max_context = {}", tokens * 4))
        .await;
    harness.restart().await;
    if t3_code {
        harness.initialize_like_t3_code().await;
    } else {
        harness.initialize().await;
    }
    harness.load_session(&session, 3).await;

    let response = harness
        .request(
            4,
            "session/prompt",
            text_prompt(&session, &"filler ".repeat(tokens * 10 / 7)),
        )
        .await;
    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 3);
    assert!(
        updates(&response, "agent_message_chunk")
            .any(|update| update.pointer("/content/text") == Some(&json!("Second")))
    );
    (harness, response)
}

#[tokio::test]
async fn compaction_is_shown_as_notices_without_client_support() {
    let (mut harness, response) = compacting_turn(false).await;
    assert_eq!(updates(&response, "compaction_update").count(), 0);
    for text in ["Compacting", "compacted"] {
        notice(&response, text).unwrap_or_else(|| panic!("missing notice: {text}"));
    }
    harness.stop().await
}

#[tokio::test]
async fn rate_limit_retries_show_one_row_that_completes_when_the_reply_starts() {
    let mut harness = Harness::new(vec![Reply::RateLimited, "Done".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;

    let response = harness
        .request(2, "session/prompt", text_prompt(&session, "Start"))
        .await;
    let rows = updates(&response, "tool_call").collect::<Vec<_>>();
    let [row] = rows.as_slice() else {
        panic!("expected one retry row, got {rows:?}");
    };
    assert_eq!(row.get("status"), Some(&json!("in_progress")));
    assert!(
        row.get("title")
            .and_then(Value::as_str)
            .is_some_and(|title| title.contains("429"))
    );
    let position = |predicate: &dyn Fn(&Value) -> bool| {
        response
            .iter()
            .filter_map(|value| value.pointer("/params/update"))
            .position(predicate)
    };
    let completed = position(&|update| {
        update.get("toolCallId") == row.get("toolCallId")
            && update.get("status") == Some(&json!("completed"))
    })
    .expect("retry row never completed");
    let reply = position(&|update| update.pointer("/content/text") == Some(&json!("Done")))
        .expect("missing reply");
    assert!(completed < reply);
    harness.stop().await
}

#[tokio::test]
async fn t3_code_gets_compaction_as_one_updating_entry() {
    let (mut harness, response) = compacting_turn(true).await;
    let compactions = updates(&response, "compaction_update").collect::<Vec<_>>();
    let [running, completed] = compactions.as_slice() else {
        panic!("expected two compaction updates, got {compactions:?}");
    };
    assert_eq!(running.get("status"), Some(&json!("in_progress")));
    assert_eq!(completed.get("status"), Some(&json!("completed")));
    assert!(running.get("compactionId").is_some_and(Value::is_string));
    assert_eq!(running.get("compactionId"), completed.get("compactionId"));
    assert_eq!(updates(&response, "tool_call").count(), 0);
    harness.stop().await
}

#[tokio::test]
async fn t3_code_gets_notices_instead_of_tool_calls() {
    let mut harness = Harness::new(vec![Reply::Truncated("Cut off".into())]).await;
    harness.initialize_like_t3_code().await;
    let session = harness.session().await;
    let response = harness
        .request(2, "session/prompt", text_prompt(&session, "Run the task"))
        .await;
    let notices = updates(&response, "notice").collect::<Vec<_>>();
    let [notice] = notices.as_slice() else {
        panic!("expected one notice, got {notices:?}");
    };
    assert_eq!(notice.get("severity"), Some(&json!("info")));
    assert!(
        notice
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|title| title.contains("output token limit"))
    );
    assert_eq!(updates(&response, "tool_call").count(), 0);
    harness.stop().await
}
