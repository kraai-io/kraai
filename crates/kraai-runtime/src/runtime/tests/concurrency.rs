use std::collections::HashSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use color_eyre::eyre::Result;
use futures::{StreamExt, poll};
use kraai_persistence::{MessageStore, SqliteMessageStore};
use kraai_test_support::hang_guard;
use kraai_types::{Message, MessageId, ScriptCall};
use tokio_util::sync::CancellationToken;

use super::harness::{RuntimeTestHarness, ScriptedChunk, create_session_with_profile};
use crate::{Event, SessionActivity};

#[tokio::test]
async fn idle_mailboxes_retire_after_queued_commands_and_preserve_live_barriers() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let id = create_session_with_profile(&harness.handle, "test-profile").await;
    let runtime = &harness.runtime;
    let barrier = runtime.sessions.barrier(&id);
    let weak = Arc::downgrade(&barrier);
    let (first, second) = tokio::join!(
        runtime.with_session_actor(&id, |actor| Box::pin(async { actor.test_mailbox() })),
        runtime.with_session_actor(&id, |actor| Box::pin(async { actor.test_mailbox() })),
    );
    assert!(first.same_channel(&second));
    hang_guard(first.closed()).await.unwrap();
    assert!(Arc::ptr_eq(&barrier, &runtime.sessions.barrier(&id)));
    drop(barrier);
    assert!(weak.upgrade().is_none());

    let next = runtime
        .with_session_actor(&id, |actor| Box::pin(async { actor.test_mailbox() }))
        .await;
    assert!(!first.same_channel(&next));
    hang_guard(next.closed()).await.unwrap();
    assert!(weak.upgrade().is_none());
    harness.handle.get_session_snapshot(id).await.unwrap();
    harness.shutdown().await;
}

struct HandoffProvider {
    requests: tokio::sync::mpsc::UnboundedSender<kraai_provider_core::ProviderRequest>,
    first_request: AtomicBool,
    hold_after_call: Option<Arc<tokio::sync::Notify>>,
    text_before_call: Option<&'static str>,
}

#[async_trait::async_trait]
impl kraai_provider_core::Provider for HandoffProvider {
    fn get_provider_id(&self) -> kraai_types::ProviderId {
        kraai_types::ProviderId::new("mock")
    }

    fn provider_type(&self) -> &'static str {
        "mock"
    }

    async fn list_models(&self) -> Vec<kraai_provider_core::Model> {
        vec![super::harness::mock_model()]
    }

    async fn register_model(&mut self, _model: kraai_provider_core::ModelConfig) -> Result<()> {
        Ok(())
    }

    async fn generate_reply_stream(
        &self,
        _model_id: &kraai_types::ModelId,
        request: kraai_provider_core::ProviderRequest,
        _context: &kraai_provider_core::ProviderRequestContext,
    ) -> Result<futures::stream::BoxStream<'static, Result<kraai_provider_core::ProviderStreamEvent>>>
    {
        self.requests.send(request)?;
        if self.first_request.swap(false, Ordering::SeqCst) {
            let mut events = Vec::new();
            if let Some(text) = self.text_before_call {
                events.push(Ok(kraai_provider_core::ProviderStreamEvent::TextDelta {
                    item_id: "partial-text".into(),
                    phase: kraai_types::AssistantPhase::Commentary,
                    delta: text.into(),
                }));
            }
            events.push(Ok(kraai_provider_core::ProviderStreamEvent::ScriptCall(
                ScriptCall {
                    call_id: kraai_types::ToolCallId::new("handoff-call"),
                    name: String::from("kraai_nushell"),
                    input: String::from(
                        "# timeout=30sec permissions=workspace-write\n'changed' | save result.txt",
                    ),
                    arguments_error: None,
                    rewrite: None,
                },
            )));
            let events = futures::stream::iter(events);
            match self.hold_after_call.clone() {
                Some(call_taken) => Ok(Box::pin(events.chain(futures::stream::once(async move {
                    call_taken.notify_one();
                    futures::future::pending().await
                })))),
                None => Ok(Box::pin(events)),
            }
        } else {
            Ok(Box::pin(futures::stream::pending()))
        }
    }
}

