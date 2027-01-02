use super::super::*;
use super::common::{answered, cleanup_dir, open_persistence, test_manager};
use kraai_persistence::{CompactionCheckpoint, SqliteCompactionStore};

fn prompt(prefix: &str) -> prompts::TurnSystemPrompt {
    prompts::TurnSystemPrompt {
        prefix: prefix.to_string(),
        instructions: Vec::new(),
        discovery_warnings: Vec::new(),
        workspace_dir: PathBuf::new(),
    }
}

fn checkpoint(
    boundary: MessageId,
    previous: Option<MessageId>,
    summary: &str,
) -> CompactionCheckpoint {
    CompactionCheckpoint {
        covered_through: boundary,
        superseded_usage: Vec::new(),
        context_tokens: None,
        max_context: None,
        previous_boundary: previous,
        replacement: vec![ConversationItem::Assistant {
            items: vec![AssistantItem::Text {
                phase: AssistantPhase::FinalAnswer,
                text: summary.to_string(),
            }],
        }],
        model_id: ModelId::new("mock-model"),
        provider_id: ProviderId::new("mock"),
        prompt_version: 1,
        usage: None,
    }
}

async fn context(manager: &AgentManager, session: &SessionId) -> model_context::ModelHistory {
    let tip = manager
        .get_tip(session)
        .await
        .unwrap()
        .expect("missing tip");
    manager
        .get_model_history(
            session,
            &tip,
            (&ProviderId::new("mock"), &ModelId::new("mock-model")),
            Some("mock"),
            false,
        )
        .await
        .unwrap()
}

/// The digest `reply` carries when it answered exactly the items before it in the request
/// built now.
async fn answered_now(
    manager: &AgentManager,
    session: &SessionId,
    system: &prompts::TurnSystemPrompt,
    tool: Option<ScriptToolDefinition>,
    reply: &str,
) -> Option<u64> {
    let built = manager
        .build_model_context(
            session,
            context(manager, session).await,
            system,
            tool,
            None,
            crate::manager::model_context::ModelTarget {
                selection: &kraai_types::ModelSelection {
                    provider_id: ProviderId::new("mock"),
                    model_id: ModelId::new("mock-model"),
                    options: Default::default(),
                },
                providers: &manager.cloned_provider_manager(),
            },
        )
        .await
        .unwrap();
    let digest = answered(&built.request, reply);
    assert!(digest.is_some(), "{reply} is not in the request");
    digest
}

