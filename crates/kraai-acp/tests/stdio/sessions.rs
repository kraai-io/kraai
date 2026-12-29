use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::support::{Harness, Reply, text_prompt, updates};

fn measured(text: &str, prompt: u64) -> Reply {
    Reply::Measured(
        text.into(),
        json!({"prompt_tokens": prompt, "completion_tokens": 0, "total_tokens": prompt}),
    )
}

fn result(response: &[Value]) -> &Value {
    let response = response.last().expect("missing response");
    response
        .get("result")
        .unwrap_or_else(|| panic!("expected a result: {response}"))
}

fn error(response: &[Value]) -> &str {
    response
        .last()
        .and_then(|value| value.pointer("/error/message")?.as_str())
        .unwrap_or_else(|| panic!("expected an error: {response:?}"))
}

fn text(response: &[Value]) -> String {
    updates(response, "agent_message_chunk")
        .filter_map(|update| update.pointer("/content/text")?.as_str())
        .collect()
}

fn listed(response: &[Value]) -> Vec<&str> {
    result(response)
        .get("sessions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|session| session.get("sessionId")?.as_str())
        .collect()
}

async fn fork(harness: &mut Harness, session: &str, id: u64) -> (String, Vec<Value>) {
    let params = json!({"sessionId":session,"cwd":harness.root.path(),"mcpServers":[]});
    let forked = harness.request(id, "session/fork", params).await;
    let fork = result(&forked)
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing session ID: {forked:?}"))
        .to_owned();
    (fork, forked)
}

fn user_texts(payload: &Value) -> Vec<&str> {
    payload
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|message| message.get("role") == Some(&json!("user")))
        .filter_map(|message| {
            let content = message.get("content")?;
            content
                .as_str()
                .or_else(|| content.pointer("/0/text")?.as_str())
        })
        .collect()
}

#[tokio::test]
async fn sessions_are_listed_by_folder_and_deleted() {
    let mut harness = Harness::new(vec!["One".into(), "Two".into()]).await;
    let capabilities = harness.initialize_like_t3_code().await;
    assert_eq!(
        capabilities.pointer("/result/agentCapabilities/sessionCapabilities"),
        Some(&json!({"list":{},"delete":{},"fork":{}}))
    );
    let empty = harness.session().await;
    let session = harness.session().await;
    harness
        .request(2, "session/prompt", text_prompt(&session, "Name this chat"))
        .await;
    let other = tempfile::tempdir().unwrap();
    let elsewhere = harness
        .request(
            3,
            "session/new",
            json!({"cwd":other.path(),"mcpServers":[]}),
        )
        .await;
    let elsewhere = result(&elsewhere)["sessionId"].as_str().unwrap().to_owned();
    harness
        .request(4, "session/prompt", text_prompt(&elsewhere, "Other"))
        .await;

    let all = harness.request(5, "session/list", json!({})).await;
    let mut ids = listed(&all);
    ids.sort_unstable();
    let mut expected = [session.as_str(), elsewhere.as_str()];
    expected.sort_unstable();
    assert_eq!(ids, expected);

    let here = json!({"cwd":harness.root.path()});
    let filtered = harness.request(6, "session/list", here.clone()).await;
    assert_eq!(listed(&filtered), [session.as_str()]);
    let listing = &result(&filtered)["sessions"][0];
    assert_eq!(listing["title"], "Name this chat");
    let updated_at = listing["updatedAt"].as_str().unwrap();
    assert!(
        updated_at.ends_with('Z') && updated_at.contains('T'),
        "{updated_at}"
    );
    assert!(result(&filtered).get("nextCursor").is_none());

    for (id, session) in [(7, &session), (8, &session), (9, &empty)] {
        let deleted = harness
            .request(id, "session/delete", json!({"sessionId":session}))
            .await;
        assert_eq!(result(&deleted), &json!({}));
    }
    let left = harness.request(10, "session/list", here).await;
    assert!(listed(&left).is_empty());
    let prompted = harness
        .request(11, "session/prompt", text_prompt(&session, "Gone"))
        .await;
    assert_eq!(error(&prompted), "Unknown session");
    let loaded = harness.load_session(&session, 12).await;
    assert_eq!(error(&loaded), "Unknown session");
    harness.stop().await
}

#[tokio::test]
async fn deleting_a_session_ends_its_active_prompt() {
    let mut harness = Harness::new(vec![Reply::Streaming]).await;
    harness.initialize().await;
    let session = harness.session().await;
    harness
        .send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":text_prompt(&session,"Run")}))
        .await;
    harness
        .until(|value| value.pointer("/params/update/content/text") == Some(&json!("partial")))
        .await;
    let deleted = harness
        .request(3, "session/delete", json!({"sessionId":session}))
        .await;
    assert_eq!(result(&deleted), &json!({}));
    let prompt = deleted
        .iter()
        .find(|value| value.get("id") == Some(&json!(2)))
        .unwrap_or_else(|| panic!("the prompt did not end: {deleted:?}"));
    assert_eq!(
        prompt.pointer("/result/stopReason"),
        Some(&json!("cancelled"))
    );
    harness.stop().await
}

