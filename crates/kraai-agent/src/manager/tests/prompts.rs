use super::super::*;
use super::common::{cleanup_dir, test_dir, test_manager};
use kraai_execution_types::{CommandInvocationId, ScriptExecutionId};
use kraai_types::{ContextStateMutation, OpenFileScope};

#[tokio::test]
async fn discovery_warnings_are_reported_once_until_they_change() {
    let (manager, data_dir) = test_manager().await;
    let workspace_dir = test_dir("discovery-warnings");
    let skill_path = workspace_dir.join(".agents/skills/broken/SKILL.md");
    tokio::fs::create_dir_all(skill_path.parent().expect("skill directory"))
        .await
        .unwrap();
    let invalid = "---\nname: broken\ndescription: \"\"\n---\n";
    tokio::fs::write(&skill_path, invalid).await.unwrap();
    let session_id = manager.create_session().await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace_dir.clone())
        .await
        .unwrap();
    let skipped = |request: &PendingStreamRequest| {
        request
            .context_notifications
            .iter()
            .filter(|notification| {
                notification.starts_with("Skipped skill") && notification.contains("broken")
            })
            .count()
    };

    let first = manager
        .prepare_start_stream(
            &session_id,
            String::from("first").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(skipped(&first), 1);
    manager.complete_message(&first.message_id).await.unwrap();

    let repeated = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .expect("continuation");
    assert_eq!(skipped(&repeated), 0);
    manager
        .complete_message(&repeated.message_id)
        .await
        .unwrap();

    tokio::fs::write(&skill_path, "---\nname: broken\ndescription: Fixed.\n---\n")
        .await
        .unwrap();
    let fixed = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .expect("continuation");
    assert_eq!(skipped(&fixed), 0);
    manager.complete_message(&fixed.message_id).await.unwrap();

    tokio::fs::write(&skill_path, invalid).await.unwrap();
    let broken_again = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .expect("continuation");
    assert_eq!(skipped(&broken_again), 1);

    let _ = tokio::fs::remove_dir_all(&workspace_dir).await;
    cleanup_dir(data_dir).await;
}

fn request_prefix(request: &PendingStreamRequest) -> &str {
    request
        .provider_request
        .messages
        .first()
        .and_then(|message| {
            if let ConversationItem::System { text } = message {
                Some(text.as_str())
            } else {
                None
            }
        })
        .expect("request should start with its instruction prefix")
}

fn section<'a>(prompt: &'a prompts::TurnSystemPrompt, key: &str) -> Option<&'a str> {
    prompt
        .instructions
        .iter()
        .find(|section| section.key == key)
        .map(|section| section.text.as_str())
}

fn request_instructions(request: &PendingStreamRequest) -> String {
    format!(
        "{}\n{}",
        request_prefix(request),
        request_file_context(request)
    )
}

