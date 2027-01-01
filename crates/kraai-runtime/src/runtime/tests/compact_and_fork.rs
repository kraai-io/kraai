use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use color_eyre::eyre::Result;
use futures::stream::{self, BoxStream};
use kraai_provider_core::{
    Model, ModelConfig, Provider, ProviderManager, ProviderRequest, ProviderRequestContext,
    ProviderStreamEvent,
};
use kraai_test_support::hang_guard;
use kraai_types::{
    AssistantItem, AssistantPhase, ConversationItem, ModelId, ProviderId, SessionId, TokenUsage,
};
use tokio::sync::Semaphore;

use super::harness::{RuntimeTestHarness, ScriptedChunk, create_session_with_profile};
use crate::{ContextCompactionState, Event, RuntimeErrorKind, SubmitMessageOutcome};

const PROMPT_TOKENS: usize = 20_000;

struct Sent {
    cache_key: Option<String>,
    texts: Vec<String>,
    messages: Vec<ConversationItem>,
}

struct RecordingProvider {
    sent: Arc<Mutex<Vec<Sent>>>,
    summaries: Arc<Semaphore>,
}

#[async_trait]
impl Provider for RecordingProvider {
    fn get_provider_id(&self) -> ProviderId {
        ProviderId::new("mock")
    }

    fn provider_type(&self) -> &'static str {
        "mock"
    }

    async fn list_models(&self) -> Vec<Model> {
        vec![Model {
            options: Default::default(),
            supports_images: true,
            id: ModelId::new("mock-model"),
            name: String::from("Mock model"),
            max_context: Some(100_000),
            price: None,
            max_output: None,
        }]
    }

    async fn register_model(&mut self, _model: ModelConfig) -> Result<()> {
        Ok(())
    }

    async fn generate_reply_stream(
        &self,
        _model_id: &ModelId,
        request: ProviderRequest,
        context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        let texts: Vec<String> = request
            .messages
            .iter()
            .filter_map(|item| match &**item {
                ConversationItem::User { content } => Some(content.display_text().into_owned()),
                ConversationItem::Assistant { items } => match &items[..] {
                    [AssistantItem::Text { text, .. }] => Some(text.clone()),
                    items => panic!("unexpected assistant items: {items:?}"),
                },
                ConversationItem::FileContext { .. }
                | ConversationItem::Compaction { .. }
                | ConversationItem::System { .. }
                | ConversationItem::ScriptResult { .. } => None,
            })
            .collect();
        let messages = request
            .messages
            .iter()
            .map(|item| ConversationItem::clone(item))
            .collect();
        let summary = texts
            .last()
            .is_some_and(|text| text.contains("Summarize this conversation"));
        let number = {
            let mut sent = self.sent.lock().unwrap();
            sent.push(Sent {
                cache_key: context.prompt_cache_key().map(ToOwned::to_owned),
                texts,
                messages,
            });
            sent.len()
        };
        if summary {
            self.summaries.acquire().await?.forget();
        }
        Ok(Box::pin(stream::iter([
            Ok(ProviderStreamEvent::Usage(TokenUsage {
                input_tokens: PROMPT_TOKENS,
                ..Default::default()
            })),
            Ok(ProviderStreamEvent::TextDelta {
                item_id: String::from("answer"),
                phase: AssistantPhase::FinalAnswer,
                delta: if summary {
                    String::from("the summary")
                } else {
                    format!("reply {number}")
                },
            }),
        ])))
    }
}

struct Chat {
    harness: RuntimeTestHarness,
    session: SessionId,
    sent: Arc<Mutex<Vec<Sent>>>,
    summaries: Arc<Semaphore>,
}

impl Chat {
    async fn new(prompts: &[&str]) -> Self {
        let (sent, summaries) = (Arc::default(), Arc::new(Semaphore::new(0)));
        let mut providers = ProviderManager::new();
        providers.register_provider(
            ProviderId::new("mock"),
            Box::new(RecordingProvider {
                sent: Arc::clone(&sent),
                summaries: Arc::clone(&summaries),
            }),
        );
        let harness = RuntimeTestHarness::new_with_parts(providers).await;
        let session = create_session_with_profile(&harness.handle, "test-profile").await;
        let chat = Self {
            harness,
            session,
            sent,
            summaries,
        };
        for prompt in prompts {
            chat.prompt(&chat.session, prompt).await;
        }
        chat
    }

