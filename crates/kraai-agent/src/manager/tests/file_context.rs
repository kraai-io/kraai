use super::super::*;
use super::common::{cleanup_dir, open_persistence, test_manager};
use crate::context_state::render::FILE_REPLACED;
use kraai_persistence::{
    CompactionCheckpoint, ContextEntryState, ScriptExecutionStore, SqliteCompactionStore,
};
use kraai_types::{ContextStateMutation, OpenFileScope};

pub(super) async fn open(manager: &AgentManager, session: &SessionId, path: &Path) {
    manager
        .context_state_store
        .append_runtime(
            session,
            "test",
            vec![ContextStateMutation::OpenFile {
                path: path.into(),
                scope: OpenFileScope::Host,
            }],
        )
        .await
        .unwrap();
}

async fn close(manager: &AgentManager, session: &SessionId, path: &Path) {
    manager
        .context_state_store
        .append_runtime(
            session,
            "test",
            vec![ContextStateMutation::CloseFile {
                path: path.into(),
                reason: None,
            }],
        )
        .await
        .unwrap();
}

pub(super) struct Build<'a> {
    pub(super) model: &'a str,
    pub(super) prefix: &'a str,
    pub(super) instructions: Vec<crate::context_state::InstructionSection>,
    pub(super) max_context: Option<usize>,
}

impl Default for Build<'_> {
    fn default() -> Self {
        Self {
            model: "mock-model",
            prefix: "instructions",
            instructions: Vec::new(),
            max_context: None,
        }
    }
}

pub(super) async fn build_with(
    manager: &AgentManager,
    session: &SessionId,
    build: Build<'_>,
) -> model_context::ModelContext {
    let tip = manager
        .get_tip(session)
        .await
        .unwrap()
        .expect("missing tip");
    let provider = ProviderId::new("mock");
    let model = ModelId::new(build.model);
    let history = manager
        .get_model_history(session, &tip, (&provider, &model), Some("mock"), false)
        .await
        .unwrap();
    manager
        .build_model_context(
            session,
            history,
            &prompts::TurnSystemPrompt {
                prefix: build.prefix.into(),
                instructions: build.instructions,
                discovery_warnings: vec![],
                workspace_dir: PathBuf::new(),
            },
            None,
            build.max_context,
            crate::manager::model_context::ModelTarget {
                selection: &kraai_types::ModelSelection {
                    provider_id: provider,
                    model_id: model,
                    options: Default::default(),
                },
                providers: &manager.cloned_provider_manager(),
            },
        )
        .await
        .unwrap()
}

/// Records the built request as sent, as the stream driver does once the provider accepts it.
pub(super) async fn submit(
    manager: &AgentManager,
    session: &SessionId,
    model: &str,
    built: &model_context::ModelContext,
) -> u64 {
    manager
        .record_request_sent(
            session,
            &ProviderId::new("mock"),
            &ModelId::new(model),
            Some(&built.saved),
            &built.request,
        )
        .await
}

/// Builds the request and records it as sent, as starting the provider request does.
pub(super) async fn send_with(
    manager: &AgentManager,
    session: &SessionId,
    build: Build<'_>,
) -> ProviderRequest {
    let model = build.model.to_string();
    let built = build_with(manager, session, build).await;
    submit(manager, session, &model, &built).await;
    built.request
}

async fn request(manager: &AgentManager, session: &SessionId) -> ProviderRequest {
    send_with(manager, session, Build::default()).await
}

pub(super) fn texts(request: &ProviderRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .map(|item| item.display_text().into_owned())
        .collect()
}

pub(super) fn file_contexts(request: &ProviderRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter_map(|item| match &**item {
            ConversationItem::FileContext { text } => Some(text.clone()),
            ConversationItem::User { .. }
            | ConversationItem::Assistant { .. }
            | ConversationItem::Compaction { .. }
            | ConversationItem::System { .. }
            | ConversationItem::ScriptResult { .. } => None,
        })
        .collect()
}

pub(super) async fn say(
    manager: &AgentManager,
    session: &SessionId,
    role: ChatRole,
    text: &str,
) -> MessageId {
    manager
        .add_message(session, role, text.into(), None)
        .await
        .unwrap()
}