#[tokio::test]
async fn a_fork_continues_the_conversation_apart_from_its_source() {
    let mut harness = Harness::new(vec![
        measured("First reply", 1000),
        measured("Fork reply", 1500),
        measured("Source reply", 1600),
    ])
    .await;
    harness.initialize_like_t3_code().await;
    let session = harness.session().await;
    harness
        .request(2, "session/prompt", text_prompt(&session, "Shared"))
        .await;

    let (fork, forked) = fork(&mut harness, &session, 3).await;
    assert_ne!(fork, session);
    assert!(result(&forked)["configOptions"].is_array());
    assert_eq!(updates(&forked, "user_message_chunk").count(), 0);
    assert_eq!(text(&forked), "");
    let usage: Vec<_> = updates(&forked, "usage_update")
        .map(|update| update["used"].clone())
        .collect();
    assert_eq!(usage, [json!(1000)]);

    let reply = harness
        .request(4, "session/prompt", text_prompt(&fork, "In the fork"))
        .await;
    assert_eq!(text(&reply), "Fork reply");
    let reply = harness
        .request(5, "session/prompt", text_prompt(&session, "In the source"))
        .await;
    assert_eq!(text(&reply), "Source reply");
    let payloads = harness.provider_payloads.lock().await.clone();
    for (payload, own, foreign) in [
        (&payloads[1], "In the fork", "In the source"),
        (&payloads[2], "In the source", "In the fork"),
    ] {
        let texts = user_texts(payload);
        assert!(texts.contains(&"Shared") && texts.contains(&own));
        assert!(!texts.contains(&foreign));
    }

    harness
        .request(6, "session/delete", json!({"sessionId":session}))
        .await;
    harness.restart().await;
    harness.initialize_like_t3_code().await;
    let loaded = harness.load_session(&fork, 7).await;
    assert_eq!(text(&loaded), "First replyFork reply");
    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 3);
    harness.stop().await
}