#[tokio::test]
async fn compaction_restart_selects_latest_ancestor_and_refreshes_system_context() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let first = manager
        .add_message(&session, ChatRole::User, "old request".into(), None)
        .await
        .unwrap();
    let second = manager
        .add_message(&session, ChatRole::Assistant, "old answer".into(), None)
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::User, "latest request".into(), None)
        .await
        .unwrap();
    let original = manager.get_chat_history(&session).await.unwrap();
    let store = SqliteCompactionStore::new(&data_dir);
    store
        .save(
            &session,
            &checkpoint(first.clone(), None, "obsolete summary"),
        )
        .await
        .unwrap();
    store
        .save(
            &session,
            &checkpoint(second, Some(first), "selected summary"),
        )
        .await
        .unwrap();
    let providers = manager.cloned_provider_manager();
    drop(manager);
    let persistence = open_persistence(&data_dir).await;
    let reopened = AgentManager::new(providers, data_dir.clone(), persistence, data_dir.clone());
    for prefix in ["current instructions", "new instructions"] {
        let built = reopened
            .build_model_context(
                &session,
                context(&reopened, &session).await,
                &prompt(prefix),
                None,
                None,
                crate::manager::model_context::ModelTarget {
                    selection: &kraai_types::ModelSelection {
                        provider_id: ProviderId::new("mock"),
                        model_id: ModelId::new("mock-model"),
                        options: Default::default(),
                    },
                    providers: &reopened.cloned_provider_manager(),
                },
            )
            .await
            .unwrap();
        let pending = built.compact_first.then_some(());
        let request = built.request;
        assert!(pending.is_none());
        assert_eq!(request.messages.len(), 3);
        assert_eq!(
            request.messages.first().map(|item| &**item),
            Some(&ConversationItem::System {
                text: prefix.into()
            })
        );
        let summary = request
            .messages
            .get(1)
            .map(|item| item.display_text())
            .expect("missing summary");
        assert!(summary.contains("selected summary"));
        assert!(!summary.contains("obsolete summary"));
        assert_eq!(
            request.messages.get(2).map(|item| &**item),
            Some(&ConversationItem::User {
                content: "latest request".into()
            })
        );
    }
    assert_eq!(
        serde_json::to_value(reopened.get_chat_history(&session).await.unwrap()).unwrap(),
        serde_json::to_value(original).unwrap()
    );
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn compaction_undo_past_boundary_excludes_abandoned_branch_checkpoint() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    manager
        .add_message(&session, ChatRole::User, "first request".into(), None)
        .await
        .unwrap();
    let shared = manager
        .add_message(&session, ChatRole::Assistant, "shared answer".into(), None)
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::User, "abandoned request".into(), None)
        .await
        .unwrap();
    let abandoned = manager
        .add_message(
            &session,
            ChatRole::Assistant,
            "abandoned answer".into(),
            None,
        )
        .await
        .unwrap();
    let store = SqliteCompactionStore::new(&data_dir);
    store
        .save(
            &session,
            &checkpoint(shared.clone(), None, "shared summary"),
        )
        .await
        .unwrap();
    store
        .save(
            &session,
            &checkpoint(abandoned.clone(), Some(shared), "abandoned summary"),
        )
        .await
        .unwrap();
    assert_eq!(
        manager.undo_last_user_message(&session).await.unwrap(),
        Some("abandoned request".into())
    );
    manager
        .add_message(&session, ChatRole::User, "replacement request".into(), None)
        .await
        .unwrap();
    let request = manager
        .build_model_context(
            &session,
            context(&manager, &session).await,
            &prompt("system"),
            None,
            None,
            crate::manager::model_context::ModelTarget {
                selection: &kraai_types::ModelSelection {
                    provider_id: ProviderId::new("mock"),
                    model_id: ModelId::new("mock-model"),
                    options: Default::default(),
                },
                providers: &manager.cloned_provider_manager(),
            },
        )
        .await
        .unwrap()
        .request;
    let serialized = serde_json::to_string(&request.messages).unwrap();
    assert!(serialized.contains("shared summary"));
    assert!(serialized.contains("replacement request"));
    assert!(!serialized.contains("abandoned"));
    assert!(store.get(&session, &abandoned).await.unwrap().is_none());
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn compaction_keeps_latest_covered_user_verbatim_across_repeated_checkpoints() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let user = "Preserve this exact constraint: do not publish.";
    manager
        .add_message(&session, ChatRole::User, user.into(), None)
        .await
        .unwrap();
    let first = manager
        .add_message(&session, ChatRole::Assistant, "first work".into(), None)
        .await
        .unwrap();
    let store = SqliteCompactionStore::new(&data_dir);
    store
        .save(&session, &checkpoint(first.clone(), None, "first summary"))
        .await
        .unwrap();
    for iteration in 0..2 {
        let request = manager
            .build_model_context(
                &session,
                context(&manager, &session).await,
                &prompt("system"),
                None,
                None,
                crate::manager::model_context::ModelTarget {
                    selection: &kraai_types::ModelSelection {
                        provider_id: ProviderId::new("mock"),
                        model_id: ModelId::new("mock-model"),
                        options: Default::default(),
                    },
                    providers: &manager.cloned_provider_manager(),
                },
            )
            .await
            .unwrap()
            .request;
        assert_eq!(
            request
                .messages
                .iter()
                .filter(|item| matches!(&***item, ConversationItem::User { content: text } if text.display_text() == user))
                .count(),
            1
        );
        assert_eq!(
            request.messages.get(1).map(|item| &**item),
            Some(&ConversationItem::User {
                content: user.into()
            })
        );
        let summary = request.messages.get(2).expect("missing summary");
        assert!(matches!(&**summary, ConversationItem::Assistant { .. }));
        assert!(summary.display_text().contains(if iteration == 0 {
            "first summary"
        } else {
            "second summary"
        }));
        if iteration == 0 {
            let second = manager
                .add_message(&session, ChatRole::Assistant, "second work".into(), None)
                .await
                .unwrap();
            store
                .save(
                    &session,
                    &checkpoint(second, Some(first.clone()), "second summary"),
                )
                .await
                .unwrap();
        }
    }
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn compaction_triggers_at_the_compaction_point_of_reported_usage_and_unreported_content() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    manager
        .add_message(&session, ChatRole::User, "large input".into(), None)
        .await
        .unwrap();
    let assistant = manager
        .add_message(&session, ChatRole::Assistant, "answer".into(), None)
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::User, "next".into(), None)
        .await
        .unwrap();
    let system = prompt("instructions");
    let tool = ScriptToolDefinition {
        name: "tool".into(),
        description: "tool instructions".into(),
    };
    let digest = answered_now(&manager, &session, &system, Some(tool.clone()), "answer").await;
    for (input, expected) in [(6793, false), (6794, true), (8800, true), (3200, false)] {
        let mut message = manager
            .message_store
            .get(&assistant)
            .await
            .unwrap()
            .unwrap();
        message.generation = Some(MessageGeneration {
            options: Default::default(),
            provider_id: ProviderId::new("mock"),
            model_id: ModelId::new("mock-model"),
            max_context: Some(10_000),
            usage: Some(TokenUsage {
                input_tokens: input,
                cache_read_tokens: 700,
                cache_write_tokens: 100,
                output_tokens: 300,
                reasoning_tokens: 100,
                ..Default::default()
            }),
            request_digest: digest,
            dropped_reasoning: Vec::new(),
        });
        manager.message_store.save(&message).await.unwrap();
        let displayed = manager
            .get_session_context_usage(&session)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(displayed.usage.used_context_tokens(), input + 1200);
        let pending = manager
            .build_model_context(
                &session,
                context(&manager, &session).await,
                &system,
                Some(tool.clone()),
                Some(8_000),
                crate::manager::model_context::ModelTarget {
                    selection: &kraai_types::ModelSelection {
                        provider_id: ProviderId::new("mock"),
                        model_id: ModelId::new("mock-model"),
                        options: Default::default(),
                    },
                    providers: &manager.cloned_provider_manager(),
                },
            )
            .await
            .unwrap()
            .due_compaction();
        assert_eq!(pending.is_some(), expected);
    }
    for limit in [None, Some(usize::MAX)] {
        let pending = manager
            .build_model_context(
                &session,
                context(&manager, &session).await,
                &system,
                None,
                limit,
                crate::manager::model_context::ModelTarget {
                    selection: &kraai_types::ModelSelection {
                        provider_id: ProviderId::new("mock"),
                        model_id: ModelId::new("mock-model"),
                        options: Default::default(),
                    },
                    providers: &manager.cloned_provider_manager(),
                },
            )
            .await
            .unwrap()
            .due_compaction();
        assert!(pending.is_none());
    }
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn usage_reported_by_another_model_is_not_reused_as_a_measurement() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    manager
        .add_message(&session, ChatRole::User, "large input".into(), None)
        .await
        .unwrap();
    let assistant = manager
        .add_message(&session, ChatRole::Assistant, "answer".into(), None)
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::User, "next".into(), None)
        .await
        .unwrap();
    let digest = answered_now(&manager, &session, &prompt("system"), None, "answer").await;
    let mut message = manager
        .message_store
        .get(&assistant)
        .await
        .unwrap()
        .unwrap();
    message.generation = Some(MessageGeneration {
        options: Default::default(),
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        max_context: Some(10_000),
        usage: Some(TokenUsage {
            input_tokens: 100,
            ..Default::default()
        }),
        request_digest: digest,
        dropped_reasoning: Vec::new(),
    });
    manager.message_store.save(&message).await.unwrap();
    for (model, measured) in [("mock-model", true), ("other-model", false)] {
        let context = manager
            .build_model_context(
                &session,
                context(&manager, &session).await,
                &prompt("system"),
                None,
                Some(8_000),
                crate::manager::model_context::ModelTarget {
                    selection: &kraai_types::ModelSelection {
                        provider_id: ProviderId::new("mock"),
                        model_id: ModelId::new(model),
                        options: Default::default(),
                    },
                    providers: &manager.cloned_provider_manager(),
                },
            )
            .await
            .unwrap();
        assert_eq!(context.request.measured.is_some(), measured);
        let compaction = context.compaction.expect("missing compaction");
        assert_eq!(compaction.history[compaction.tail_start].id, assistant);
    }
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn compaction_does_not_reuse_usage_before_a_checkpoint() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let boundary = manager
        .add_message(&session, ChatRole::User, "large input".into(), None)
        .await
        .unwrap();
    let assistant = manager
        .add_message(&session, ChatRole::Assistant, "answer".into(), None)
        .await
        .unwrap();
    let system = prompt("instructions");
    let pending = manager
        .build_model_context(
            &session,
            context(&manager, &session).await,
            &system,
            None,
            Some(8_000),
            crate::manager::model_context::ModelTarget {
                selection: &kraai_types::ModelSelection {
                    provider_id: ProviderId::new("mock"),
                    model_id: ModelId::new("mock-model"),
                    options: Default::default(),
                },
                providers: &manager.cloned_provider_manager(),
            },
        )
        .await
        .unwrap()
        .due_compaction();
    assert!(pending.is_none());
    let digest = answered_now(&manager, &session, &system, None, "answer").await;
    let mut message = manager
        .message_store
        .get(&assistant)
        .await
        .unwrap()
        .unwrap();
    message.generation = Some(MessageGeneration {
        options: Default::default(),
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        max_context: Some(10_000),
        usage: Some(TokenUsage {
            input_tokens: 8000,
            ..Default::default()
        }),
        request_digest: digest,
        dropped_reasoning: Vec::new(),
    });
    manager.message_store.save(&message).await.unwrap();
    let store = SqliteCompactionStore::new(&data_dir);
    let mut saved = checkpoint(boundary, None, "summary");
    manager
        .add_message(&session, ChatRole::User, "abandoned request".into(), None)
        .await
        .unwrap();
    let abandoned = manager
        .add_message(
            &session,
            ChatRole::Assistant,
            "abandoned answer".into(),
            None,
        )
        .await
        .unwrap();
    let mut abandoned_message = manager
        .message_store
        .get(&abandoned)
        .await
        .unwrap()
        .unwrap();
    abandoned_message.generation = message.generation.clone();
    manager
        .message_store
        .save(&abandoned_message)
        .await
        .unwrap();
    saved.superseded_usage = vec![assistant, abandoned];
    store.save(&session, &saved).await.unwrap();
    assert_eq!(
        manager.undo_last_user_message(&session).await.unwrap(),
        Some("abandoned request".into())
    );
    let resumed = manager
        .add_message(&session, ChatRole::User, "continue".into(), None)
        .await
        .unwrap();
    let pending = manager
        .build_model_context(
            &session,
            context(&manager, &session).await,
            &system,
            None,
            Some(8_000),
            crate::manager::model_context::ModelTarget {
                selection: &kraai_types::ModelSelection {
                    provider_id: ProviderId::new("mock"),
                    model_id: ModelId::new("mock-model"),
                    options: Default::default(),
                },
                providers: &manager.cloned_provider_manager(),
            },
        )
        .await
        .unwrap()
        .due_compaction();
    assert!(pending.is_none());
    let next = manager
        .add_message(&session, ChatRole::Assistant, "new answer".into(), None)
        .await
        .unwrap();
    let digest = answered_now(&manager, &session, &system, None, "new answer").await;
    let mut next_message = manager.message_store.get(&next).await.unwrap().unwrap();
    next_message.generation = message.generation;
    if let Some(generation) = &mut next_message.generation {
        generation.request_digest = digest;
    }
    manager.message_store.save(&next_message).await.unwrap();
    let pending = manager
        .build_model_context(
            &session,
            context(&manager, &session).await,
            &system,
            None,
            Some(8_000),
            crate::manager::model_context::ModelTarget {
                selection: &kraai_types::ModelSelection {
                    provider_id: ProviderId::new("mock"),
                    model_id: ModelId::new("mock-model"),
                    options: Default::default(),
                },
                providers: &manager.cloned_provider_manager(),
            },
        )
        .await
        .unwrap()
        .due_compaction();
    let pending = pending.expect("expected compaction after new usage");
    assert_eq!(pending.covered_through(), Some(&resumed));
    assert_eq!(
        pending
            .history
            .get(pending.tail_start)
            .map(|message| &message.id),
        Some(&next)
    );
    assert_eq!(pending.previous_boundary, Some(saved.covered_through));
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn switching_provider_or_model_rebuilds_history_before_native_checkpoint() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    manager
        .add_message(&session, ChatRole::User, "original task".into(), None)
        .await
        .unwrap();
    let boundary = manager
        .add_message(
            &session,
            ChatRole::Assistant,
            "original findings".into(),
            None,
        )
        .await
        .unwrap();
    let mut saved = checkpoint(boundary, None, "unused");
    saved.replacement = vec![
        ConversationItem::User {
            content: "original task".into(),
        },
        ConversationItem::Compaction {
            provider_id: ProviderId::new("mock"),
            provider_type: "mock".into(),
            payload: serde_json::json!({"type":"compaction","encrypted_content":"opaque"}),
        },
    ];
    SqliteCompactionStore::new(&data_dir)
        .save(&session, &saved)
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::User, "continue".into(), None)
        .await
        .unwrap();
    let tip = manager
        .get_tip(&session)
        .await
        .unwrap()
        .expect("missing tip");
    for (provider, model, native) in [
        ("mock", "mock-model", true),
        ("other", "mock-model", false),
        ("mock", "other-model", false),
    ] {
        let provider = ProviderId::new(provider);
        let model = ModelId::new(model);
        let history = manager
            .get_model_history(&session, &tip, (&provider, &model), Some("mock"), false)
            .await
            .unwrap();
        let request = manager
            .build_model_context(
                &session,
                history,
                &prompt("instructions"),
                None,
                None,
                crate::manager::model_context::ModelTarget {
                    selection: &kraai_types::ModelSelection {
                        provider_id: provider.clone(),
                        model_id: model.clone(),
                        options: Default::default(),
                    },
                    providers: &manager.cloned_provider_manager(),
                },
            )
            .await
            .unwrap()
            .request;
        assert_eq!(
            request
                .messages
                .iter()
                .any(|item| matches!(&**item, ConversationItem::Compaction { .. })),
            native
        );
        assert_eq!(
            request
                .messages
                .iter()
                .any(|item| item.display_text() == "original findings"),
            !native
        );
        assert_eq!(request.messages.iter().filter(|item| matches!(&***item, ConversationItem::User { content } if content.as_text() == Some("original task"))).count(), 1);
    }
    cleanup_dir(data_dir).await;
}