pub(super) fn assert_extends(longer: &ProviderRequest, shorter: &ProviderRequest) {
    assert_eq!(
        longer.messages.get(..shorter.messages.len()),
        Some(shorter.messages.as_slice())
    );
}

#[tokio::test]
async fn changed_files_append_full_snapshots_while_the_sent_prefix_stays_byte_identical() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    tokio::fs::write(&a, "alpha\r\n").await.unwrap();
    tokio::fs::write(&b, "beta\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &a).await;
    open(&manager, &session, &b).await;
    let first = request(&manager, &session).await;
    assert_eq!(first.messages.len(), 4);
    say(&manager, &session, ChatRole::Assistant, "work").await;
    let latest = say(&manager, &session, ChatRole::User, "next").await;
    let unchanged = request(&manager, &session).await;
    assert_extends(&unchanged, &first);
    open(&manager, &session, &a).await;
    assert_eq!(
        build_with(&manager, &session, Build::default())
            .await
            .request
            .messages,
        unchanged.messages
    );
    let recorded = serde_json::to_value(manager.get_chat_history(&session).await.unwrap()).unwrap();
    tokio::fs::write(&a, "intermediate\n").await.unwrap();
    tokio::fs::write(&a, "updated\r\n").await.unwrap();
    let changed = request(&manager, &session).await;
    assert_extends(&changed, &unchanged);
    let newest = texts(&changed).pop().unwrap();
    assert!(newest.contains("1|updated\r\n") && newest.ends_with(FILE_REPLACED));
    assert!(!texts(&changed).join("\n").contains("intermediate"));
    let saved = manager.context_state_store.load(&session).await.unwrap();
    let current_a = saved
        .entries
        .iter()
        .find(|entry| entry.state == ContextEntryState::Current && entry.text.contains("updated"))
        .unwrap();
    assert_eq!(current_a.anchor.as_ref(), Some(&latest));
    assert_eq!(
        serde_json::to_value(manager.get_chat_history(&session).await.unwrap()).unwrap(),
        recorded
    );
    tokio::fs::write(&a, "third\n").await.unwrap();
    say(&manager, &session, ChatRole::Assistant, "more work").await;
    say(&manager, &session, ChatRole::User, "again").await;
    let third = request(&manager, &session).await;
    assert_extends(&third, &changed);
    let all = texts(&third).join("\n");
    assert!(all.contains("1|alpha") && all.contains("1|updated") && all.contains("1|third"));
    close(&manager, &session, &a).await;
    let closed = request(&manager, &session).await;
    assert_extends(&closed, &third);
    assert!(
        texts(&closed)
            .last()
            .unwrap()
            .ends_with("a.txt was closed; earlier snapshots of it are outdated.")
    );
    assert_eq!(request(&manager, &session).await.messages, closed.messages);
    say(&manager, &session, ChatRole::User, "reopen").await;
    open(&manager, &session, &a).await;
    let reopened = request(&manager, &session).await;
    assert_extends(&reopened, &closed);
    let newest = texts(&reopened).pop().unwrap();
    assert!(newest.contains("1|third") && newest.ends_with(FILE_REPLACED));
    cleanup_dir(root).await;
}

#[tokio::test]
async fn a_real_prefix_change_rebuilds_without_outdated_snapshots_or_notices() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    tokio::fs::write(&a, "a v1\n").await.unwrap();
    tokio::fs::write(&b, "b\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &a).await;
    open(&manager, &session, &b).await;
    request(&manager, &session).await;
    for version in ["a v2\n", "a v3\n"] {
        tokio::fs::write(&a, version).await.unwrap();
        say(&manager, &session, ChatRole::Assistant, "work").await;
        say(&manager, &session, ChatRole::User, "next").await;
        request(&manager, &session).await;
    }
    close(&manager, &session, &b).await;
    let before = request(&manager, &session).await;
    assert!(texts(&before).join("\n").contains("1|a v1"));
    let rebuilt = send_with(
        &manager,
        &session,
        Build {
            prefix: "changed instructions",
            ..Build::default()
        },
    )
    .await;
    let contexts = file_contexts(&rebuilt);
    assert_eq!(contexts.len(), 1);
    assert!(contexts[0].contains("1|a v3") && !contexts[0].contains(FILE_REPLACED));
    assert!(matches!(
        rebuilt.messages.last().map(|item| &**item),
        Some(ConversationItem::FileContext { .. })
    ));
    let stored: String = rusqlite::Connection::open(root.join("kraai.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT group_concat(data) FROM (SELECT data FROM records WHERE kind = 'context'
             UNION ALL SELECT text FROM context_texts)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!stored.contains("a v1") && !stored.contains("a v2") && !stored.contains("1|b"));
    cleanup_dir(root).await;
}

