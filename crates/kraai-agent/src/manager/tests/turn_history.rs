use super::super::*;
use super::common::{cleanup_dir, open_persistence, test_manager};
use kraai_persistence::{CompactionCheckpoint, StreamDelta};
use kraai_types::ScriptCall;
use std::sync::atomic::{AtomicUsize, Ordering};

struct CountedReads {
    inner: Arc<dyn MessageStore>,
    messages: AtomicUsize,
}

impl CountedReads {
    fn install(manager: &mut AgentManager) -> Arc<Self> {
        let store = Arc::new(Self {
            inner: manager.message_store.clone(),
            messages: AtomicUsize::new(0),
        });
        manager.message_store = store.clone();
        store
    }

    fn take(&self) -> usize {
        self.messages.swap(0, Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl MessageStore for CountedReads {
    async fn read_history(&self, from: &MessageId, limit: usize) -> Result<Vec<Message>> {
        let history = self.inner.read_history(from, limit).await?;
        self.messages.fetch_add(history.len(), Ordering::SeqCst);
        Ok(history)
    }
    async fn get(&self, id: &MessageId) -> Result<Option<Message>> {
        self.inner.get(id).await
    }
    async fn save(&self, message: &Message) -> Result<()> {
        self.inner.save(message).await
    }
    async fn append_stream_deltas(
        &self,
        message_id: &MessageId,
        first_sequence: u64,
        deltas: &[StreamDelta],
    ) -> Result<()> {
        self.inner
            .append_stream_deltas(message_id, first_sequence, deltas)
            .await
    }
    async fn delete(&self, id: &MessageId) -> Result<()> {
        self.inner.delete(id).await
    }
    async fn exists(&self, id: &MessageId) -> Result<bool> {
        self.inner.exists(id).await
    }
    async fn list_ids(&self) -> Result<HashSet<MessageId>> {
        self.inner.list_ids().await
    }
}

type View = (Vec<serde_json::Value>, usize, Option<CompactionCheckpoint>);

async fn view(
    manager: &AgentManager,
    session: &SessionId,
    model: &str,
    latest_user_pending: bool,
) -> View {
    let tip = manager.get_tip(session).await.unwrap().unwrap();
    let history = manager
        .get_model_history(
            session,
            &tip,
            (&ProviderId::new("mock"), &ModelId::new(model)),
            Some("mock"),
            latest_user_pending,
        )
        .await
        .unwrap();
    let messages = history
        .messages
        .iter()
        .map(|message| serde_json::to_value(&**message).unwrap())
        .collect();
    (messages, history.after_checkpoint, history.checkpoint)
}

async fn assert_sends_what_is_stored(manager: &AgentManager, session: &SessionId) {
    assert!(manager.is_turn_active(session));
    let stored = AgentManager::new(
        manager.cloned_provider_manager(),
        PathBuf::new(),
        manager.persistence.clone(),
        manager.storage_root.clone(),
    );
    for (model, latest_user_pending) in [
        ("mock-model", false),
        ("mock-model", false),
        ("new-model", false),
        ("mock-model", true),
        ("mock-model", false),
    ] {
        assert_eq!(
            view(manager, session, model, latest_user_pending).await,
            view(&stored, session, model, latest_user_pending).await,
        );
    }
}

async fn start(manager: &AgentManager, session: &SessionId, text: &str) -> MessageId {
    manager
        .prepare_start_stream(
            session,
            text.into(),
            ModelId::new("mock-model"),
            ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap()
        .message_id
}

async fn proceed(manager: &AgentManager, session: &SessionId) -> PendingStreamRequest {
    manager
        .prepare_continuation_stream(session)
        .await
        .unwrap()
        .unwrap()
}

async fn say(manager: &AgentManager, reply: &MessageId, text: &str) {
    manager
        .append_text_chunk(reply, "text", AssistantPhase::Commentary, text)
        .await
        .unwrap();
}

async fn run_script(manager: &AgentManager, session: &SessionId, reply: &MessageId, output: &str) {
    let call_id = ToolCallId::new(format!("call-{reply}"));
    manager
        .append_script_call(
            reply,
            ScriptCall {
                call_id: call_id.clone(),
                name: "kraai_nushell".into(),
                input: "ls".into(),
                arguments_error: None,
                rewrite: None,
            },
        )
        .await
        .unwrap();
    manager.complete_message(reply).await.unwrap();
    manager
        .add_script_result_to_history(
            session,
            MessageId::new(kraai_persistence::next_id()),
            "coding".into(),
            call_id,
            kraai_types::MessageContent::from(output).into(),
            kraai_execution_types::ScriptExecutionOutcome {
                status: kraai_execution_types::ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
        )
        .await
        .unwrap();
}

async fn compact(manager: &AgentManager, session: &SessionId, summary: &str) {
    manager
        .persistence
        .compactions()
        .save(
            session,
            &CompactionCheckpoint {
                covered_through: manager.get_tip(session).await.unwrap().unwrap(),
                superseded_usage: Vec::new(),
                context_tokens: None,
                max_context: None,
                previous_boundary: None,
                replacement: vec![ConversationItem::Compaction {
                    provider_id: ProviderId::new("mock"),
                    provider_type: "mock".into(),
                    payload: serde_json::json!({"encrypted_content": summary}),
                }],
                model_id: ModelId::new("mock-model"),
                provider_id: ProviderId::new("mock"),
                prompt_version: 1,
                usage: None,
            },
        )
        .await
        .unwrap();
}

fn from_history(item: &ConversationItem) -> bool {
    !matches!(
        item,
        ConversationItem::System { .. } | ConversationItem::FileContext { .. }
    )
}

#[tokio::test]
async fn follow_up_requests_read_only_new_messages_and_share_the_rest() {
    let (mut manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    for index in 0..40 {
        let role = if index % 2 == 0 {
            ChatRole::User
        } else {
            ChatRole::Assistant
        };
        manager
            .add_message(&session, role, format!("message {index}").into(), None)
            .await
            .unwrap();
    }
    let reads = CountedReads::install(&mut manager);
    let reply = start(&manager, &session, "go").await;
    assert_eq!(reads.take(), 40);
    run_script(&manager, &session, &reply, "first").await;
    let first = proceed(&manager, &session).await;
    assert!(reads.take() <= 7);
    run_script(&manager, &session, &first.message_id, "second").await;
    let second = proceed(&manager, &session).await;
    assert!(reads.take() <= 3);

    let (before, after) = (
        &first.provider_request.messages,
        &second.provider_request.messages,
    );
    assert_eq!(after.len(), before.len() + 2);
    assert!(
        before
            .iter()
            .zip(after)
            .filter(|(before, _)| from_history(before))
            .all(|(before, after)| before.shares_item_with(after))
    );
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn an_active_turn_sends_what_is_stored_after_streams_end_in_any_way() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let reply = start(&manager, &session, "go").await;
    run_script(&manager, &session, &reply, "first").await;
    assert_sends_what_is_stored(&manager, &session).await;

    let streaming = proceed(&manager, &session).await.message_id;
    say(&manager, &streaming, "partial").await;
    assert!(manager.publish_streaming_snapshots().await.is_empty());
    assert_sends_what_is_stored(&manager, &session).await;
    say(&manager, &streaming, " and more").await;
    assert!(manager.publish_streaming_snapshots().await.is_empty());
    assert_sends_what_is_stored(&manager, &session).await;
    manager.cancel_streaming_message(&streaming).await.unwrap();
    assert_sends_what_is_stored(&manager, &session).await;

    let failed = proceed(&manager, &session).await.message_id;
    say(&manager, &failed, "failed").await;
    assert_sends_what_is_stored(&manager, &session).await;
    manager.fail_streaming_message(&failed).await.unwrap();
    assert_sends_what_is_stored(&manager, &session).await;

    let aborted = proceed(&manager, &session).await.message_id;
    assert_sends_what_is_stored(&manager, &session).await;
    manager.abort_streaming_message(&aborted).await.unwrap();
    assert_sends_what_is_stored(&manager, &session).await;
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn an_interrupted_stream_is_gone_from_the_request_that_recovers_it() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    manager
        .persistence
        .sessions()
        .claim_turn(&session)
        .await
        .unwrap();
    let reply = start(&manager, &session, "go").await;
    run_script(&manager, &session, &reply, "result").await;
    let interrupted = proceed(&manager, &session).await.message_id;
    say(&manager, &interrupted, "interrupted").await;
    assert!(manager.publish_streaming_snapshots().await.is_empty());
    assert_sends_what_is_stored(&manager, &session).await;
    manager.discard_streaming_state(&session).await;

    let recovered = proceed(&manager, &session).await;
    let sent: Vec<_> = recovered
        .provider_request
        .messages
        .iter()
        .filter(|item| from_history(item))
        .map(|item| item.display_text().into_owned())
        .collect();
    assert_eq!(sent.first().map(String::as_str), Some("go"));
    assert_eq!(sent.last().map(String::as_str), Some("result"));
    assert_eq!(sent.len(), 3);
    assert_sends_what_is_stored(&manager, &session).await;
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn an_active_turn_sends_what_is_stored_after_compactions_and_model_switches() {
    let (mut manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let mut reply = start(&manager, &session, "go").await;
    for step in 0..6 {
        run_script(&manager, &session, &reply, &format!("result {step}")).await;
        assert_sends_what_is_stored(&manager, &session).await;
        if step % 2 == 1 {
            compact(&manager, &session, &format!("summary {step}")).await;
            assert_sends_what_is_stored(&manager, &session).await;
        }
        reply = proceed(&manager, &session).await.message_id;
    }
    manager.abort_streaming_message(&reply).await.unwrap();

    view(&manager, &session, "mock-model", false).await;
    let reads = CountedReads::install(&mut manager);
    let (messages, start, checkpoint) = view(&manager, &session, "mock-model", false).await;
    assert_eq!((messages.len(), start), (2, 2));
    assert!(checkpoint.is_some());
    assert_eq!(reads.take(), 0);
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn an_active_turn_sends_what_another_process_left_in_the_session() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let reply = start(&manager, &session, "first").await;
    run_script(&manager, &session, &reply, "result").await;
    manager
        .add_message(&session, ChatRole::User, "second".into(), None)
        .await
        .unwrap();
    manager
        .add_message(&session, ChatRole::Assistant, "answer".into(), None)
        .await
        .unwrap();
    assert_sends_what_is_stored(&manager, &session).await;

    let other = AgentManager::new(
        manager.cloned_provider_manager(),
        PathBuf::new(),
        open_persistence(&data_dir).await,
        data_dir.clone(),
    );
    assert_eq!(
        other.undo_last_user_message(&session).await.unwrap(),
        Some("second".into())
    );
    assert_sends_what_is_stored(&manager, &session).await;
    for (role, text) in [
        (ChatRole::User, "replacement"),
        (ChatRole::Assistant, "other answer"),
    ] {
        other
            .add_message(&session, role, text.into(), None)
            .await
            .unwrap();
        assert_sends_what_is_stored(&manager, &session).await;
    }
    compact(&other, &session, "other summary").await;
    assert_sends_what_is_stored(&manager, &session).await;
    other.undo_last_user_message(&session).await.unwrap();
    assert_sends_what_is_stored(&manager, &session).await;

    let sent = proceed(&manager, &session).await.provider_request.messages;
    assert!(sent.iter().all(|item| {
        !["second", "answer", "replacement", "other answer"].contains(&&*item.display_text())
    }));
    cleanup_dir(data_dir).await;
}

#[tokio::test]
async fn only_an_active_turn_keeps_messages_in_memory() {
    let (manager, data_dir) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let reply = start(&manager, &session, "go").await;
    run_script(&manager, &session, &reply, "result").await;
    let kept = |tip: &MessageId| manager.turn_history(&session).through(tip).map(<[_]>::len);
    let tip = manager.get_tip(&session).await.unwrap().unwrap();
    view(&manager, &session, "mock-model", false).await;
    assert_eq!(kept(&tip), Some(3));

    manager.release_turn_history(&session);
    assert_eq!(kept(&tip), None);
    assert_sends_what_is_stored(&manager, &session).await;
    assert_eq!(kept(&tip), Some(3));

    manager.clear_active_turn(&session);
    assert_eq!(kept(&tip), None);
    view(&manager, &session, "mock-model", false).await;
    assert_eq!(kept(&tip), None);
    cleanup_dir(data_dir).await;
}