#[tokio::test]
async fn cancelling_while_a_call_drains_keeps_the_text_and_drops_the_unrun_call() {
    let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
    let call_taken = Arc::new(tokio::sync::Notify::new());
    let mut providers = kraai_provider_core::ProviderManager::new();
    providers.register_provider(
        kraai_types::ProviderId::new("mock"),
        Box::new(HandoffProvider {
            requests,
            first_request: AtomicBool::new(true),
            hold_after_call: Some(call_taken.clone()),
            text_before_call: Some("I am partway through."),
        }),
    );
    let harness = RuntimeTestHarness::new_with_message_store(providers, None).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    harness
        .handle
        .send_message(
            session_id.clone(),
            "change it".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    hang_guard(received.recv())
        .await
        .unwrap()
        .expect("first provider request");
    harness
        .events
        .wait_for("text before the call", |events| {
            events.iter().any(|event| {
                matches!(event, Event::ItemStarted { session_id: id, item: kraai_types::AssistantItem::Text { .. }, .. } if id == &session_id)
            })
        })
        .await;
    hang_guard(call_taken.notified()).await.unwrap();
    assert!(
        harness
            .handle
            .cancel_stream(session_id.clone())
            .await
            .unwrap()
    );
    assert!(
        !harness
            .handle
            .cancel_stream(session_id.clone())
            .await
            .unwrap()
    );
    assert!(
        harness
            .runtime
            .execution_store
            .list_all()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        received.try_recv().is_err(),
        "cancellation started an automatic continuation"
    );
    harness
        .handle
        .send_message(
            session_id,
            "skip that, do something else".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    let request = hang_guard(received.recv())
        .await
        .unwrap()
        .expect("provider request after cancellation");
    harness.shutdown().await;
    assert!(!request.messages.iter().any(|item| {
        matches!(&**item, kraai_types::ConversationItem::Assistant { items }
            if items.iter().any(|item| matches!(item, kraai_types::AssistantItem::ScriptCall(_))))
            || matches!(&**item, kraai_types::ConversationItem::ScriptResult { .. })
    }));
    assert!(request.messages.iter().any(|item| {
        matches!(&**item, kraai_types::ConversationItem::Assistant { items }
            if items.iter().any(|item| matches!(item, kraai_types::AssistantItem::Text { phase, text }
                if *phase == kraai_types::AssistantPhase::Commentary && text == "I am partway through.")))
    }));
}

#[tokio::test]
async fn held_preparation_queues_without_blocking_another_session() {
    let harness = RuntimeTestHarness::new(vec![
        vec![ScriptedChunk::plain("other session complete")],
        vec![ScriptedChunk::plain("queued message complete")],
    ])
    .await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let other_session = create_session_with_profile(&harness.handle, "test-profile").await;
    super::harness::hold_preparation(&harness.runtime, &session_id).await;
    assert!(matches!(
        harness
            .handle
            .send_message(
                session_id.clone(),
                "queued".into(),
                "mock-model".into(),
                "mock".into(),
                Default::default(),
            )
            .await
            .unwrap(),
        crate::SubmitMessageOutcome::Queued { position: 1 }
    ));
    assert!(matches!(
        hang_guard(harness.handle.send_message(
            other_session,
            "independent".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        ),)
        .await
        .unwrap()
        .unwrap(),
        crate::SubmitMessageOutcome::Started { .. }
    ));
    super::harness::release_preparation(&harness.runtime, &session_id).await;
    harness
        .runtime
        .with_session_actor(&session_id, |actor| {
            Box::pin(async move { actor.drain().await })
        })
        .await;
    harness
        .events
        .wait_for("deferred message started", |events| {
            events.iter().any(|event| {
                matches!(event, Event::StreamStart { session_id: id, .. } if id == &session_id)
            })
        })
        .await;
    assert!(
        super::harness::take_queue(&harness.runtime, &session_id)
            .await
            .is_empty()
    );
    harness.shutdown().await;
}

fn idle_provider() -> kraai_provider_core::ProviderManager {
    let (requests, _received) = tokio::sync::mpsc::unbounded_channel();
    let mut providers = kraai_provider_core::ProviderManager::new();
    providers.register_provider(
        kraai_types::ProviderId::new("mock"),
        Box::new(HandoffProvider {
            requests,
            first_request: AtomicBool::new(false),
            hold_after_call: None,
            text_before_call: None,
        }),
    );
    providers
}

#[tokio::test]
async fn session_stays_running_between_streams_until_turn_finishes() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let idle_session = create_session_with_profile(&harness.handle, "test-profile").await;
    let request = harness
        .runtime
        .agent_manager
        .prepare_start_stream(
            &session_id,
            "hello".into(),
            kraai_types::ModelId::new("mock-model"),
            kraai_types::ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();

    for is_streaming in [true, false] {
        let sessions = harness.handle.list_sessions().await.unwrap();
        let session = sessions
            .iter()
            .find(|session| session.id == session_id)
            .unwrap();
        assert!(session.is_running);
        assert_eq!(session.is_streaming, is_streaming);
        assert!(!sessions.iter().any(|session| session.id == idle_session));
        let snapshot = harness
            .handle
            .get_session_snapshot(session_id.clone())
            .await
            .unwrap();
        assert!(snapshot.session.is_running);
        assert_eq!(snapshot.session.is_streaming, is_streaming);
        if is_streaming {
            harness
                .runtime
                .agent_manager
                .complete_message(&request.message_id)
                .await
                .unwrap();
        }
    }

    harness.runtime.agent_manager.clear_active_turn(&session_id);
    let sessions = harness.handle.list_sessions().await.unwrap();
    assert!(sessions.iter().all(|session| !session.is_running));
    let snapshot = harness
        .handle
        .get_session_snapshot(session_id.clone())
        .await
        .unwrap();
    assert!(!snapshot.session.is_running);
    harness.shutdown().await;
}

#[tokio::test]
async fn stream_start_events_precede_a_snapshot_taken_right_after_the_stream_starts() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let mut request = harness
        .runtime
        .agent_manager
        .prepare_start_stream(
            &session_id,
            "hello".into(),
            kraai_types::ModelId::new("mock-model"),
            kraai_types::ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    request.context_notifications = vec!["missing file automatically closed".into()];
    request.providers = idle_provider();
    let message_id = request.message_id.to_string();
    let mut events = harness.runtime.event_tx.subscribe();
    let (snapshot,) = harness
        .runtime
        .with_session_actor(&session_id, move |actor| {
            Box::pin(async move {
                actor.start_test_stream(request);
                (actor.request_snapshot().await,)
            })
        })
        .await;

    let timing = events.try_recv().unwrap();
    let Event::TurnTimingChanged { timer, .. } = timing.event else {
        panic!("expected runtime turn timing");
    };
    let start = events.try_recv().unwrap();
    assert!(
        matches!(start.event, Event::StreamStart { message_id: actual, .. } if actual == message_id)
    );
    let context = events.try_recv().unwrap();
    assert!(
        matches!(context.event, Event::ContextStateChanged { notifications, .. } if notifications.len() == 1)
    );
    let snapshot = hang_guard(snapshot).await.unwrap().unwrap().unwrap();
    assert!(snapshot.event_sequence >= start.sequence);
    assert_eq!(snapshot.activity, SessionActivity::Streaming);
    assert_eq!(snapshot.turn_timer, timer);
    assert!(timer.elapsed(std::time::Instant::now()).is_some());
    harness.shutdown().await;
}

#[tokio::test]
async fn cancellation_finishes_after_a_snapshot_and_stays_active_until_finalized() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let runtime = harness.runtime.clone();
    let (generation, cancellation) = runtime
        .with_session_actor(&session_id, |actor| {
            Box::pin(async move { actor.begin_test_script() })
        })
        .await;

    let handle = harness.handle.clone();
    let cancel_session = session_id.clone();
    let cancel = tokio::spawn(async move { handle.cancel_stream(cancel_session).await });
    hang_guard(cancellation.cancelled()).await.unwrap();
    let snapshot = harness
        .handle
        .get_session_snapshot(session_id.clone())
        .await
        .unwrap();
    assert_eq!(snapshot.activity, SessionActivity::ExecutingScript);
    assert!(!cancel.is_finished());

    runtime.sessions.send(
        &runtime,
        &session_id,
        crate::runtime::session::SessionMessage::ScriptEnded {
            generation,
            result: Err(color_eyre::eyre::eyre!("script cancelled")),
        },
    );
    assert!(hang_guard(cancel).await.unwrap().unwrap().unwrap());
    let snapshot = harness
        .handle
        .get_session_snapshot(session_id.clone())
        .await
        .unwrap();
    assert_eq!(snapshot.activity, SessionActivity::Idle);
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_waits_for_synchronous_stream_poll_to_return() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let entered = CancellationToken::new();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let task_entered = entered.clone();
    let task_runtime = harness.runtime.clone();
    let task_session = session_id.clone();
    let task = harness.runtime.stream_tasks.spawn(&session_id, async move {
        let mut stream = futures::stream::poll_fn(move |_| {
            task_entered.cancel();
            let _released = release_rx.recv_timeout(kraai_test_support::HANG_TIMEOUT);
            task_runtime.send_event(Event::HistoryUpdated {
                session_id: task_session.clone(),
            });
            std::task::Poll::Ready(Some(()))
        });
        let _ = StreamExt::next(&mut stream).await;
    });
    hang_guard(entered.cancelled()).await.unwrap();
    let runtime = harness.runtime.clone();
    let shutdown = runtime.stop_active_work();
    tokio::pin!(shutdown);
    let shutdown_pending = poll!(&mut shutdown).is_pending();
    let stream_finished_early = task.is_finished();

    release_tx.send(()).expect("stream poll is blocked");
    if shutdown_pending {
        hang_guard(shutdown).await.unwrap();
    }
    let _task_result = hang_guard(task).await.unwrap();
    assert!(shutdown_pending);
    assert!(!stream_finished_early);
    assert!(harness.runtime.stream_tasks.is_empty());
    harness.shutdown().await;
}

#[tokio::test]
async fn shutdown_cancels_a_running_script_and_waits_for_its_finalization() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let runtime = harness.runtime.clone();
    let (generation, cancellation, mailbox) = runtime
        .with_session_actor(&session_id, |actor| {
            Box::pin(async move {
                let (generation, cancellation) = actor.begin_test_script();
                (generation, cancellation, actor.test_mailbox())
            })
        })
        .await;
    let mut events = harness.runtime.event_tx.subscribe();
    let shutdown = runtime.stop_active_work();
    tokio::pin!(shutdown);
    assert!(poll!(&mut shutdown).is_pending());
    hang_guard(cancellation.cancelled()).await.unwrap();
    assert!(poll!(&mut shutdown).is_pending());

    let _ = mailbox.send(crate::runtime::session::SessionMessage::ScriptEnded {
        generation,
        result: Err(color_eyre::eyre::eyre!("script cancelled")),
    });
    hang_guard(shutdown).await.unwrap();
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
            event.event,
            Event::ContinuationFailed { session_id: actual, .. } if actual == session_id
        ))
    );
    harness.shutdown().await;
}