#[tokio::test]
async fn only_requests_that_were_sent_count_as_cached() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let a = root.join("a.txt");
    tokio::fs::write(&a, "v1\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &a).await;
    build_with(&manager, &session, Build::default()).await;
    tokio::fs::write(&a, "v2\n").await.unwrap();
    let built = build_with(&manager, &session, Build::default()).await;
    let unsent = built.request.clone();
    assert_eq!(file_contexts(&unsent).len(), 1);
    assert!(file_contexts(&unsent)[0].contains("1|v2"));
    submit(&manager, &session, "mock-model", &built).await;
    tokio::fs::write(&a, "v3\n").await.unwrap();
    let sent = request(&manager, &session).await;
    assert_extends(&sent, &unsent);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn each_model_keeps_its_own_cached_layout() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let a = root.join("a.txt");
    tokio::fs::write(&a, "v1\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &a).await;
    let first = request(&manager, &session).await;
    tokio::fs::write(&a, "v2\n").await.unwrap();
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "next").await;
    let kept = request(&manager, &session).await;
    assert_extends(&kept, &first);
    tokio::fs::write(&a, "v3\n").await.unwrap();
    let other = send_with(
        &manager,
        &session,
        Build {
            model: "new-model",
            ..Build::default()
        },
    )
    .await;
    let contexts = file_contexts(&other);
    assert_eq!(contexts.len(), 1);
    assert!(contexts[0].contains("1|v3"));
    let document = manager.context_state_store.load(&session).await.unwrap();
    let provider = ProviderId::new("mock");
    assert_eq!(
        document
            .layouts(&provider, &ModelId::new("mock-model"))
            .and_then(|layouts| layouts.submitted.as_ref())
            .map(|layout| layout.items.clone()),
        Some(crate::context_plan::request_hashes(&kept))
    );
    assert_eq!(
        document
            .layouts(&provider, &ModelId::new("new-model"))
            .and_then(|layouts| layouts.submitted.as_ref())
            .map(|layout| layout.items.clone()),
        Some(crate::context_plan::request_hashes(&other))
    );
    cleanup_dir(root).await;
}

#[tokio::test]
async fn a_partial_rebuild_moves_unsent_instruction_changes_to_the_newest_end() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let a = root.join("a.txt");
    tokio::fs::write(&a, "a v1\n").await.unwrap();
    let with = |text: &str, prefix| Build {
        prefix,
        instructions: vec![crate::context_state::InstructionSection {
            key: "workspace-agents-md",
            label: String::from("Workspace instructions (AGENTS.md)"),
            text: text.into(),
        }],
        ..Build::default()
    };
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &a).await;
    let first = send_with(&manager, &session, with("rules v1", "instructions")).await;
    tokio::fs::write(&a, "a v2\n").await.unwrap();
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "next").await;
    build_with(&manager, &session, with("rules v2", "instructions")).await;
    say(&manager, &session, ChatRole::Assistant, "more work").await;
    say(&manager, &session, ChatRole::User, "later").await;
    let partial = send_with(&manager, &session, with("rules v2", "instructions")).await;
    assert_extends(&partial, &first);
    let shown = texts(&partial);
    assert_eq!(
        shown[first.messages.len()..shown.len() - 1],
        [
            "work",
            "next",
            "more work",
            "later",
            "Workspace instructions (AGENTS.md) changed; this version replaces the earlier one.\n\nrules v2",
        ]
    );
    assert!(
        shown.last().unwrap().contains("1|a v2") && shown.last().unwrap().ends_with(FILE_REPLACED)
    );

    say(&manager, &session, ChatRole::Assistant, "done").await;
    say(&manager, &session, ChatRole::User, "again").await;
    let next = send_with(&manager, &session, with("rules v2", "instructions")).await;
    assert_extends(&next, &partial);
    let providers = manager.cloned_provider_manager();
    drop(manager);
    let manager = AgentManager::new(
        providers,
        root.clone(),
        open_persistence(&root).await,
        root.clone(),
    );
    assert_eq!(
        send_with(&manager, &session, with("rules v2", "instructions"))
            .await
            .messages,
        next.messages
    );

    let full = send_with(&manager, &session, with("rules v2", "new prefix")).await;
    let shown = texts(&full);
    assert_eq!(shown[..3], ["new prefix", "rules v2", "first"]);
    assert!(!shown.join("\n").contains("rules v1") && !shown.join("\n").contains("replaces"));
    assert!(
        shown.last().unwrap().contains("1|a v2") && !shown.last().unwrap().contains(FILE_REPLACED)
    );
    cleanup_dir(root).await;
}