#[tokio::test]
async fn a_fork_keeps_the_model_selected_in_its_source() {
    let mut harness = Harness::new(vec!["First".into(), "Second".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    harness
        .request(
            2,
            "session/set_config_option",
            json!({"sessionId":session,"configId":"model","value":"4:mock:mock-alternate"}),
        )
        .await;
    harness
        .request(3, "session/prompt", text_prompt(&session, "Source"))
        .await;

    let (fork, forked) = fork(&mut harness, &session, 4).await;
    assert_eq!(
        result(&forked).pointer("/configOptions/0/currentValue"),
        Some(&json!("4:mock:mock-alternate"))
    );
    harness
        .request(5, "session/prompt", text_prompt(&fork, "Fork"))
        .await;
    let models: Vec<_> = harness
        .provider_payloads
        .lock()
        .await
        .iter()
        .map(|payload| payload["model"].clone())
        .collect();
    assert_eq!(models, ["mock-alternate", "mock-alternate"]);
    harness.stop().await
}

#[tokio::test]
async fn unknown_and_running_sessions_are_not_forked() {
    let mut harness = Harness::new(vec![Reply::Streaming]).await;
    harness.initialize().await;
    let session = harness.session().await;
    harness
        .send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":text_prompt(&session,"Run")}))
        .await;
    harness
        .until(|value| value.pointer("/params/update/content/text") == Some(&json!("partial")))
        .await;
    for (id, source, expected) in [
        (3, session.as_str(), "while a turn is running"),
        (4, "missing", "Session not found"),
    ] {
        let params = json!({"sessionId":source,"cwd":harness.root.path(),"mcpServers":[]});
        let response = harness.request(id, "session/fork", params).await;
        assert!(error(&response).contains(expected), "{response:?}");
    }
    let sessions = harness.request(5, "session/list", json!({})).await;
    assert_eq!(listed(&sessions), [session.as_str()]);
    harness.stop().await
}

#[tokio::test]
async fn compact_summarizes_the_conversation_and_shrinks_the_reported_context() {
    let mut harness = Harness::new(vec![
        measured("First reply", 40_000),
        measured("Second reply", 50_000),
        measured("The summary", 50_100),
        measured("Third reply", 3000),
    ])
    .await;
    harness.configure_model("max_context = 1000000").await;
    harness.restart().await;
    harness.initialize_like_t3_code().await;
    let created = harness
        .request(
            1,
            "session/new",
            json!({"cwd":harness.root.path(),"mcpServers":[]}),
        )
        .await;
    let commands: Vec<_> = updates(&created, "available_commands_update")
        .flat_map(|update| update["availableCommands"].as_array().unwrap())
        .map(|command| command["name"].clone())
        .collect();
    assert_eq!(commands, ["undo", "compact"]);
    let session = result(&created)["sessionId"].as_str().unwrap().to_owned();

    let early = harness
        .request(2, "session/prompt", text_prompt(&session, "/compact"))
        .await;
    assert_eq!(text(&early), "Nothing to compact yet.");
    assert_eq!(result(&early)["stopReason"], "end_turn");
    for (id, prompt) in [(3, "One"), (4, "Two")] {
        harness
            .request(id, "session/prompt", text_prompt(&session, prompt))
            .await;
    }

    let compacted = harness
        .request(5, "session/prompt", text_prompt(&session, "/compact"))
        .await;
    assert_eq!(result(&compacted)["stopReason"], "end_turn");
    assert_eq!(result(&compacted)["usage"]["inputTokens"], 50_100);
    assert_eq!(text(&compacted), "");
    let statuses: Vec<_> = updates(&compacted, "compaction_update")
        .map(|update| update["status"].clone())
        .collect();
    assert_eq!(statuses, ["in_progress", "completed"]);
    let used = updates(&compacted, "usage_update")
        .last()
        .and_then(|update| update["used"].as_u64())
        .expect("missing usage");
    assert!((1..10_000).contains(&used), "{used}");

    harness.restart().await;
    harness.initialize_like_t3_code().await;
    let loaded = harness.load_session(&session, 6).await;
    assert_eq!(text(&loaded), "First replySecond reply");
    let reloaded: Vec<_> = updates(&loaded, "usage_update")
        .map(|update| update["used"].clone())
        .collect();
    assert_eq!(reloaded, [json!(used)]);

    let next = harness
        .request(7, "session/prompt", text_prompt(&session, "Three"))
        .await;
    assert_eq!(text(&next), "Third reply");
    let payloads = harness.provider_payloads.lock().await.clone();
    let sent = payloads[3].to_string();
    assert!(sent.contains("The summary") && sent.contains("Second reply"));
    assert!(!sent.contains("First reply"));
    harness.stop().await
}

#[tokio::test]
async fn a_prompt_sent_while_a_script_runs_joins_the_same_turn() {
    let mut harness = Harness::new(vec![
        Reply::Script("# permissions=no-sandbox\n'script output'".into()),
        "Steered".into(),
    ])
    .await;
    harness.initialize().await;
    let session = harness.session().await;
    harness
        .send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":text_prompt(&session,"Start")}))
        .await;
    let pending = harness
        .until(|value| value.get("method") == Some(&json!("session/request_permission")))
        .await;
    let approval = pending.last().unwrap()["id"].clone();

    harness
        .send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":text_prompt(&session,"Change course")}))
        .await;
    let first = harness
        .until(|value| value.get("id") == Some(&json!(2)))
        .await;
    assert_eq!(result(&first)["stopReason"], "end_turn");
    harness
        .send(json!({"jsonrpc":"2.0","id":approval,"result":{"outcome":{"outcome":"selected","optionId":"allow"}}}))
        .await;
    let steered = harness
        .until(|value| value.get("id") == Some(&json!(3)))
        .await;
    assert_eq!(result(&steered)["stopReason"], "end_turn");
    assert_eq!(text(&steered), "Steered");
    assert_eq!(updates(&steered, "user_message_chunk").count(), 0);

    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 2);
    let payloads = harness.provider_payloads.lock().await.clone();
    let sent = payloads[1].to_string();
    assert!(sent.contains("script output") && sent.contains("Change course"));
    harness.stop().await
}

#[tokio::test]
async fn a_cancelled_compaction_leaves_the_conversation_as_it_was() {
    let mut harness = Harness::new(vec![
        "First reply".into(),
        "Second reply".into(),
        Reply::Streaming,
        "Third reply".into(),
    ])
    .await;
    harness.initialize_like_t3_code().await;
    let session = harness.session().await;
    for (id, prompt) in [(2, "One"), (3, "Two")] {
        harness
            .request(id, "session/prompt", text_prompt(&session, prompt))
            .await;
    }
    harness
        .send(json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":text_prompt(&session,"/compact")}))
        .await;
    harness
        .until(|value| value.pointer("/params/update/status") == Some(&json!("in_progress")))
        .await;
    kraai_test_support::hang_guard(async {
        while harness.model_requests.load(Ordering::SeqCst) < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    harness
        .send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}))
        .await;
    let cancelled = harness
        .until(|value| value.get("id") == Some(&json!(4)))
        .await;
    assert_eq!(result(&cancelled)["stopReason"], "cancelled");
    let statuses: Vec<_> = updates(&cancelled, "compaction_update")
        .map(|update| update["status"].clone())
        .collect();
    assert_eq!(statuses, ["cancelled"]);

    let next = harness
        .request(5, "session/prompt", text_prompt(&session, "Three"))
        .await;
    assert_eq!(text(&next), "Third reply");
    let payloads = harness.provider_payloads.lock().await.clone();
    assert!(payloads.last().unwrap().to_string().contains("First reply"));
    harness.stop().await
}
