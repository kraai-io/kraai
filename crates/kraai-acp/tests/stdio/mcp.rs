pub mod fixture;

use serde_json::{Value, json};

use crate::support::{Harness, Reply, text_prompt, updates};
use fixture::{HttpFixture, execute, load, session, tool_status};

fn script(value: &str) -> Reply {
    Reply::Script(format!(
        "# timeout=10min permissions=no-sandbox\nkraai-mcp call attached echo {{value: '{value}'}}"
    ))
}

#[tokio::test]
async fn reconnect_attaches_only_the_servers_supplied_by_the_client() {
    let fixture = HttpFixture::new("ACP reconnected HTTP echo").await;
    let mut harness = Harness::new(vec![
        script("before restart"),
        "done".into(),
        script("not attached"),
        "unavailable".into(),
        script("reattached"),
        "done again".into(),
    ])
    .await;
    harness.initialize().await;
    let id = session(&mut harness, json!([fixture.config()])).await;
    assert!(tool_status(&execute(&mut harness, &id).await, "completed"));
    harness.restart().await;
    harness.initialize().await;
    load(&mut harness, &id, json!([])).await;
    assert!(tool_status(&execute(&mut harness, &id).await, "failed"));
    load(&mut harness, &id, json!([fixture.config()])).await;
    assert!(tool_status(&execute(&mut harness, &id).await, "completed"));
    let calls = fixture.calls.lock().await.clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls
            .last()
            .and_then(|call| call.pointer("/params/arguments/value")),
        Some(&json!("reattached"))
    );
    harness.stop().await
}

#[tokio::test]
async fn a_prompt_after_loading_resumes_the_stored_queue_with_the_supplied_servers() {
    use kraai_types::{ModelId, ModelSelection, ProviderId, SessionId};

    for attached in [false, true] {
        let fixture = HttpFixture::new("ACP resumed queue HTTP echo").await;
        let mut harness = Harness::new(vec![script("resumed"), "done".into()]).await;
        harness.initialize().await;
        let id = session(&mut harness, json!([])).await;
        harness.stop().await;
        let stored = SessionId::new(id.as_str());
        let persistence =
            kraai_persistence::Persistence::open(&harness.root.path().join("state/data"))
                .await
                .unwrap();
        let sessions = persistence.sessions();
        sessions.claim_turn(&stored).await.unwrap();
        let queued = kraai_persistence::QueuedMessage {
            content: "left in the queue".into(),
            selection: ModelSelection {
                provider_id: ProviderId::new("mock"),
                model_id: ModelId::new("mock-model"),
                options: Default::default(),
            },
        };
        sessions.enqueue_message(&stored, &queued).await.unwrap();
        assert!(sessions.release_turn(&stored).await.unwrap());
        drop(persistence);

        harness.start();
        harness.initialize().await;
        let servers = if attached {
            json!([fixture.config()])
        } else {
            json!([])
        };
        load(&mut harness, &id, servers).await;
        let instructions = harness.root.path().join("AGENTS.md");
        tokio::fs::write(&instructions, [0xff]).await.unwrap();
        let failed = harness
            .request(50, "session/prompt", text_prompt(&id, "retry"))
            .await;
        assert!(failed.last().unwrap().get("error").is_some(), "{failed:?}");
        tokio::fs::remove_file(&instructions).await.unwrap();
        let values = execute(&mut harness, &id).await;
        let sent = harness.provider_payloads.lock().await[0].to_string();
        for message in ["left in the queue", "retry"] {
            assert!(sent.contains(message), "{sent}");
        }
        let status = if attached { "completed" } else { "failed" };
        assert!(tool_status(&values, status), "{values:?}");
        assert_eq!(fixture.calls.lock().await.len(), usize::from(attached));
        let users: Vec<_> = updates(&values, "user_message_chunk")
            .filter_map(|update| update.pointer("/content/text"))
            .collect();
        assert_eq!(users, [&json!("left in the queue")]);
        harness.stop().await;
    }
}

