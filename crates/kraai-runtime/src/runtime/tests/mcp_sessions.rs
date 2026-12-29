use kraai_execution_types::McpRequest;
use kraai_mcp::{McpConfig, McpHost, McpManager, ServerConfig, TransportConfig};
use kraai_persistence::SessionStore;
use kraai_test_support::hang_guard;
use kraai_types::SessionId;
use serde_json::{Value, json};

use super::harness::RuntimeTestHarness;
use crate::RuntimeErrorKind;

fn config(name: &str) -> McpConfig {
    McpConfig {
        servers: [(
            name.to_owned(),
            ServerConfig {
                enabled: true,
                description: String::new(),
                startup_timeout_secs: 1,
                call_timeout_secs: 1,
                transport: TransportConfig::Stdio {
                    command: "/unused-until-discovery".into(),
                    args: Vec::new(),
                    env: [("SECRET".into(), "ephemeral-secret".into())].into(),
                    cwd: None,
                },
            },
        )]
        .into(),
        ..Default::default()
    }
}

async fn servers(harness: &RuntimeTestHarness, session: &SessionId) -> Vec<Value> {
    let mcp = harness.runtime.agent_manager.session_mcp(session);
    mcp.execute(McpRequest::Servers)
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|server| server["server"].clone())
        .collect()
}

#[tokio::test]
async fn attachments_replace_atomically_and_never_enter_session_storage() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    harness.runtime.agent_manager.set_mcp(std::sync::Arc::new(
        McpManager::new(config("configured")).unwrap(),
    ));
    let first = harness.handle.create_session().await.unwrap();
    let second = harness.handle.create_session().await.unwrap();
    harness
        .handle
        .set_session_mcp_servers(first.clone(), config("first"))
        .await
        .unwrap();
    assert_eq!(
        servers(&harness, &first).await,
        vec![json!("configured"), json!("first")]
    );
    assert_eq!(servers(&harness, &second).await, vec![json!("configured")]);
    let collision = harness
        .handle
        .set_session_mcp_servers(first.clone(), config("configured"))
        .await
        .unwrap_err();
    assert_eq!(collision.kind, RuntimeErrorKind::InvalidArgument);
    assert_eq!(
        servers(&harness, &first).await,
        vec![json!("configured"), json!("first")]
    );
    harness
        .handle
        .set_session_mcp_servers(first.clone(), config("replacement"))
        .await
        .unwrap();
    assert_eq!(
        servers(&harness, &first).await,
        vec![json!("configured"), json!("replacement")]
    );
    let persisted =
        serde_json::to_string(&harness.runtime.session_store.list().await.unwrap()).unwrap();
    assert!(!persisted.contains("ephemeral-secret"));
    assert!(!persisted.contains("replacement"));
    harness
        .handle
        .set_session_mcp_servers(first.clone(), McpConfig::default())
        .await
        .unwrap();
    assert_eq!(servers(&harness, &first).await, vec![json!("configured")]);
    harness
        .handle
        .set_session_mcp_servers(first.clone(), config("deleted"))
        .await
        .unwrap();
    harness.handle.delete_session(first.clone()).await.unwrap();
    assert_eq!(servers(&harness, &first).await, vec![json!("configured")]);
    let missing = harness
        .handle
        .set_session_mcp_servers(first, config("missing"))
        .await
        .unwrap_err();
    assert_eq!(missing.kind, RuntimeErrorKind::NotFound);
    harness.shutdown().await;
}

#[tokio::test]
async fn attachments_reject_preparing_and_queued_sessions_without_waiting() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session = harness.handle.create_session().await.unwrap();
    super::harness::hold_preparation(&harness.runtime, &session).await;
    let busy = hang_guard(
        harness
            .handle
            .set_session_mcp_servers(session.clone(), config("attached")),
    )
    .await
    .unwrap();
    assert_eq!(busy.unwrap_err().kind, RuntimeErrorKind::Conflict);
    super::harness::release_preparation(&harness.runtime, &session).await;
    super::harness::enqueue(
        &harness.runtime,
        &session,
        [super::harness::queued(
            "queued".into(),
            kraai_types::ModelId::new("mock-model"),
            kraai_types::ProviderId::new("mock"),
        )],
    )
    .await;
    let busy = harness
        .handle
        .set_session_mcp_servers(session.clone(), config("attached"))
        .await
        .unwrap_err();
    assert_eq!(busy.kind, RuntimeErrorKind::Conflict);
    super::harness::take_queue(&harness.runtime, &session).await;
    harness
        .handle
        .set_session_mcp_servers(session.clone(), config("attached"))
        .await
        .unwrap();
    assert_eq!(servers(&harness, &session).await, vec![json!("attached")]);
    harness.shutdown().await;
}

#[tokio::test]
async fn closing_on_a_queued_reply_keeps_the_controller_and_mcp_until_the_turn_ends() {
    let harness =
        RuntimeTestHarness::new(vec![vec![super::harness::ScriptedChunk::plain("done")]]).await;
    let session =
        super::harness::create_session_with_profile(&harness.handle, "test-profile").await;
    let runtime = &harness.runtime;
    runtime
        .event_tx
        .install_test_environment(&session, Some(Default::default()));
    harness
        .handle
        .set_session_mcp_servers(session.clone(), config("attached"))
        .await
        .unwrap();
    let first = super::harness::queued(
        "earlier".into(),
        kraai_types::ModelId::new("mock-model"),
        kraai_types::ProviderId::new("mock"),
    );
    let selection = first.selection.clone();
    super::harness::enqueue(runtime, &session, [first]).await;

    let mailbox = runtime
        .with_session_actor(&session, move |actor| {
            Box::pin(async move {
                let runtime = actor.runtime.clone();
                let session = actor.session_id.clone();
                let manager = runtime.agent_manager.session_mcp(&session);
                let (response, reply) = tokio::sync::oneshot::channel();
                let send = actor.send("next".into(), selection, true, Default::default(), response);
                let close = async {
                    assert_eq!(
                        reply.await.unwrap().unwrap(),
                        crate::SubmitMessageOutcome::Queued { position: 2 }
                    );
                    let request = crate::handle::Request::CloseSession {
                        session_id: session.clone(),
                    };
                    let events = &runtime.event_tx;
                    let reservation = events
                        .reserve(&request, 0, &Default::default())
                        .unwrap()
                        .unwrap();
                    let closed = events.settle(reservation, true).unwrap();
                    assert_eq!(
                        runtime.sessions.activity(&closed),
                        super::super::session::ActivityKind::Preparing
                    );
                    runtime.release_closed_session(&closed).await;
                    assert!(events.read_only(&session, Some(1)));
                    assert!(std::sync::Arc::ptr_eq(
                        &manager,
                        &runtime.agent_manager.session_mcp(&session)
                    ));
                };
                tokio::join!(biased; send, close);
                actor.test_mailbox()
            })
        })
        .await;
    hang_guard(mailbox.closed()).await.unwrap();
    assert!(!runtime.event_tx.read_only(&session, Some(1)));
    assert!(servers(&harness, &session).await.is_empty());
    harness.shutdown().await;
}
