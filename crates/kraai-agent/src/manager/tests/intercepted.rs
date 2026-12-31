use super::super::*;
use super::common::{cleanup_dir, test_manager};
use kraai_persistence::QueuedMessage;
use kraai_types::ModelSelection;

#[tokio::test]
async fn rejected_interception_preserves_active_model_and_provider() {
    let (manager, data_dir) = test_manager().await;
    let session_id = manager.create_session().await.unwrap();
    manager
        .persistence
        .sessions()
        .claim_turn(&session_id)
        .await
        .unwrap();
    let first = manager
        .prepare_start_stream(
            &session_id,
            "first".into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    for messages in [Vec::new(), vec!["queued".into()]] {
        let rejected = manager
            .prepare_messages_stream(
                &session_id,
                messages,
                ModelId::new("new-model"),
                ProviderId::new("mock-alternate"),
                Default::default(),
            )
            .await
            .unwrap();
        assert!(rejected.is_none());
        assert!(
            manager
                .persistence
                .sessions()
                .owns_turn(&session_id)
                .await
                .unwrap()
        );
    }
    manager.complete_message(&first.message_id).await.unwrap();
    let continuation = manager
        .prepare_continuation_stream(&session_id)
        .await
        .unwrap()
        .expect("continuation");
    assert_eq!(continuation.model_id, ModelId::new("mock-model"));
    assert_eq!(continuation.provider_id, ProviderId::new("mock"));
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn failed_preparation_appends_no_history() {
    let (manager, data_dir) = test_manager().await;
    let session_id = manager.create_session().await.unwrap();
    let first = manager
        .prepare_start_stream(
            &session_id,
            "first".into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    manager.complete_message(&first.message_id).await.unwrap();
    manager.clear_active_turn(&session_id);
    let workspace = data_dir.join("next");
    tokio::fs::create_dir_all(&workspace).await.unwrap();
    manager
        .set_workspace_dir(&session_id, workspace.clone())
        .await
        .unwrap();
    tokio::fs::write(data_dir.join(AGENTS_MD_FILE_NAME), [0xff])
        .await
        .unwrap();
    let messages = vec!["one".into(), "two".into(), "three".into()];
    let _error = manager
        .prepare_messages_stream(
            &session_id,
            messages.clone(),
            ModelId::new("new-model"),
            ProviderId::new("mock-alternate"),
            Default::default(),
        )
        .await
        .expect_err("preparation fails");
    assert!(!manager.is_turn_active(&session_id));
    assert!(manager.prepare_session(&session_id).await.unwrap());
    assert_eq!(
        manager.get_workspace_dir_state(&session_id).await.unwrap(),
        Some((workspace.clone(), true))
    );
    let restored = lock(&manager.session_states)
        .live
        .get(&session_id)
        .and_then(|state| state.last_selection.clone())
        .expect("original selection");
    assert_eq!(restored.model_id, ModelId::new("mock-model"));
    assert_eq!(restored.provider_id, ProviderId::new("mock"));
    assert_eq!(
        manager.get_tip(&session_id).await.unwrap(),
        Some(first.message_id.clone())
    );

    tokio::fs::remove_file(data_dir.join(AGENTS_MD_FILE_NAME))
        .await
        .unwrap();
    let retry = manager
        .prepare_messages_stream(
            &session_id,
            messages,
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap()
        .expect("retry");
    assert_eq!(
        manager.get_workspace_dir_state(&session_id).await.unwrap(),
        Some((workspace, false))
    );
    let users: Vec<_> = retry
        .provider_request
        .messages
        .iter()
        .filter_map(|item| {
            if let ConversationItem::User { content } = &**item {
                Some(content.as_text().unwrap_or(""))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(users, vec!["first", "one", "two", "three"]);
    let history = manager.history_context(&retry.message_id).await.unwrap();
    let persisted_users: Vec<_> = history
        .iter()
        .rev()
        .filter_map(|message| {
            if let ConversationItem::User { content } = &message.content {
                Some(content.as_text().unwrap_or(""))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(persisted_users, vec!["first", "one", "two", "three"]);
    assert_eq!(
        manager.get_tip(&session_id).await.unwrap(),
        Some(retry.message_id.clone())
    );
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn queued_model_change_after_recovery_consumes_only_the_prepared_prefix() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let store = manager.shared_session_store();
    store.claim_turn(&session).await.unwrap();
    let interrupted = manager
        .prepare_start_stream(
            &session,
            "first".into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    manager.discard_streaming_state(&session).await;

    let selection = ModelSelection {
        model_id: ModelId::new("new-model"),
        provider_id: ProviderId::new("mock-alternate"),
        options: Default::default(),
    };
    let queued = |text: &str| QueuedMessage {
        content: text.into(),
        selection: selection.clone(),
    };
    store
        .enqueue_message(&session, &queued("next"))
        .await
        .unwrap();
    let prefix = store.queued_messages(&session).await.unwrap();
    let later = queued("later");
    store.enqueue_message(&session, &later).await.unwrap();

    let request = manager
        .prepare_queued_stream(&session, prefix, selection.clone())
        .await
        .unwrap()
        .expect("recovered stream");
    assert_eq!(request.model_id, selection.model_id);
    assert_eq!(
        manager.get_session_model(&session).await.unwrap(),
        Some(selection)
    );
    assert!(
        manager
            .get_message(&interrupted.message_id)
            .await
            .unwrap()
            .is_none()
    );
    let remaining = store.queued_messages(&session).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].message, later);
    cleanup_dir(data_dir).await;
}