async fn projected_compaction(
    manager: &AgentManager,
    session: &SessionId,
) -> Option<crate::ContextCompaction> {
    manager
        .build_model_context(
            session,
            context(manager, session).await,
            &prompt("instructions"),
            None,
            Some(8_000),
            crate::manager::model_context::ModelTarget {
                selection: &kraai_types::ModelSelection {
                    provider_id: ProviderId::new("mock"),
                    model_id: ModelId::new("mock-model"),
                    options: Default::default(),
                },
                providers: &manager.cloned_provider_manager(),
            },
        )
        .await
        .unwrap()
        .due_compaction()
}

#[tokio::test]
async fn compaction_triggers_on_the_projected_size_of_content_without_reported_usage() {
    let (manager, data_dir) = test_manager().await;
    let unreported = manager.create_session().await.unwrap();
    manager
        .add_message(
            &unreported,
            ChatRole::User,
            "x".repeat(kraai_types::BYTES_PER_TOKEN * 8_000).into(),
            None,
        )
        .await
        .unwrap();
    assert!(projected_compaction(&manager, &unreported).await.is_some());

    let reported = manager.create_session().await.unwrap();
    manager
        .add_message(&reported, ChatRole::User, "small".into(), None)
        .await
        .unwrap();
    let assistant = manager
        .add_message(&reported, ChatRole::Assistant, "answer".into(), None)
        .await
        .unwrap();
    let digest = answered_now(&manager, &reported, &prompt("instructions"), None, "answer").await;
    let mut message = manager
        .message_store
        .get(&assistant)
        .await
        .unwrap()
        .unwrap();
    message.generation = Some(MessageGeneration {
        options: Default::default(),
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        max_context: Some(10_000),
        usage: Some(TokenUsage {
            input_tokens: 4_000,
            ..Default::default()
        }),
        request_digest: digest,
        dropped_reasoning: Vec::new(),
    });
    manager.message_store.save(&message).await.unwrap();
    manager
        .add_message(
            &reported,
            ChatRole::User,
            "x".repeat(kraai_types::BYTES_PER_TOKEN * 3_000).into(),
            None,
        )
        .await
        .unwrap();
    assert!(projected_compaction(&manager, &reported).await.is_none());
    manager
        .add_message(
            &reported,
            ChatRole::User,
            "x".repeat(kraai_types::BYTES_PER_TOKEN * 1_000).into(),
            None,
        )
        .await
        .unwrap();
    assert!(projected_compaction(&manager, &reported).await.is_some());
    cleanup_dir(data_dir).await;
}