#[tokio::test]
async fn http_attachments_call_tools_with_headers_and_remain_session_scoped() {
    let first = HttpFixture::new("ACP first HTTP echo").await;
    let replacement = HttpFixture::new("ACP replacement HTTP echo").await;
    let mut harness = Harness::new(vec![
        script("first"),
        "first done".into(),
        script("isolated"),
        "isolated done".into(),
        script("replacement"),
        "replacement done".into(),
        script("cleared"),
        "cleared done".into(),
    ])
    .await;
    let initialized = harness.initialize().await;
    assert_eq!(
        initialized.pointer("/result/agentCapabilities/mcpCapabilities/http"),
        Some(&json!(true))
    );
    assert_ne!(
        initialized.pointer("/result/agentCapabilities/mcpCapabilities/sse"),
        Some(&json!(true))
    );
    let attached = session(&mut harness, json!([first.config()])).await;
    let isolated = session(&mut harness, json!([])).await;
    assert!(tool_status(
        &execute(&mut harness, &attached).await,
        "completed"
    ));
    assert!(
        harness
            .provider_payloads
            .lock()
            .await
            .first()
            .is_some_and(|payload| payload.to_string().contains("ACP first HTTP echo"))
    );
    assert!(tool_status(
        &execute(&mut harness, &isolated).await,
        "failed"
    ));
    let payloads = harness.provider_payloads.lock().await.clone();
    assert!(
        payloads
            .get(2)
            .is_some_and(|payload| !payload.to_string().contains("ACP first HTTP echo"))
    );
    load(&mut harness, &attached, json!([replacement.config()])).await;
    assert!(tool_status(
        &execute(&mut harness, &attached).await,
        "completed"
    ));
    let payloads = harness.provider_payloads.lock().await.clone();
    let replacement_prompt = payloads.get(4).expect("missing replacement prompt");
    let mcp_instructions = replacement_prompt
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(Value::to_string)
        .rfind(|message| message.contains("Available MCP"))
        .expect("missing MCP instructions");
    assert!(mcp_instructions.contains("replaces the earlier one"));
    assert!(mcp_instructions.contains("ACP replacement HTTP echo"));
    assert!(!mcp_instructions.contains("ACP first HTTP echo"));
    load(&mut harness, &attached, json!([])).await;
    assert!(tool_status(
        &execute(&mut harness, &attached).await,
        "failed"
    ));
    let calls = first.calls.lock().await.clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls
            .first()
            .and_then(|call| call.pointer("/params/arguments/value")),
        Some(&json!("first"))
    );
    let calls = replacement.calls.lock().await.clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls
            .first()
            .and_then(|call| call.pointer("/params/arguments/value")),
        Some(&json!("replacement"))
    );
    harness.stop().await
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_attachment_uses_owner_env_and_exits_on_clear_and_disconnect() {
    let mut harness = Harness::new_with_env(
        vec![
            script("stdio"),
            "done".into(),
            script("after reload"),
            "done again".into(),
            script("new owner"),
            "finished".into(),
        ],
        &[
            ("ACP_MCP_OWNER", "launcher"),
            ("ACP_MCP_LAUNCHER_ONLY", "present"),
        ],
    )
    .await;
    harness.initialize().await;
    harness.session().await;
    let launcher = crate::shared_runtime::Client::spawn_with_env(
        harness.root.path(),
        &[("ACP_MCP_OWNER", "peer"), ("ACP_MCP_VALUE", "peer default")],
    )
    .activate(&mut harness);
    harness.initialize().await;
    let server = fixture::StdioFixture::new(&harness);
    let id = session(&mut harness, json!([server.config()])).await;
    let values = execute(&mut harness, &id).await;
    assert!(tool_status(&values, "completed"));
    assert!(values.iter().any(|value| {
        value
            .pointer("/params/update/content/0/content/text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("stdio env received"))
    }));
    assert!(
        harness
            .provider_payloads
            .lock()
            .await
            .first()
            .is_some_and(|payload| payload.to_string().contains("ACP stdio attached echo"))
    );
    assert_eq!(
        tokio::fs::read_to_string(&server.record).await.unwrap(),
        format!(
            "{}\nstdio env received\npeer\nunset\ncalled\n",
            tokio::fs::canonicalize(harness.root.path())
                .await
                .unwrap()
                .display()
        )
    );
    let pid = server.pid().await;
    load(&mut harness, &id, json!([])).await;
    server.wait_for_exit(&pid).await;
    load(&mut harness, &id, json!([server.config()])).await;
    assert!(tool_status(&execute(&mut harness, &id).await, "completed"));
    let pid = server.pid().await;
    harness.stop().await;
    server.wait_for_exit(&pid).await;

    launcher.activate(&mut harness);
    load(&mut harness, &id, json!([server.config()])).await;
    assert!(tool_status(&execute(&mut harness, &id).await, "completed"));
    assert!(
        tokio::fs::read_to_string(&server.record)
            .await
            .unwrap()
            .ends_with("\nstdio env received\nlauncher\npresent\ncalled\n")
    );
    harness.stop().await
}

#[tokio::test]
async fn invalid_attachment_replacement_leaves_existing_session_usable() {
    let fixture = HttpFixture::new("ACP retained HTTP echo").await;
    let mut harness = Harness::new(vec![script("retained"), "done".into()]).await;
    harness.initialize().await;
    let id = session(&mut harness, json!([fixture.config()])).await;
    for servers in [
        json!([fixture.config(), fixture.config()]),
        json!([{"name":"sse","type":"sse","url":fixture.url,"headers":[]}]),
        json!([{"name":"relative","command":"relative","args":[],"env":[]}]),
        json!([{"name":"bad-env","command":"/unused","args":[],"env":[{"name":"","value":"x"}]}]),
        json!([{"name":"bad-header","type":"http","url":fixture.url,"headers":[{"name":"X-Test","value":"a\nb"}]}]),
        json!([{"name":"duplicate-header","type":"http","url":fixture.url,"headers":[{"name":"X-Test","value":"a"},{"name":"x-test","value":"b"}]}]),
        json!([{"name":"bad-url","type":"http","url":"file:///unused","headers":[]}]),
    ] {
        let values = harness
            .request(
                12,
                "session/load",
                json!({"sessionId":id,"cwd":harness.root.path(),"mcpServers":servers}),
            )
            .await;
        assert_eq!(
            values.last().and_then(|value| value.pointer("/error/code")),
            Some(&json!(-32602)),
            "{values:?}"
        );
    }
    assert!(tool_status(&execute(&mut harness, &id).await, "completed"));
    assert_eq!(fixture.calls.lock().await.len(), 1);
    harness.stop().await
}