#[tokio::test]
async fn instruction_changes_stay_authoritative_and_go_back_to_the_top_on_a_rebuild() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let section = |text: &str| crate::context_state::InstructionSection {
        key: "workspace-agents-md",
        label: String::from("Workspace instructions (AGENTS.md)"),
        text: text.into(),
    };
    let with = |text: Option<&str>, prefix| Build {
        prefix,
        instructions: text.map(section).into_iter().collect(),
        ..Build::default()
    };
    say(&manager, &session, ChatRole::User, "first").await;
    let first = send_with(&manager, &session, with(Some("rules v1"), "instructions")).await;
    assert_eq!(texts(&first), ["instructions", "rules v1", "first"]);
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "next").await;
    let changed = send_with(&manager, &session, with(Some("rules v2"), "instructions")).await;
    assert_extends(&changed, &first);
    assert_eq!(
        texts(&changed).last().unwrap(),
        "Workspace instructions (AGENTS.md) changed; this version replaces the earlier one.\n\nrules v2"
    );
    let providers = manager.cloned_provider_manager();
    drop(manager);
    let manager = AgentManager::new(
        providers,
        root.clone(),
        open_persistence(&root).await,
        root.clone(),
    );
    assert_eq!(
        send_with(&manager, &session, with(Some("rules v2"), "instructions"))
            .await
            .messages,
        changed.messages
    );
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "later").await;
    let removed = send_with(&manager, &session, with(None, "instructions")).await;
    assert_extends(&removed, &changed);
    assert_eq!(
        texts(&removed).last().unwrap(),
        "Workspace instructions (AGENTS.md) was removed; its instructions no longer apply."
    );
    let readded = send_with(&manager, &session, with(Some("rules v3"), "new prefix")).await;
    assert_eq!(texts(&readded)[..2], ["new prefix", "rules v3"]);
    assert!(!texts(&readded).join("\n").contains("rules v1"));
    assert!(!texts(&readded).join("\n").contains("no longer apply"));
    cleanup_dir(root).await;
}