#[tokio::test]
async fn session_commands_after_shutdown_cannot_start_a_new_stream() {
    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let agent = &harness.runtime.agent_manager;
    let request = agent
        .prepare_start_stream(
            &session_id,
            "hello".into(),
            kraai_types::ModelId::new("mock-model"),
            kraai_types::ProviderId::new("mock"),
            Default::default(),
        )
        .await
        .unwrap();
    agent.complete_message(&request.message_id).await.unwrap();
    harness.runtime.stop_active_work().await;
    let event_sequence = harness.runtime.event_tx.latest_sequence();
    assert!(
        harness
            .handle
            .send_message(
                session_id.clone(),
                "again".into(),
                "mock-model".into(),
                "mock".into(),
                Default::default(),
            )
            .await
            .is_err()
    );
    let (response, outcome) = tokio::sync::oneshot::channel();
    harness.runtime.sessions.send(
        &harness.runtime,
        &session_id,
        crate::runtime::session::SessionMessage::Send {
            message: "again".into(),
            selection: kraai_types::ModelSelection {
                provider_id: kraai_types::ProviderId::new("mock"),
                model_id: kraai_types::ModelId::new("mock-model"),
                options: Default::default(),
            },
            queue: true,
            cancel: tokio_util::sync::CancellationToken::new(),
            response,
        },
    );
    assert!(outcome.await.unwrap().is_err());
    assert_eq!(harness.runtime.event_tx.latest_sequence(), event_sequence);
    harness.shutdown().await;
}