fn selection() -> kraai_types::ModelSelection {
    kraai_types::ModelSelection {
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        options: Default::default(),
    }
}

async fn exchange(manager: &AgentManager, session: &SessionId, usage: Option<usize>) -> MessageId {
    manager
        .add_message(session, ChatRole::User, "question".into(), None)
        .await
        .unwrap();
    let reply = manager
        .add_message(session, ChatRole::Assistant, "answer".into(), None)
        .await
        .unwrap();
    let mut message = manager.message_store.get(&reply).await.unwrap().unwrap();
    message.generation = Some(MessageGeneration {
        options: Default::default(),
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        max_context: Some(10_000),
        usage: usage.map(|input_tokens| TokenUsage {
            input_tokens,
            ..Default::default()
        }),
        request_digest: None,
        dropped_reasoning: Vec::new(),
    });
    manager.message_store.save(&message).await.unwrap();
    reply
}

#[tokio::test]
async fn the_last_reply_is_kept_when_the_provider_reports_no_usage() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    exchange(&manager, &session, None).await;
    let last = exchange(&manager, &session, None).await;

    let prepared = manager
        .prepare_compaction(&session, selection())
        .await
        .unwrap();

    let compaction = prepared.compaction.expect("missing compaction").compaction;
    assert_eq!(compaction.history[compaction.tail_start].id, last);
    assert!(manager.is_turn_active(&session));
    manager.clear_active_turn(&session);
    assert!(lock(&manager.session_states).live.is_empty());
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn preparing_a_compaction_reports_files_that_were_closed() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    exchange(&manager, &session, None).await;
    let missing = data_dir.join("missing");
    super::file_context::open(&manager, &session, &missing).await;

    let prepared = manager
        .prepare_compaction(&session, selection())
        .await
        .unwrap();

    assert!(prepared.compaction.is_none());
    assert!(
        prepared
            .notifications
            .iter()
            .any(|notification| notification.contains("automatically closed"))
    );
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn a_snapshot_reports_the_context_size_from_when_it_was_captured() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let reply = exchange(&manager, &session, Some(100)).await;
    let later = exchange(&manager, &session, None).await;
    let used = |snapshot: SessionSnapshotData| {
        let usage = snapshot.context_usage.expect("missing context usage");
        usage.usage.used_context_tokens()
    };
    let store = SqliteCompactionStore::new(&data_dir);
    for (boundary, superseded) in [(&reply, vec![later.clone()]), (&later, Vec::new())] {
        let before = manager.capture_session_snapshot(&session).await.unwrap();
        let mut saved = checkpoint(boundary.clone(), None, "summary");
        saved.context_tokens = Some(boundary.as_str().len());
        saved.superseded_usage = superseded;
        store.save(&session, &saved).await.unwrap();
        let after = manager.capture_session_snapshot(&session).await.unwrap();

        let earlier = if boundary == &reply {
            100
        } else {
            reply.as_str().len()
        };
        assert_eq!(used(before.load().await.unwrap()), earlier);
        assert_eq!(used(after.load().await.unwrap()), boundary.as_str().len());
        let current = manager.get_session_context_usage(&session).await.unwrap();
        assert_eq!(
            current.map(|usage| usage.usage.used_context_tokens()),
            saved.context_tokens
        );
    }
    cleanup_dir(data_dir).await;
}