#[tokio::test]
async fn under_pressure_a_viable_cleanup_beats_compaction_without_known_prices() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let a = root.join("a.txt");
    let big = |marker: &str| format!("{marker}\n{}", "x".repeat(40_000));
    tokio::fs::write(&a, big("old")).await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &a).await;
    request(&manager, &session).await;
    tokio::fs::write(&a, big("new")).await.unwrap();
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "next").await;
    let pressured = |max_context| Build {
        max_context: Some(max_context),
        ..Build::default()
    };
    let context = build_with(&manager, &session, pressured(16_000)).await;
    assert!(!context.compact_first);
    let contexts = file_contexts(&context.request);
    assert_eq!(contexts.len(), 2);
    assert!(contexts[0].contains("1|new") && !contexts[0].contains(FILE_REPLACED));
    assert!(contexts[1].starts_with("Context: "));
    submit(&manager, &session, "mock-model", &context).await;
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "next").await;
    let full = build_with(&manager, &session, pressured(8_000)).await;
    assert!(full.compact_first);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn sent_layouts_and_outdated_snapshots_survive_manager_restart() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("file.txt");
    tokio::fs::write(&path, "persistent\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "read").await;
    open(&manager, &session, &path).await;
    request(&manager, &session).await;
    tokio::fs::write(&path, "changed\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "later").await;
    let before = request(&manager, &session).await;
    assert!(texts(&before).join("\n").contains("1|persistent"));
    let stored_texts = || {
        rusqlite::Connection::open(root.join("kraai.sqlite3"))
            .unwrap()
            .prepare("SELECT id, text FROM context_texts ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let stored = stored_texts();
    let providers = manager.cloned_provider_manager();
    drop(manager);
    let persistence = open_persistence(&root).await;
    let manager = AgentManager::new(providers, root.clone(), persistence, root.clone());
    assert_eq!(request(&manager, &session).await.messages, before.messages);
    assert_eq!(stored_texts(), stored);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn compaction_moves_current_snapshots_before_the_conversation_once() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("file.txt");
    tokio::fs::write(&path, "exact snapshot\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "task").await;
    open(&manager, &session, &path).await;
    request(&manager, &session).await;
    let boundary = say(&manager, &session, ChatRole::Assistant, "done").await;
    let checkpoint = CompactionCheckpoint {
        covered_through: boundary.clone(),
        superseded_usage: vec![],
        context_tokens: None,
        max_context: None,
        previous_boundary: None,
        replacement: vec![
            ConversationItem::User {
                content: "task".into(),
            },
            ConversationItem::Compaction {
                provider_id: ProviderId::new("mock"),
                provider_type: "mock".into(),
                payload: serde_json::json!({"type":"compaction", "encrypted_content":"opaque"}),
            },
        ],
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        prompt_version: 1,
        usage: None,
    };
    SqliteCompactionStore::new(&root)
        .save(&session, &checkpoint)
        .await
        .unwrap();
    let compacted = request(&manager, &session).await;
    assert_eq!(compacted.messages.len(), 4);
    assert!(texts(&compacted)[3].contains("exact snapshot"));
    assert_eq!(
        manager
            .context_state_store
            .load(&session)
            .await
            .unwrap()
            .entries[0]
            .anchor,
        None
    );
    say(&manager, &session, ChatRole::User, "continue").await;
    let next = request(&manager, &session).await;
    assert_extends(&next, &compacted);
    close(&manager, &session, &path).await;
    let closed = request(&manager, &session).await;
    assert_extends(&closed, &next);
    assert!(texts(&closed).last().unwrap().contains("was closed"));
    cleanup_dir(root).await;
}

#[tokio::test]
async fn unreadable_files_get_a_replacement_and_recovery_refreshes_them() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("file.txt");
    tokio::fs::write(&path, "before\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "read").await;
    open(&manager, &session, &path).await;
    let readable = request(&manager, &session).await;
    tokio::fs::write(&path, [0xff]).await.unwrap();
    let unavailable = request(&manager, &session).await;
    assert_extends(&unavailable, &readable);
    let newest = texts(&unavailable).pop().unwrap();
    assert!(newest.contains("temporarily unavailable") && newest.ends_with(FILE_REPLACED));
    say(&manager, &session, ChatRole::User, "continue").await;
    let unchanged_error = request(&manager, &session).await;
    assert_extends(&unchanged_error, &unavailable);
    tokio::fs::write(&path, "recovered\n").await.unwrap();
    assert!(
        texts(&request(&manager, &session).await)
            .last()
            .unwrap()
            .contains("recovered")
    );
    tokio::fs::write(&path, [0xff]).await.unwrap();
    request(&manager, &session).await;
    tokio::fs::write(&path, "recovered\n").await.unwrap();
    let newest = texts(&request(&manager, &session).await).pop().unwrap();
    assert!(newest.contains("1|recovered") && newest.ends_with(FILE_REPLACED));
    tokio::fs::remove_file(&path).await.unwrap();
    let removed = build_with(&manager, &session, Build::default()).await;
    assert!(
        removed
            .notifications
            .iter()
            .any(|notification| notification.contains("automatically closed"))
    );
    assert!(
        texts(&removed.request)
            .last()
            .unwrap()
            .contains("was automatically closed because it no longer exists")
    );
    submit(&manager, &session, "mock-model", &removed).await;
    tokio::fs::write(&path, "replacement\n").await.unwrap();
    assert!(
        !texts(&request(&manager, &session).await)
            .join("\n")
            .contains("replacement")
    );
    cleanup_dir(root).await;
}

#[tokio::test]
async fn abandoned_anchors_move_to_the_current_tip_without_changing_recorded_history() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("file.txt");
    tokio::fs::write(&path, "contents\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    say(&manager, &session, ChatRole::User, "abandoned").await;
    open(&manager, &session, &path).await;
    request(&manager, &session).await;
    manager.undo_last_user_message(&session).await.unwrap();
    let latest = say(&manager, &session, ChatRole::User, "replacement").await;
    let current = request(&manager, &session).await;
    assert_eq!(texts(&current)[2], "replacement");
    assert!(texts(&current)[3].contains("contents"));
    assert_eq!(
        manager
            .context_state_store
            .load(&session)
            .await
            .unwrap()
            .entries[0]
            .anchor,
        Some(latest)
    );
    cleanup_dir(root).await;
}

#[tokio::test]
async fn rebuilt_files_go_to_the_end_with_the_least_likely_to_change_first() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    say(&manager, &session, ChatRole::User, "task").await;
    let stable = root.join("stable.txt");
    let busy = root.join("busy.txt");
    tokio::fs::write(&stable, "stable\n").await.unwrap();
    tokio::fs::write(&busy, "busy v0\n").await.unwrap();
    open(&manager, &session, &busy).await;
    open(&manager, &session, &stable).await;
    request(&manager, &session).await;
    for version in 1..4 {
        tokio::fs::write(&busy, format!("busy v{version}\n"))
            .await
            .unwrap();
        say(&manager, &session, ChatRole::Assistant, "work").await;
        say(&manager, &session, ChatRole::User, "next").await;
        request(&manager, &session).await;
    }
    let rebuilt = send_with(
        &manager,
        &session,
        Build {
            prefix: "changed instructions",
            ..Build::default()
        },
    )
    .await;
    let contexts = file_contexts(&rebuilt);
    assert_eq!(contexts.len(), 2);
    assert!(contexts[0].contains("1|stable") && contexts[1].contains("1|busy v3"));
    assert!(matches!(
        rebuilt.messages.last().map(|item| &**item),
        Some(ConversationItem::FileContext { .. })
    ));
    cleanup_dir(root).await;
}

async fn open_from_script(
    manager: &AgentManager,
    session: &SessionId,
    source: &MessageId,
    path: &Path,
) {
    let execution = kraai_execution_types::ScriptExecutionId::new(Ulid::generate());
    manager
        .persistence
        .executions()
        .create(kraai_persistence::NewScriptExecution {
            id: execution.clone(),
            session_id: session.clone(),
            source_message_id: source.clone(),
            call_id: ToolCallId::new("call"),
            profile: manager
                .resolve_selected_profile(&manager.require_session(session).await.unwrap())
                .unwrap()
                .snapshot(),
            source: b"open".to_vec(),
            rewrites: Default::default(),
            requested_capabilities: Default::default(),
            effective_capabilities: Default::default(),
            timeout: None,
        })
        .await
        .unwrap();
    manager
        .context_state_store
        .append_command(
            session,
            &execution,
            1,
            &kraai_execution_types::CommandInvocationId::new(Ulid::generate()),
            "kraai-open-files",
            vec![ContextStateMutation::OpenFile {
                path: path.into(),
                scope: OpenFileScope::Host,
            }],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn undo_drops_files_opened_by_the_undone_turn() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let kept = root.join("kept.txt");
    let undone = root.join("undone.txt");
    tokio::fs::write(&kept, "kept contents\n").await.unwrap();
    tokio::fs::write(&undone, "undone contents\n")
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::User, "first".into(), None)
        .await
        .unwrap();
    let first_reply = manager
        .add_message(&session, ChatRole::Assistant, "opening".into(), None)
        .await
        .unwrap();
    open_from_script(&manager, &session, &first_reply, &kept).await;
    manager
        .add_message(&session, ChatRole::User, "second".into(), None)
        .await
        .unwrap();
    let second_reply = manager
        .add_message(&session, ChatRole::Assistant, "opening more".into(), None)
        .await
        .unwrap();
    open_from_script(&manager, &session, &second_reply, &undone).await;
    let before = texts(&request(&manager, &session).await).join("\n");
    assert!(before.contains("undone contents"));
    manager.undo_last_user_message(&session).await.unwrap();
    let after = texts(&request(&manager, &session).await).join("\n");
    assert!(after.contains("kept contents"));
    assert!(!after.contains("undone contents"));
    cleanup_dir(root).await;
}

#[tokio::test]
async fn undo_past_compaction_drops_files_opened_by_the_compacted_turn() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("compacted.txt");
    tokio::fs::write(&path, "compacted contents\n")
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::User, "first".into(), None)
        .await
        .unwrap();
    let reply = manager
        .add_message(&session, ChatRole::Assistant, "opening".into(), None)
        .await
        .unwrap();
    open_from_script(&manager, &session, &reply, &path).await;
    SqliteCompactionStore::new(&root)
        .save(
            &session,
            &CompactionCheckpoint {
                covered_through: reply.clone(),
                superseded_usage: vec![],
                context_tokens: None,
                max_context: None,
                previous_boundary: None,
                replacement: vec![ConversationItem::Compaction {
                    provider_id: ProviderId::new("mock"),
                    provider_type: "mock".into(),
                    payload: serde_json::json!({"type":"compaction", "encrypted_content":"opaque"}),
                }],
                provider_id: ProviderId::new("mock"),
                model_id: ModelId::new("mock-model"),
                prompt_version: 1,
                usage: None,
            },
        )
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::User, "second".into(), None)
        .await
        .unwrap();
    assert!(
        texts(&request(&manager, &session).await)
            .join("\n")
            .contains("compacted contents")
    );
    let document = manager.context_state_store.load(&session).await.unwrap();
    assert!(document.events.is_empty());
    assert_eq!(document.opened.len(), 1);
    manager.undo_last_user_message(&session).await.unwrap();
    manager.undo_last_user_message(&session).await.unwrap();
    assert!(
        manager
            .context_state_store
            .load(&session)
            .await
            .unwrap()
            .open_files()
            .is_empty()
    );
    manager
        .add_message(&session, ChatRole::User, "again".into(), None)
        .await
        .unwrap();
    assert!(
        !texts(&request(&manager, &session).await)
            .join("\n")
            .contains("compacted contents")
    );
    cleanup_dir(root).await;
}

