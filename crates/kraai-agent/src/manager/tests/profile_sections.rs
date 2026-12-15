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

fn file_texts<'a>(items: impl IntoIterator<Item = &'a ConversationItem>) -> Vec<&'a str> {
    items
        .into_iter()
        .filter_map(|item| match item {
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
    match request.messages.first() {
        Some(ConversationItem::System { text }) => text,
        _ => panic!("request should start with the system prompt"),
    }
}

fn extends(longer: &ProviderRequest, shorter: &ProviderRequest) {
    assert!(longer.messages.starts_with(&shorter.messages));
}

fn contexts(request: &ProviderRequest) -> Vec<&str> {
    file_texts(&request.messages)
}

/// Context entries shown after the latest user message.
fn appended(request: &ProviderRequest) -> Vec<&str> {
    let latest = request
        .messages
        .iter()
        .rposition(|item| matches!(item, ConversationItem::User { .. }))
        .unwrap();
    file_texts(request.messages.iter().skip(latest))
}

#[tokio::test]
async fn profile_switches_replace_managed_sections_without_touching_the_prefix() {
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
    let shown = contexts(&first.request);
    assert!(shown.first().unwrap().starts_with("# Execution Context\n"));
    assert!(
        shown
            .first()
            .unwrap()
            .contains(r#""granted_capabilities":["workspace-read"]"#)
    );
    assert!(shown.get(1).unwrap().starts_with("# Kraai Commands\n"));
    assert_eq!(shown.get(2).copied(), Some("# Profile Prompt\nALPHA RULES"));
    for moved in ["# Execution Context", "# Kraai Commands", "ALPHA RULES"] {
        assert!(!prefix(&first.request).contains(moved));
    }
    assert!(prefix(&first.request).contains(
        "Explicit user requests override the profile prompt and AGENTS.md, the profile \
         prompt overrides AGENTS.md"
    ));
    assert_eq!(first.context.profile.id, "alpha");

    manager
        .set_session_profile(&session, String::from("beta"))
        .await
        .unwrap();
    let second = turn(&manager, &session, "mock-model", "second").await;
    assert_eq!(prefix(&second.request), prefix(&first.request));
    assert_eq!(second.request.script_tool, first.request.script_tool);
    extends(&second.request, &first.request);
    let added = appended(&second.request);
    assert_eq!(added.len(), 3);
    assert!(added.get(2).unwrap().starts_with(
        "The execution context changed; this version replaces the earlier one.\n\n# Execution Context\n"
    ));
    assert!(added.get(2).unwrap().contains(
        r#""granted_capabilities":["workspace-read","network"],"default_escalation_policy":"deny""#
    ));
    assert_eq!(
        added.get(..2),
        Some(
            [
                "The Kraai commands list was removed; its instructions no longer apply.",
                "The profile prompt was removed; its instructions no longer apply.",
            ]
            .as_slice()
        )
    );
    assert_eq!(
        second.notifications,
        [
            "Switched to the Beta profile, which changes the execution context, commands and \
             profile prompt."
        ]
    );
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
    extends(&third.request, &second.request);
    let added = appended(&third.request);
    assert_eq!(added.len(), 3);
    assert!(added.get(1).unwrap().starts_with(
        "The Kraai commands list changed; this version replaces the earlier one.\n\n# Kraai Commands\n"
    ));
    assert_eq!(
        added.get(2).copied(),
        Some(
            "The profile prompt changed; this version replaces the earlier one.\n\n\
             # Profile Prompt\nALPHA RULES"
        )
    );
    assert_eq!(
        third.context.profile.commands,
        first.context.profile.commands
    );
    assert_eq!(
        third.notifications,
        [
            "Switched to the Alpha profile, which changes the execution context, commands and \
             profile prompt."
        ]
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
    extends(&restarted.request, &third.request);
    assert!(appended(&restarted.request).is_empty());
    assert!(restarted.notifications.is_empty());

    let rebuilt = turn(&manager, &session, "new-model", "rebuilt").await;
    let shown = contexts(&rebuilt.request);
    assert!(shown.iter().all(|text| {
        !text.contains("no longer apply") && !text.contains("replaces the earlier one")
    }));
    assert!(
        shown
            .first()
            .unwrap()
            .contains(r#""granted_capabilities":["workspace-read"]"#)
    );
    assert!(shown.get(1).unwrap().starts_with("# Kraai Commands\n"));
    assert_eq!(shown.get(2).copied(), Some("# Profile Prompt\nALPHA RULES"));
    assert!(matches!(
        rebuilt.request.messages.get(shown.len().saturating_add(1)),
        Some(ConversationItem::User { .. })
    ));
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn a_workspace_change_is_not_reported_as_a_profile_switch() {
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
        .set_workspace_dir(&session, second_workspace)
        .await
        .unwrap();
    let moved = turn(&manager, &session, "mock-model", "second").await;
    assert_eq!(
        moved.notifications,
        ["The execution context changed; the version below replaces the earlier one."]
    );
    let unchanged = turn(&manager, &session, "mock-model", "third").await;
    assert!(unchanged.notifications.is_empty());
    cleanup_dir(data_dir).await;
}