fn request_file_context(request: &PendingStreamRequest) -> String {
    request
        .provider_request
        .messages
        .iter()
        .filter_map(|item| {
            if let ConversationItem::FileContext { text } = item {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn active_profile_survives_refresh_and_rollback_without_skipping_revalidation() {
    let (manager, data_dir) = test_manager().await;
    let workspace = data_dir.join("profile-workspace");
    tokio::fs::create_dir_all(workspace.join(".kraai"))
        .await
        .unwrap();
    let profile_path = workspace.join(".kraai/agents.toml");
    let profile = |prompt: &str| {
        format!(
            "[[profiles]]\nid = \"turn-snapshot\"\nextends = \"coding\"\nsystem_prompt = \"{prompt}\"\n"
        )
    };
    tokio::fs::write(&profile_path, profile("ORIGINAL TURN PROMPT"))
        .await
        .unwrap();
    let session = manager
        .create_session_with(Some(workspace), Some(String::from("turn-snapshot")))
        .await
        .unwrap();
    let first = manager
        .prepare_start_stream(
            &session,
            String::from("first").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    assert!(request_file_context(&first).contains("ORIGINAL TURN PROMPT"));
    manager.complete_message(&first.message_id).await.unwrap();
    let original = manager.script_turn_context(&session).unwrap();
    let mut detached = manager.script_turn_context(&session).unwrap();
    detached.profile.id.clear();
    detached.profile.commands.clear();
    assert_eq!(manager.script_turn_context(&session).unwrap(), original);

    tokio::fs::write(&profile_path, profile("REFRESHED TURN PROMPT"))
        .await
        .unwrap();
    assert!(
        manager
            .prepare_messages_stream(
                &session,
                vec!["queued".into()],
                ModelId::new("mock-model"),
                ProviderId::new("missing"),
                Default::default(),
            )
            .await
            .is_err()
    );
    assert_eq!(
        manager.get_tip(&session).await.unwrap(),
        Some(first.message_id)
    );
    assert_eq!(manager.script_turn_context(&session).unwrap(), original);
    let continuation = manager
        .prepare_continuation_stream(&session)
        .await
        .unwrap()
        .expect("continuation after rollback");
    assert!(request_file_context(&continuation).contains("ORIGINAL TURN PROMPT"));
    assert!(!request_file_context(&continuation).contains("REFRESHED TURN PROMPT"));
    manager
        .complete_message(&continuation.message_id)
        .await
        .unwrap();

    tokio::fs::write(&profile_path, "").await.unwrap();
    let error = manager
        .prepare_continuation_stream(&session)
        .await
        .expect_err("removed selected profile must still be revalidated");
    assert_eq!(
        error.to_string(),
        "Selected profile is unavailable: turn-snapshot"
    );
    assert_eq!(manager.script_turn_context(&session).unwrap(), original);

    tokio::fs::write(&profile_path, profile("REFRESHED TURN PROMPT"))
        .await
        .unwrap();
    manager.clear_active_turn(&session);
    let next = manager
        .prepare_start_stream(
            &session,
            String::from("next turn").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    assert!(request_file_context(&next).contains("REFRESHED TURN PROMPT"));
    assert!(!request_file_context(&next).contains("ORIGINAL TURN PROMPT"));
    cleanup_dir(data_dir).await;
}

async fn persist_open_effect(manager: &mut AgentManager, session_id: &SessionId, path: &Path) {
    let session = manager.require_session(session_id).await.unwrap();
    let id = ScriptExecutionId::new(Ulid::generate());
    manager
        .context_state_store
        .append_command(
            session_id,
            &id,
            1,
            &CommandInvocationId::new(Ulid::generate()),
            "kraai-open-files",
            vec![ContextStateMutation::OpenFile {
                path: path.to_path_buf(),
                scope: OpenFileScope::Workspace {
                    root: session.workspace_dir,
                },
            }],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn prepare_start_stream_injects_latest_open_file() {
    let (mut manager, data_dir) = test_manager().await;
    let workspace_dir = test_dir("open-file-start");
    tokio::fs::create_dir_all(&workspace_dir).await.unwrap();
    let file_path = workspace_dir.join("notes.txt");
    let file_path_str = file_path.display().to_string();
    tokio::fs::write(&file_path, "old contents\n")
        .await
        .unwrap();

    let session_id = manager.create_session().await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace_dir.clone())
        .await
        .unwrap();
    manager
        .set_session_profile(&session_id, String::from("coding"))
        .await
        .unwrap();
    persist_open_effect(&mut manager, &session_id, &file_path).await;
    tokio::fs::write(&file_path, "new contents\nsecond line\n")
        .await
        .unwrap();

    let request = manager
        .prepare_start_stream(
            &session_id,
            String::from("follow up").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();

    let system_prompt = request_file_context(&request);
    assert!(
        system_prompt
            .contains("Opened file: notes.txt\n```text\n1|new contents\n2|second line\n```")
    );
    assert!(!system_prompt.contains(file_path_str.as_str()));
    assert!(system_prompt.contains("# Kraai Commands"));
    assert!(!request_prefix(&request).contains("# Kraai Commands"));
    assert!(!request_prefix(&request).contains("1|new contents"));

    let _ = tokio::fs::remove_dir_all(&workspace_dir).await;
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn missing_open_file_is_durably_closed_and_reported_once() {
    let (mut manager, data_dir) = test_manager().await;
    let workspace_dir = test_dir("missing-open-file");
    tokio::fs::create_dir_all(&workspace_dir).await.unwrap();
    let file_path = workspace_dir.join("removed.txt");
    tokio::fs::write(&file_path, "temporary\n").await.unwrap();

    let session_id = manager.create_session().await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace_dir.clone())
        .await
        .unwrap();
    manager
        .set_session_profile(&session_id, String::from("coding"))
        .await
        .unwrap();
    persist_open_effect(&mut manager, &session_id, &file_path).await;
    tokio::fs::remove_file(&file_path).await.unwrap();

    let request = manager
        .prepare_start_stream(
            &session_id,
            String::from("continue").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        request
            .context_notifications
            .iter()
            .filter(|notification| {
                notification.contains("automatically closed")
                    && notification.contains("removed.txt")
            })
            .count(),
        1,
    );
    let system_prompt = request_file_context(&request);
    assert!(
        system_prompt.contains("removed.txt was automatically closed because it no longer exists.")
    );
    assert!(!system_prompt.contains("[temporarily unavailable:"));

    let document = manager.context_state_store.load(&session_id).await.unwrap();
    assert!(document.open_files().is_empty());
    assert!(
        document
            .entries
            .iter()
            .filter(|entry| matches!(entry.source, kraai_persistence::ContextSource::File { .. }))
            .all(|entry| entry.state == kraai_persistence::ContextEntryState::Notice)
    );

    let _ = tokio::fs::remove_dir_all(&workspace_dir).await;
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn prepare_start_stream_omits_agents_md_when_workspace_file_is_missing() {
    let (manager, data_dir) = test_manager().await;
    let workspace_dir = test_dir("agents-missing");
    tokio::fs::create_dir_all(&workspace_dir).await.unwrap();

    let session_id = manager.create_session().await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace_dir.clone())
        .await
        .unwrap();
    manager
        .set_session_profile(&session_id, String::from("coding"))
        .await
        .unwrap();

    let request = manager
        .prepare_start_stream(
            &session_id,
            String::from("follow up").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();

    let system_prompt = request_prefix(&request);
    assert!(!system_prompt.contains("Workspace Instructions"));
    assert!(!request_file_context(&request).contains(AGENTS_MD_FILE_NAME));
    let Some(ConversationItem::System { text: prefix }) = request.provider_request.messages.first()
    else {
        panic!("missing static prefix");
    };
    assert!(prefix.contains("# Script Execution"));
    assert!(!prefix.contains("# Kraai Commands"));
    assert!(request_file_context(&request).contains("# Kraai Commands"));
    assert!(matches!(
        request
            .provider_request
            .messages
            .iter()
            .skip(1)
            .find(|item| !matches!(item, ConversationItem::FileContext { .. })),
        Some(ConversationItem::User { .. })
    ));
    assert!(!prefix.contains("<tool_call>"));
    assert!(request.provider_request.script_tool.is_some());
    assert!(!prefix.contains("</tool_call>"));
    let _ = tokio::fs::remove_dir_all(&workspace_dir).await;
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn script_examples_use_the_shared_tool_prompt() {
    let (manager, data_dir) = test_manager().await;
    let session_id = manager.create_session().await.unwrap();
    let session = manager.require_session(&session_id).await.unwrap();
    let profile = manager.resolve_selected_profile(&session).unwrap();
    let prompt = manager
        .build_turn_system_prompt(&session_id, &profile, &session.workspace_dir)
        .await
        .unwrap();
    assert!(prompt.prefix.contains("kraai_nushell"));
    for block in prompt.prefix.split("```nu\n").skip(1) {
        let (script, _) = block.split_once("\n```").expect("unclosed Nushell example");
        kraai_script_protocol::parse_script_input(script).unwrap();
    }
    assert_eq!(prompt.prefix.contains("host-read"), !cfg!(windows));
    assert_eq!(prompt.prefix.contains("except localhost"), cfg!(windows));
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn mcp_command_is_offered_only_with_configured_servers() {
    let (manager, data_dir) = test_manager().await;
    let session_id = manager.create_session().await.unwrap();
    manager
        .set_session_profile(&session_id, String::from("coding"))
        .await
        .unwrap();
    let session = manager.require_session(&session_id).await.unwrap();
    let profile = manager.resolve_selected_profile(&session).unwrap();
    let mcp = kraai_commands::mcp::METADATA;
    assert!(profile.commands.iter().any(|id| id == mcp.id));
    for configured in [false, true] {
        if configured {
            let server = kraai_mcp::ServerConfig {
                enabled: true,
                description: String::new(),
                startup_timeout_secs: 1,
                call_timeout_secs: 1,
                transport: kraai_mcp::TransportConfig::Stdio {
                    command: String::from("/unused-until-discovery"),
                    args: Vec::new(),
                    env: Default::default(),
                    cwd: None,
                },
            };
            let config = kraai_mcp::McpConfig {
                servers: [(String::from("docs"), server)].into(),
                ..Default::default()
            };
            manager
                .replace_session_mcp_servers(&session_id, config)
                .await
                .unwrap();
        }
        let prompt = manager
            .build_turn_system_prompt(&session_id, &profile, &session.workspace_dir)
            .await
            .unwrap();
        assert!(!prompt.prefix.contains(mcp.description));
        assert_eq!(
            section(&prompt, "commands").is_some_and(|text| text.contains(mcp.description)),
            configured
        );
        assert_eq!(
            manager
                .available_commands(&session_id, &profile.commands)
                .iter()
                .any(|id| id == mcp.id),
            configured
        );
    }
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn coding_prefix_includes_edit_command_guidance_without_a_profile_prompt() {
    let (manager, data_dir) = test_manager().await;

    let session_id = manager.create_session().await.unwrap();
    manager
        .set_session_profile(&session_id, String::from("coding"))
        .await
        .unwrap();

    let request = manager
        .prepare_start_stream(
            &session_id,
            String::from("follow up").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();

    let system_prompt = request_file_context(&request);
    assert!(!request_prefix(&request).contains(kraai_commands::edit_file::METADATA.description));

    let session = manager.require_session(&session_id).await.unwrap();
    assert!(
        manager
            .resolve_selected_profile(&session)
            .unwrap()
            .system_prompt
            .is_empty()
    );
    assert!(request_prefix(&request).contains("Scripts time out after 30sec."));
    let edit_command = kraai_commands::edit_file::METADATA;
    assert!(system_prompt.contains(edit_command.description));
    assert!(system_prompt.contains(edit_command.signature_help));
    for example in edit_command.examples {
        assert!(system_prompt.contains(example.script_input));
        assert!(system_prompt.contains(example.setup));
        assert!(system_prompt.contains(example.outcome));
    }

    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn execution_context_reports_selected_profile_grants_and_policy() {
    let (manager, data_dir) = test_manager().await;
    let session_id = manager.create_session().await.unwrap();
    let session = manager.require_session(&session_id).await.unwrap();
    let mut profile = manager.resolve_selected_profile(&session).unwrap();
    profile.permissions = kraai_execution_types::SandboxPermissionSet::new([
        kraai_execution_types::SandboxCapability::WorkspaceRead,
    ]);
    profile.permission_rules = kraai_execution_types::CapabilityPermissionRules::new([(
        kraai_execution_types::SandboxCapability::Network,
        kraai_execution_types::EscalationPolicy::Deny,
    )]);
    profile.escalation_policy = kraai_execution_types::EscalationPolicy::Prompt;
    for unsandboxed in [false, true] {
        if unsandboxed {
            profile.permissions = kraai_execution_types::SandboxPermissionSet::new([
                kraai_execution_types::SandboxCapability::NoSandbox,
            ]);
        }
        let prompt = manager
            .build_turn_system_prompt(&session_id, &profile, &session.workspace_dir)
            .await
            .unwrap();
        assert!(!prompt.prefix.contains("# Execution Context"));
        let context = section(&prompt, "execution-context")
            .and_then(|text| text.split_once("# Execution Context\n"))
            .and_then(|(_, tail)| tail.lines().next())
            .expect("missing execution context");
        let context: serde_json::Value = serde_json::from_str(context).unwrap();
        assert_eq!(
            context.get("workspace"),
            Some(&serde_json::json!(session.workspace_dir))
        );
        assert_eq!(
            context.get("platform"),
            Some(&serde_json::json!(std::env::consts::OS))
        );
        assert_eq!(
            context.get("granted_capabilities"),
            Some(&serde_json::json!([if unsandboxed {
                "no-sandbox"
            } else {
                "workspace-read"
            }]))
        );
        assert_eq!(
            context.get("default_escalation_policy"),
            Some(&serde_json::json!("prompt"))
        );
        assert_eq!(
            context.get("capability_policy_overrides"),
            Some(&serde_json::json!({"network": "deny"}))
        );
    }
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn prepare_streams_re_read_workspace_agents_md_between_requests() {
    let (manager, data_dir) = test_manager().await;
    let workspace_dir = test_dir("agents-dynamic");
    tokio::fs::create_dir_all(&workspace_dir).await.unwrap();

    let session_id = manager.create_session().await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace_dir.clone())
        .await
        .unwrap();
    manager
        .set_session_profile(&session_id, String::from("coding"))
        .await
        .unwrap();

    let first_request = manager
        .prepare_start_stream(
            &session_id,
            String::from("first").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    let first_system_prompt = request_instructions(&first_request);
    assert!(!first_system_prompt.contains("First instructions"));
    manager
        .complete_message(&first_request.message_id)
        .await
        .unwrap();

    tokio::fs::write(
        workspace_dir.join(AGENTS_MD_FILE_NAME),
        "First instructions\n",
    )
    .await
    .unwrap();

    let second_request = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .expect("continuation request should exist");
    let second_system_prompt = request_instructions(&second_request);
    assert!(second_system_prompt.contains("First instructions"));
    manager
        .complete_message(&second_request.message_id)
        .await
        .unwrap();

    tokio::fs::write(
        workspace_dir.join(AGENTS_MD_FILE_NAME),
        "Updated instructions\n",
    )
    .await
    .unwrap();

    let third_request = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .expect("continuation request should exist");
    let third_system_prompt = request_instructions(&third_request);
    assert!(third_system_prompt.contains("Updated instructions"));
    assert!(!third_system_prompt.contains("First instructions"));

    let _ = tokio::fs::remove_dir_all(&workspace_dir).await;
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn continuation_uses_active_workspace_agents_md_when_workspace_change_is_pending() {
    let (manager, data_dir) = test_manager().await;
    let workspace_a = test_dir("agents-active-workspace-a");
    let workspace_b = test_dir("agents-active-workspace-b");
    tokio::fs::create_dir_all(&workspace_a).await.unwrap();
    tokio::fs::create_dir_all(&workspace_b).await.unwrap();
    tokio::fs::write(workspace_a.join(AGENTS_MD_FILE_NAME), "Workspace A\n")
        .await
        .unwrap();
    tokio::fs::write(workspace_b.join(AGENTS_MD_FILE_NAME), "Workspace B\n")
        .await
        .unwrap();

    let session_id = manager.create_session().await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace_a.clone())
        .await
        .unwrap();
    manager
        .set_session_profile(&session_id, String::from("coding"))
        .await
        .unwrap();

    let first_request = manager
        .prepare_start_stream(
            &session_id,
            String::from("first").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    manager
        .complete_message(&first_request.message_id)
        .await
        .unwrap();

    manager
        .set_workspace_dir(&session_id, workspace_b.clone())
        .await
        .unwrap();

    let continuation = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .expect("continuation request should exist");
    let system_prompt = request_instructions(&continuation);
    assert!(system_prompt.contains("Workspace A"));
    assert!(!system_prompt.contains("Workspace B"));

    let workspace_state = manager
        .get_workspace_dir_state(&session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(workspace_state.0, workspace_b);
    assert!(workspace_state.1);

    let _ = tokio::fs::remove_dir_all(&workspace_a).await;
    let _ = tokio::fs::remove_dir_all(&workspace_b).await;
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn prepare_continuation_injects_open_file() {
    let (mut manager, data_dir) = test_manager().await;
    let workspace_dir = test_dir("open-file-continuation");
    tokio::fs::create_dir_all(&workspace_dir).await.unwrap();
    let file_path = workspace_dir.join("notes.txt");
    tokio::fs::write(&file_path, "current\n").await.unwrap();

    let session_id = manager.create_session().await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace_dir.clone())
        .await
        .unwrap();
    manager
        .set_session_profile(&session_id, String::from("coding"))
        .await
        .unwrap();
    manager
        .add_message(
            &session_id,
            ChatRole::User,
            String::from("prior").into(),
            None,
        )
        .await
        .unwrap();
    persist_open_effect(&mut manager, &session_id, &file_path).await;

    let session = manager.require_session(&session_id).await.unwrap();
    let profile = manager.resolve_selected_profile(&session).unwrap();
    manager.with_runtime_state(&session_id, &session.workspace_dir, |state| {
        state.last_model = Some(ModelId::new("mock-model"));
        state.last_provider = Some(ProviderId::new("mock"));
        state.active_turn_profile = Some(Arc::new(profile));
    });

    let request = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .expect("continuation request should exist");

    let system_prompt = request_file_context(&request);
    assert!(system_prompt.contains("1|current"));
    assert!(matches!(
        request.provider_request.messages.first(),
        Some(ConversationItem::System { text })
            if text.contains("# Script Execution") && !text.contains("1|current")
    ));

    let _ = tokio::fs::remove_dir_all(&workspace_dir).await;
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn skills_are_advertised_without_opening_or_injecting_instructions() {
    let (manager, data_dir) = test_manager().await;
    let workspace_dir = test_dir("skills-catalog");
    let skill_dir = workspace_dir.join(".agents/skills/review");
    tokio::fs::create_dir_all(&skill_dir).await.unwrap();
    tokio::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: Review changes\n---\nUNLOADED SKILL BODY",
    )
    .await
    .unwrap();
    let session_id = manager.create_session().await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace_dir.clone())
        .await
        .unwrap();
    let request = manager
        .prepare_start_stream(
            &session_id,
            String::from("review this").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    let prompt = request_instructions(&request);
    assert!(prompt.contains("workspace:review"));
    assert!(prompt.contains("Review changes"));
    assert!(!prompt.contains("UNLOADED SKILL BODY"));
    assert!(
        manager
            .context_state_store
            .list(&session_id)
            .await
            .unwrap()
            .is_empty()
    );
    manager.complete_message(&request.message_id).await.unwrap();
    let continuation = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap();
    let continuation = continuation.expect("missing continuation");
    assert!(request_instructions(&continuation).contains("workspace:review"));
    assert!(!request_instructions(&continuation).contains("UNLOADED SKILL BODY"));
    tokio::fs::remove_dir_all(workspace_dir).await.unwrap();
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn user_agents_md_is_layered_and_refreshed_on_continuation() {
    let (manager, data_dir) = test_manager().await;
    let workspace_dir = data_dir.join("workspace");
    tokio::fs::create_dir_all(&workspace_dir).await.unwrap();
    let user_path = data_dir.join(AGENTS_MD_FILE_NAME);
    tokio::fs::write(&user_path, "Global working agreements")
        .await
        .unwrap();
    tokio::fs::write(
        workspace_dir.join(AGENTS_MD_FILE_NAME),
        "Project agreements",
    )
    .await
    .unwrap();
    let session_id = manager
        .create_session_with(Some(workspace_dir), None)
        .await
        .unwrap();
    let request = manager
        .prepare_start_stream(
            &session_id,
            String::from("first").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    let prompt = request_instructions(&request);
    assert!(prompt.contains(user_path.to_string_lossy().as_ref()));
    assert!(prompt.contains("Workspace Instructions"));
    assert!(
        prompt.find("Global working agreements").unwrap()
            < prompt.find("Project agreements").unwrap()
    );
    assert_eq!(
        prompt
            .matches("the workspace AGENTS.md overrides the user AGENTS.md")
            .count(),
        1
    );
    assert_eq!(
        prompt
            .matches("Explicit user requests override the profile prompt and AGENTS.md")
            .count(),
        1
    );
    manager.complete_message(&request.message_id).await.unwrap();

    for contents in [
        "Updated global agreements",
        " \n\t",
        "Restored global agreements",
    ] {
        tokio::fs::write(&user_path, contents).await.unwrap();
        let request = manager
            .prepare_continuation_stream(&session_id)
            .await
            .unwrap()
            .unwrap();
        let prompt = request_instructions(&request);
        assert!(!prompt.contains("Global working agreements"));
        assert!(prompt.contains("Project agreements"));
        assert_eq!(
            prompt.contains("User Instructions"),
            !contents.trim().is_empty()
        );
        if !contents.trim().is_empty() {
            assert!(prompt.contains(contents));
        }
        manager.complete_message(&request.message_id).await.unwrap();
    }
    tokio::fs::remove_file(&user_path).await.unwrap();
    let request = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!request_instructions(&request).contains("User Instructions"));
    assert!(!request_instructions(&request).contains("Restored global agreements"));
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn user_agents_md_loads_without_workspace_instructions_and_reports_read_errors() {
    let (manager, data_dir) = test_manager().await;
    let workspace_dir = data_dir.join("workspace");
    tokio::fs::create_dir_all(&workspace_dir).await.unwrap();
    let user_path = data_dir.join(AGENTS_MD_FILE_NAME);
    tokio::fs::write(&user_path, "Global instructions only")
        .await
        .unwrap();
    let session_id = manager
        .create_session_with(Some(workspace_dir), None)
        .await
        .unwrap();
    let request = manager
        .prepare_start_stream(
            &session_id,
            String::from("first").into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    assert!(request_instructions(&request).contains("Global instructions only"));
    assert!(!request_instructions(&request).contains("Workspace Instructions"));
    manager.complete_message(&request.message_id).await.unwrap();
    tokio::fs::write(&user_path, [0xff]).await.unwrap();
    let error = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains(user_path.to_string_lossy().as_ref())
    );
    cleanup_dir(data_dir).await;
}