async fn used(manager: &AgentManager, session: &SessionId) -> Option<usize> {
    let snapshot = manager.capture_session_snapshot(session).await.unwrap();
    let captured = snapshot.load().await.unwrap().context_usage;
    let current = manager.get_session_context_usage(session).await.unwrap();
    let [captured, current] = [captured, current]
        .map(|usage| usage.map(|usage| (usage.usage.used_context_tokens(), usage.max_context)));
    assert_eq!(captured, current);
    current.map(|(used, _)| used)
}

async fn compact_at(
    store: &SqliteCompactionStore,
    session: &SessionId,
    boundary: &MessageId,
    superseded: &[&MessageId],
    context_tokens: usize,
) {
    let mut saved = checkpoint(boundary.clone(), None, "summary");
    saved.superseded_usage = superseded.iter().copied().cloned().collect();
    saved.context_tokens = Some(context_tokens);
    saved.max_context = Some(10_000);
    store.save(session, &saved).await.unwrap();
}

#[tokio::test]
async fn the_context_size_after_a_compaction_outlives_the_recent_history() {
    let (manager, data_dir) = test_manager().await;
    let store = SqliteCompactionStore::new(&data_dir);
    for reported in [None, Some(100)] {
        let session = manager.create_session().await.unwrap();
        exchange(&manager, &session, reported).await;
        let boundary = exchange(&manager, &session, reported).await;
        assert_eq!(used(&manager, &session).await, reported);
        let kept = exchange(&manager, &session, reported).await;
        compact_at(&store, &session, &boundary, &[&kept], 7).await;
        assert_eq!(used(&manager, &session).await, Some(7));
        unreported_exchanges(&manager, &session).await;
        assert_eq!(used(&manager, &session).await, Some(7));
        exchange(&manager, &session, Some(50)).await;
        assert_eq!(used(&manager, &session).await, Some(50));
        unreported_exchanges(&manager, &session).await;
        assert_eq!(used(&manager, &session).await, Some(50));
    }
    cleanup_dir(data_dir).await;
}