    async fn send(&self, session: &SessionId, prompt: &str) -> SubmitMessageOutcome {
        self.harness
            .handle
            .send_message(
                session.clone(),
                prompt.into(),
                "mock-model".into(),
                "mock".into(),
                Default::default(),
            )
            .await
            .unwrap()
    }

    async fn prompt(&self, session: &SessionId, prompt: &str) {
        let before = self.completed_turns(session);
        self.send(session, prompt).await;
        self.wait_for_turns(session, before + 1).await;
    }

    fn completed_turns(&self, session: &SessionId) -> usize {
        completed_turns(&self.harness.events.snapshot(), session)
    }

    async fn wait_for_turns(&self, session: &SessionId, count: usize) {
        self.harness
            .events
            .wait_for("completed turn", |events| {
                completed_turns(events, session) >= count
            })
            .await;
        hang_guard(async {
            while self
                .harness
                .handle
                .get_session_snapshot(session.clone())
                .await
                .unwrap()
                .session
                .is_running
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    async fn compact(&self) -> crate::RuntimeResult<bool> {
        hang_guard(self.harness.handle.compact_session(
            self.session.clone(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        ))
        .await
        .unwrap()
    }

    async fn wait_for_running_compaction(&self) {
        self.harness
            .events
            .wait_for("running compaction", |events| {
                states(events).contains(&ContextCompactionState::Running)
            })
            .await;
    }

    fn last_texts(&self) -> Vec<String> {
        self.sent.lock().unwrap().last().unwrap().texts.clone()
    }

    async fn used(&self, session: &SessionId) -> usize {
        let snapshot = self
            .harness
            .handle
            .get_session_snapshot(session.clone())
            .await
            .unwrap();
        let usage = self
            .harness
            .handle
            .get_session_context_usage(session.clone())
            .await
            .unwrap();
        assert_eq!(snapshot.context_usage, usage);
        usage.unwrap().used_context_tokens()
    }
}

fn completed_turns(events: &[Event], session: &SessionId) -> usize {
    events
        .iter()
        .filter(
            |event| matches!(event, Event::TurnCompleted { session_id } if session_id == session),
        )
        .count()
}

fn states(events: &[Event]) -> Vec<ContextCompactionState> {
    events
        .iter()
        .filter_map(|event| {
            if let Event::ContextCompactionChanged { state, .. } = event {
                Some(state.clone())
            } else {
                None
            }
        })
        .collect()
}

#[tokio::test]
async fn compacting_replaces_all_but_the_last_reply_and_updates_the_context_size() {
    let chat = Chat::new(&["first", "second"]).await;
    assert_eq!(chat.used(&chat.session).await, PROMPT_TOKENS);
    chat.summaries.add_permits(1);

    assert!(chat.compact().await.unwrap());

    let events = chat.harness.events.snapshot();
    let states = states(&events);
    let [
        ContextCompactionState::Running,
        ContextCompactionState::Completed,
    ] = states[..]
    else {
        panic!("unexpected compaction states: {states:?}");
    };
    assert!(chat.used(&chat.session).await < PROMPT_TOKENS);
    let snapshot = chat
        .harness
        .handle
        .get_session_snapshot(chat.session.clone())
        .await
        .unwrap();
    assert!(!snapshot.session.is_running);
    assert_eq!(snapshot.history.len(), 4);

    assert!(!chat.compact().await.unwrap());

    chat.prompt(&chat.session, "third").await;
    let texts = chat.last_texts();
    let summary = texts.iter().position(|text| text.contains("the summary"));
    let reply = texts.iter().position(|text| text == "reply 2");
    assert!(summary.is_some() && summary < reply, "{texts:?}");
    assert!(!texts.iter().any(|text| text == "reply 1"), "{texts:?}");
    assert_eq!(texts.last().map(String::as_str), Some("third"));
    assert_eq!(chat.used(&chat.session).await, PROMPT_TOKENS);
    chat.harness.shutdown().await;
}

#[tokio::test]
async fn a_chat_without_earlier_replies_has_nothing_to_compact() {
    for prompts in [&[][..], &["only"]] {
        let chat = Chat::new(prompts).await;
        assert!(!chat.compact().await.unwrap());
        assert!(states(&chat.harness.events.snapshot()).is_empty());
        assert_eq!(chat.sent.lock().unwrap().len(), prompts.len());
        chat.harness.shutdown().await;
    }
}

#[tokio::test]
async fn a_message_sent_during_compaction_runs_after_it() {
    let chat = Chat::new(&["first", "second"]).await;
    let turns = chat.completed_turns(&chat.session);
    let (compacted, ()) = tokio::join!(chat.compact(), async {
        chat.wait_for_running_compaction().await;
        let again = chat.compact().await.unwrap_err();
        assert_eq!(again.kind, RuntimeErrorKind::Conflict);
        assert_eq!(
            chat.send(&chat.session, "third").await,
            SubmitMessageOutcome::Queued { position: 1 }
        );
        chat.summaries.add_permits(1);
    });
    assert!(compacted.unwrap());
    chat.wait_for_turns(&chat.session, turns + 1).await;
    let texts = chat.last_texts();
    assert!(texts.iter().any(|text| text.contains("the summary")));
    assert_eq!(texts.last().map(String::as_str), Some("third"));
    chat.harness.shutdown().await;
}

#[tokio::test]
async fn cancelling_a_compaction_keeps_the_conversation() {
    let chat = Chat::new(&["first", "second"]).await;
    let (compacted, ()) = tokio::join!(chat.compact(), async {
        chat.wait_for_running_compaction().await;
        let cancelled = chat.harness.handle.cancel_stream(chat.session.clone());
        assert!(hang_guard(cancelled).await.unwrap().unwrap());
    });
    assert_eq!(compacted.unwrap_err().kind, RuntimeErrorKind::Conflict);
    assert_eq!(
        states(&chat.harness.events.snapshot()),
        [
            ContextCompactionState::Running,
            ContextCompactionState::Cancelled
        ]
    );
    assert_eq!(chat.used(&chat.session).await, PROMPT_TOKENS);

    chat.prompt(&chat.session, "third").await;
    let texts = chat.last_texts();
    assert!(texts.iter().any(|text| text == "reply 1"), "{texts:?}");
    chat.harness.shutdown().await;
}

#[tokio::test]
async fn deleting_a_session_stops_its_compaction() {
    let chat = Chat::new(&["first", "second"]).await;
    let (compacted, ()) = tokio::join!(chat.compact(), async {
        chat.wait_for_running_compaction().await;
        let handle = &chat.harness.handle;
        let (cancelled, deleted) = hang_guard(async {
            tokio::join!(
                handle.cancel_stream(chat.session.clone()),
                handle.delete_session(chat.session.clone()),
            )
        })
        .await
        .unwrap();
        assert!(cancelled.unwrap());
        deleted.unwrap();
    });
    assert_eq!(compacted.unwrap_err().kind, RuntimeErrorKind::Conflict);
    assert!(
        chat.harness
            .handle
            .list_sessions()
            .await
            .unwrap()
            .is_empty()
    );
    chat.harness.shutdown().await;
}

#[tokio::test]
async fn a_session_that_could_not_be_deleted_no_longer_holds_its_turn() {
    let chat = Chat::new(&["first", "second"]).await;
    let connection =
        rusqlite::Connection::open(chat.harness.data_dir.join("kraai.sqlite3")).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_delete BEFORE DELETE ON sessions
             BEGIN SELECT RAISE(FAIL, 'injected persistence failure'); END;",
        )
        .unwrap();
    let handle = &chat.harness.handle;
    let (compacted, ()) = tokio::join!(chat.compact(), async {
        chat.wait_for_running_compaction().await;
        let deleted = hang_guard(handle.delete_session(chat.session.clone()))
            .await
            .unwrap();
        deleted.unwrap_err();
    });
    compacted.unwrap_err();
    connection
        .execute_batch("DROP TRIGGER fail_delete")
        .unwrap();

    let state = handle
        .get_workspace_state(chat.session.clone())
        .await
        .unwrap()
        .unwrap();
    handle
        .fork_session(chat.session.clone(), state.workspace_dir)
        .await
        .unwrap();
    chat.harness.shutdown().await;
}

#[tokio::test]
async fn a_fork_repeats_the_request_of_its_source_and_compacts_alone() {
    let chat = Chat::new(&["first", "second"]).await;
    let handle = &chat.harness.handle;
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().canonicalize().unwrap();
    let source = handle
        .get_workspace_state(chat.session.clone())
        .await
        .unwrap()
        .unwrap();
    let fork = handle
        .fork_session(chat.session.clone(), source.workspace_dir)
        .await
        .unwrap();
    assert_eq!(chat.used(&fork).await, PROMPT_TOKENS);

    chat.prompt(&chat.session, "same").await;
    chat.prompt(&fork, "same").await;
    {
        let sent = chat.sent.lock().unwrap();
        let [.., original, forked] = &sent[..] else {
            panic!("expected two requests");
        };
        assert_eq!(original.messages, forked.messages);
        assert_eq!(original.cache_key, forked.cache_key);
        drop(sent);
    }

    chat.summaries.add_permits(1);
    assert!(chat.compact().await.unwrap());
    chat.prompt(&fork, "after").await;
    let texts = chat.last_texts();
    assert!(texts.iter().any(|text| text == "reply 1"), "{texts:?}");
    assert!(!texts.iter().any(|text| text.contains("the summary")));

    let moved = handle
        .fork_session(fork, workspace.to_string_lossy().into_owned())
        .await
        .unwrap();
    let state = handle.get_workspace_state(moved).await.unwrap().unwrap();
    assert_eq!(std::path::PathBuf::from(state.workspace_dir), workspace);
    chat.harness.shutdown().await;
}

#[tokio::test]
async fn saved_script_output_stays_readable_until_the_last_fork_is_deleted() {
    let harness = RuntimeTestHarness::new(vec![vec![ScriptedChunk::native_call(
        "call-1",
        "# timeout=30sec permissions=workspace-write\n'changed' | save result.txt",
    )]])
    .await;
    let source = create_session_with_profile(&harness.handle, "test-profile").await;
    let output_dir = harness.runtime.config.script_output_dir(&source);
    let saved = output_dir.join("output.stdout");
    tokio::fs::create_dir_all(&output_dir).await.unwrap();
    tokio::fs::write(&saved, "saved").await.unwrap();
    let workspace = harness
        .handle
        .get_workspace_state(source.clone())
        .await
        .unwrap()
        .unwrap()
        .workspace_dir;
    let fork = harness
        .handle
        .fork_session(source.clone(), workspace)
        .await
        .unwrap();

    harness.handle.delete_session(source).await.unwrap();
    assert!(tokio::fs::try_exists(&saved).await.unwrap());

    harness
        .handle
        .send_message(
            fork.clone(),
            "change it".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    harness
        .events
        .wait_for("script approval", |events| {
            events
                .iter()
                .any(|event| matches!(event, Event::ScriptApprovalRequested { .. }))
        })
        .await;
    let roots = harness
        .runtime
        .with_session_actor(&fork, |actor| {
            Box::pin(async move {
                let pending = actor.take_pending_approval().expect("pending script");
                pending.request.runtime_roots
            })
        })
        .await;
    assert!(roots.contains(&output_dir), "{roots:?}");

    harness.handle.cancel_turn(fork.clone()).await.unwrap();
    harness.handle.delete_session(fork).await.unwrap();
    assert!(!tokio::fs::try_exists(&output_dir).await.unwrap());
    harness.shutdown().await;
}

#[tokio::test]
async fn compacting_reports_open_files_that_no_longer_exist() {
    let chat = Chat::new(&["only"]).await;
    chat.harness
        .runtime
        .context_state_store
        .append_runtime(
            &chat.session,
            "test",
            vec![kraai_types::ContextStateMutation::OpenFile {
                path: chat.harness.data_dir.join("missing"),
                scope: kraai_types::OpenFileScope::Host,
            }],
        )
        .await
        .unwrap();

    assert!(!chat.compact().await.unwrap());

    assert!(chat.harness.events.snapshot().iter().any(|event| matches!(
        event,
        Event::ContextStateChanged { notifications, .. }
            if notifications.iter().any(|text| text.contains("automatically closed"))
    )));
    chat.harness.shutdown().await;
}