#[tokio::test]
async fn slow_snapshot_history_does_not_block_commands_or_state_events() {
    let data_dir =
        std::env::temp_dir().join(format!("kraai-slow-history-{}", ulid::Ulid::generate()));
    tokio::fs::create_dir_all(&data_dir).await.unwrap();
    let store = Arc::new(PausedMessageStore::new(&data_dir));
    let harness = RuntimeTestHarness::new_with_message_store(
        kraai_provider_core::ProviderManager::new(),
        Some(store.clone()),
    )
    .await;
    let session_id = create_session_with_profile(&harness.handle, "test-profile").await;
    let message_id = MessageId::new(ulid::Ulid::generate());
    harness
        .runtime
        .agent_manager
        .add_script_result_to_history(
            &session_id,
            message_id.clone(),
            "test-profile".into(),
            kraai_types::ToolCallId::new("test-call"),
            kraai_types::MessageContent::from("old history").into(),
            kraai_execution_types::ScriptExecutionOutcome {
                status: kraai_execution_types::ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
        )
        .await
        .unwrap();
    store.pause.store(true, Ordering::SeqCst);
    let snapshot_task = tokio::spawn({
        let handle = harness.handle.clone();
        let session_id = session_id.clone();
        async move { handle.get_session_snapshot(session_id).await }
    });
    hang_guard(store.entered.notified()).await.unwrap();
    hang_guard(harness.handle.list_provider_definitions())
        .await
        .unwrap()
        .unwrap();
    let guard = {
        let barrier = harness.runtime.sessions.barrier(&session_id);
        hang_guard(barrier.read_owned()).await.unwrap()
    };
    harness
        .runtime
        .send_event(Event::HistoryUpdated { session_id });
    let later_sequence = harness.runtime.event_tx.latest_sequence();
    drop(guard);
    store.release.notify_one();
    let snapshot = hang_guard(snapshot_task).await.unwrap().unwrap().unwrap();
    assert!(snapshot.event_sequence < later_sequence);
    assert_eq!(
        snapshot
            .history
            .get(&message_id)
            .expect("captured history")
            .content,
        kraai_types::ConversationItem::ScriptResult {
            outcome: kraai_execution_types::ScriptExecutionOutcome {
                status: kraai_execution_types::ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
            call_id: kraai_types::ToolCallId::new("test-call"),
            output: "old history".into(),
            abridged: None,
        }
    );
    harness.shutdown().await;
    tokio::fs::remove_dir_all(data_dir).await.unwrap();
}

#[tokio::test]
async fn foreign_update_during_snapshot_is_not_covered_by_stale_history() {
    let owner = RuntimeTestHarness::new(vec![vec![ScriptedChunk::plain("reply")]]).await;
    let session = create_session_with_profile(&owner.handle, "test-profile").await;
    let store = Arc::new(PausedMessageStore::new(&owner.data_dir));
    let observer = RuntimeTestHarness::new_in_directory(
        kraai_provider_core::ProviderManager::new(),
        Some(store.clone()),
        Some(owner.data_dir.clone()),
    )
    .await;
    assert!(observer.handle.load_session(session.clone()).await.unwrap());
    let mut updates = observer.handle.subscribe_session(&session);
    store.pause_capture.store(true, Ordering::SeqCst);
    let snapshot = tokio::spawn({
        let handle = observer.handle.clone();
        let session = session.clone();
        async move { handle.get_session_snapshot(session).await }
    });
    hang_guard(store.entered.notified()).await.unwrap();
    owner
        .handle
        .send_message(
            session.clone(),
            "prompt".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    owner.events.wait_for("owner completion", |events| events.iter().any(|event| matches!(event, Event::TurnCompleted { session_id } if session_id == &session))).await;
    let update = hang_guard(async {
        loop {
            let update = updates.recv().await.unwrap();
            if matches!(update.event, Event::HistoryUpdated { .. }) {
                break update;
            }
        }
    })
    .await
    .unwrap();
    store.release.notify_one();
    let stale = hang_guard(snapshot).await.unwrap().unwrap().unwrap();
    assert!(stale.history.is_empty());
    assert!(stale.event_sequence < update.sequence);
    let current = observer.handle.get_session_snapshot(session).await.unwrap();
    assert!(
        current
            .history
            .values()
            .any(|message| message.display_text() == "reply")
    );
    observer.shutdown().await;
    owner.shutdown().await;
}

struct PausedMessageStore {
    pause_capture: AtomicBool,
    inner: SqliteMessageStore,
    pause: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl PausedMessageStore {
    fn new(root: &std::path::Path) -> Self {
        Self {
            inner: SqliteMessageStore::new(root),
            pause: AtomicBool::new(false),
            pause_capture: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }
}

#[async_trait::async_trait]
impl MessageStore for PausedMessageStore {
    async fn read_conversation(
        &self,
        session: &kraai_types::SessionId,
        limit: usize,
    ) -> Result<Option<kraai_persistence::ConversationSnapshot>> {
        if !self.pause_capture.swap(false, Ordering::SeqCst) {
            return Ok(None);
        }
        let snapshot = self.inner.read_conversation(session, limit).await?;
        self.entered.notify_one();
        self.release.notified().await;
        Ok(snapshot)
    }

    fn sqlite_database(&self) -> Option<kraai_persistence::SqliteDatabase> {
        self.inner.sqlite_database()
    }
    async fn get(&self, id: &MessageId) -> Result<Option<Message>> {
        if self.pause.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.get(id).await
    }
    async fn save(&self, message: &Message) -> Result<()> {
        self.inner.save(message).await
    }
    async fn append_stream_deltas(
        &self,
        message_id: &MessageId,
        first_sequence: u64,
        deltas: &[kraai_persistence::StreamDelta],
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

#[tokio::test]
async fn abandoning_a_snapshot_releases_the_actor_even_while_the_barrier_is_held() {
    use crate::runtime::session::SessionMessage;
    use tokio::sync::oneshot;

    let harness = RuntimeTestHarness::new(Vec::new()).await;
    let id = create_session_with_profile(&harness.handle, "test-profile").await;
    let barrier = harness.runtime.sessions.barrier(&id);
    let guard = barrier.read().await;
    let (reply, request) = oneshot::channel();
    let (next, mut pending) = oneshot::channel();
    harness
        .runtime
        .with_session_actor(&id, move |actor| {
            Box::pin(async move {
                let mailbox = actor.test_mailbox();
                mailbox
                    .send(SessionMessage::Snapshot {
                        connection: None,
                        response: reply,
                    })
                    .unwrap();
                mailbox
                    .send(SessionMessage::PendingScript {
                        connection: None,
                        response: next,
                    })
                    .unwrap();
            })
        })
        .await;
    assert!(poll!(&mut pending).is_pending());
    drop(request);
    assert!(
        hang_guard(pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_none()
    );
    drop(guard);
    harness.shutdown().await;
}