async fn unreported_exchanges(manager: &AgentManager, session: &SessionId) {
    for _ in 0..SNAPSHOT_HISTORY_LIMIT / 2 + 1 {
        exchange(manager, session, None).await;
    }
}

#[tokio::test]
async fn a_captured_snapshot_outlives_the_session() {
    let (manager, data_dir) = test_manager().await;
    let store = SqliteCompactionStore::new(&data_dir);
    let session = manager.create_session().await.unwrap();
    let boundary = exchange(&manager, &session, Some(100)).await;
    compact_at(&store, &session, &boundary, &[], 7).await;
    unreported_exchanges(&manager, &session).await;
    let snapshot = manager.capture_session_snapshot(&session).await.unwrap();
    manager.delete_session(&session).await.unwrap();
    let usage = snapshot.load().await.unwrap().context_usage;
    assert_eq!(
        usage.map(|usage| usage.usage.used_context_tokens()),
        Some(7)
    );
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn undoing_in_a_fork_returns_to_the_context_of_the_earlier_compaction() {
    let (manager, data_dir) = test_manager().await;
    let store = SqliteCompactionStore::new(&data_dir);
    let session = manager.create_session().await.unwrap();
    let first = exchange(&manager, &session, Some(100)).await;
    let second = exchange(&manager, &session, Some(200)).await;
    compact_at(&store, &session, &first, &[&second], 7).await;
    let third = exchange(&manager, &session, Some(300)).await;
    let fourth = exchange(&manager, &session, Some(400)).await;
    compact_at(&store, &session, &third, &[&fourth], 9).await;
    let workspace = manager
        .get_workspace_dir_state(&session)
        .await
        .unwrap()
        .unwrap()
        .0;
    let fork = manager.fork_session(&session, workspace).await.unwrap();
    assert_eq!(used(&manager, &fork).await, Some(9));

    for expected in [9, 7] {
        manager.undo_last_user_message(&fork).await.unwrap();
        assert_eq!(used(&manager, &fork).await, Some(expected));
    }
    assert_eq!(used(&manager, &session).await, Some(9));
    cleanup_dir(data_dir).await;
}