async fn record(manager: &AgentManager, session: &SessionId, mutation: ContextStateMutation) {
    manager
        .context_state_store
        .append_runtime(session, "test", vec![mutation])
        .await
        .unwrap();
}

#[tokio::test]
async fn files_the_model_edits_are_shown_again_only_after_a_failed_edit_or_outside_change() {
    use kraai_workspace_fs::content_digest;
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let a = root.join("a.txt");
    tokio::fs::write(&a, "one\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &a).await;
    let first = request(&manager, &session).await;
    assert!(texts(&first).join("\n").contains("1|one"));

    say(&manager, &session, ChatRole::Assistant, "edit").await;
    tokio::fs::write(&a, "two\n").await.unwrap();
    record(
        &manager,
        &session,
        ContextStateMutation::EditFile {
            path: a.clone(),
            previous: Some(content_digest("one\n")),
            digest: content_digest("two\n"),
        },
    )
    .await;
    let edited = request(&manager, &session).await;
    assert_extends(&edited, &first);
    assert!(!texts(&edited).join("\n").contains("1|two"));

    say(&manager, &session, ChatRole::Assistant, "failed edit").await;
    record(
        &manager,
        &session,
        ContextStateMutation::FailEdit { path: a.clone() },
    )
    .await;
    let failed = request(&manager, &session).await;
    assert_extends(&failed, &edited);
    let newest = texts(&failed).pop().unwrap();
    assert!(newest.contains("1|two") && newest.ends_with(FILE_REPLACED));

    say(&manager, &session, ChatRole::Assistant, "format").await;
    tokio::fs::write(&a, "three\n").await.unwrap();
    record(
        &manager,
        &session,
        ContextStateMutation::EditFile {
            path: a.clone(),
            previous: Some(content_digest("two\n")),
            digest: content_digest("four\n"),
        },
    )
    .await;
    let outside = request(&manager, &session).await;
    assert_extends(&outside, &failed);
    assert!(texts(&outside).pop().unwrap().contains("1|three"));
    cleanup_dir(root).await;
}
