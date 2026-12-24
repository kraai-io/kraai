use super::super::*;
use super::common::{cleanup_dir, open_persistence, record_sent, test_manager};
use kraai_execution_types::{EscalationPolicy, SandboxCapability, SandboxPermissionSet};

const PROFILES: &str = r#"
[[profiles]]
id = "alpha"
display_name = "Alpha"
extends = "coding"
system_prompt = "ALPHA RULES"
capabilities = ["workspace-read"]
escalation_policy = "prompt"
nushell_startup = "clean"

[[profiles]]
id = "beta"
display_name = "Beta"
extends = "coding"
system_prompt = ""
commands = []
capabilities = ["workspace-read", "network"]
escalation_policy = "deny"
nushell_startup = "clean"
"#;

struct Turn {
    request: ProviderRequest,
    context: ScriptTurnContext,
    notifications: Vec<String>,
}

async fn turn(manager: &AgentManager, session: &SessionId, model: &str, text: &str) -> Turn {
    let pending = manager
        .prepare_start_stream(
            session,
            text.into(),
            ModelId::new(model),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    let context = manager.script_turn_context(session).unwrap();
    manager
        .record_request_started(&pending.message_id)
        .await
        .unwrap();
    record_sent(manager, session, &pending).await;
    manager
        .append_text_chunk(
            &pending.message_id,
            "reply",
            AssistantPhase::FinalAnswer,
            "done",
        )
        .await;
    manager.complete_message(&pending.message_id).await.unwrap();
    manager.clear_active_turn(session);
    Turn {
        request: pending.provider_request,
        context,
        notifications: pending.context_notifications,
    }
}

fn contexts(request: &ProviderRequest) -> Vec<&str> {
    request
        .messages
        .iter()
        .filter_map(|item| match &**item {
            ConversationItem::FileContext { text } => Some(text.as_str()),
            ConversationItem::User { .. }
            | ConversationItem::Assistant { .. }
            | ConversationItem::Compaction { .. }
            | ConversationItem::System { .. }
            | ConversationItem::ScriptResult { .. } => None,
        })
        .collect()
}

fn prefix(request: &ProviderRequest) -> &str {
    match request.messages.first().map(|item| &**item) {
        Some(ConversationItem::System { text }) => text,
        _ => panic!("request should start with the system prompt"),
    }
}

fn has_no_profile_sections(request: &ProviderRequest) {
    for heading in [
        "# Execution Context",
        "# Kraai Commands",
        "# Profile Prompt",
    ] {
        assert!(contexts(request).iter().all(|text| !text.contains(heading)));
    }
}

fn position(prefix: &str, heading: &str) -> usize {
    prefix
        .find(heading)
        .unwrap_or_else(|| panic!("system prompt should contain {heading}"))
}

#[tokio::test]
async fn profile_switches_rewrite_the_system_prompt_without_notices() {
    let (manager, data_dir) = test_manager().await;
    let workspace = data_dir.join("workspace");
    tokio::fs::create_dir_all(workspace.join(".kraai"))
        .await
        .unwrap();
    tokio::fs::write(workspace.join(".kraai/agents.toml"), PROFILES)
        .await
        .unwrap();
    let session = manager
        .create_session_with(Some(workspace.clone()), Some(String::from("alpha")))
        .await
        .unwrap();

    let first = turn(&manager, &session, "mock-model", "first").await;
    let alpha = prefix(&first.request);
    assert!(
        position(alpha, "# Execution Context\n") < position(alpha, "# Profile Prompt\nALPHA RULES")
    );
    assert!(position(alpha, "# Profile Prompt\n") < position(alpha, "# Kraai Commands\n"));
    assert!(alpha.contains(r#""granted_capabilities":["workspace-read"]"#));
    has_no_profile_sections(&first.request);
    assert_eq!(first.context.profile.id, "alpha");

    manager
        .set_session_profile(&session, String::from("beta"))
        .await
        .unwrap();
    let second = turn(&manager, &session, "mock-model", "second").await;
    let beta = prefix(&second.request);
    assert!(beta.contains(
        r#""granted_capabilities":["workspace-read","network"],"default_escalation_policy":"deny""#
    ));
    assert!(!beta.contains("# Profile Prompt") && !beta.contains("# Kraai Commands"));
    has_no_profile_sections(&second.request);
    assert!(second.notifications.is_empty());
    assert_eq!(second.context.profile.id, "beta");
    assert!(second.context.profile.commands.is_empty());
    assert_eq!(
        second.context.profile.permissions,
        SandboxPermissionSet::new([SandboxCapability::WorkspaceRead, SandboxCapability::Network])
    );
    assert_eq!(
        second.context.profile.escalation_policy,
        EscalationPolicy::Deny
    );

    manager
        .set_session_profile(&session, String::from("alpha"))
        .await
        .unwrap();
    let third = turn(&manager, &session, "mock-model", "third").await;
    assert_eq!(prefix(&third.request), alpha);
    assert!(third.notifications.is_empty());
    assert_eq!(
        third.context.profile.commands,
        first.context.profile.commands
    );

    let providers = manager.cloned_provider_manager();
    drop(manager);
    let manager = AgentManager::new(
        providers,
        workspace.clone(),
        open_persistence(&data_dir).await,
        data_dir.clone(),
    );
    let restarted = turn(&manager, &session, "mock-model", "restarted").await;
    assert!(
        restarted
            .request
            .messages
            .starts_with(&third.request.messages)
    );
    assert!(restarted.notifications.is_empty());
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn a_workspace_change_updates_the_system_prompt_without_a_notice() {
    let (manager, data_dir) = test_manager().await;
    let (first_workspace, second_workspace) = (data_dir.join("first"), data_dir.join("second"));
    for workspace in [&first_workspace, &second_workspace] {
        tokio::fs::create_dir_all(workspace).await.unwrap();
    }
    let session = manager
        .create_session_with(Some(first_workspace), None)
        .await
        .unwrap();
    turn(&manager, &session, "mock-model", "first").await;
    manager
        .set_workspace_dir(&session, second_workspace.clone())
        .await
        .unwrap();
    let moved = turn(&manager, &session, "mock-model", "second").await;
    assert!(moved.notifications.is_empty());
    assert!(prefix(&moved.request).contains(&serde_json::to_string(&second_workspace).unwrap()));
    cleanup_dir(data_dir).await;
}
