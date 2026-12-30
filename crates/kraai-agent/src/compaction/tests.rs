use super::*;
use color_eyre::eyre::ensure;
use futures::stream::{self, BoxStream};
use kraai_persistence::{ContextEntry, ContextEntryState, ContextSource, SqliteContextStateStore};
use kraai_provider_core::{
    Model, ModelConfig, Provider, ProviderRequestContext, ProviderStreamEvent,
};
use kraai_types::{AssistantItem, AssistantPhase, MessageId, ScriptCall, TokenUsage, ToolCallId};
use std::sync::Mutex;

type Requests = Arc<Mutex<Vec<ProviderRequest>>>;

struct Summarizer {
    requests: Requests,
    native: bool,
    events: Vec<ProviderStreamEvent>,
    fail: bool,
    large_input: Option<Overflow>,
    interruptions: usize,
    calls_tool: bool,
}

#[derive(Clone, Copy)]
enum Overflow {
    Rejected,
    Truncated,
}

#[async_trait::async_trait]
impl Provider for Summarizer {
    fn get_provider_id(&self) -> ProviderId {
        ProviderId::new("test")
    }

    fn provider_type(&self) -> &'static str {
        "mock"
    }
    async fn list_models(&self) -> Vec<Model> {
        vec![Model {
            id: ModelId::new("model"),
            name: "model".into(),
            max_context: Some(10_000),
            max_output: None,
            supports_images: false,
            options: Vec::new(),
        }]
    }
    async fn register_model(&mut self, _: ModelConfig) -> Result<()> {
        Ok(())
    }
    fn supports_native_compaction(&self, _: &ModelId) -> bool {
        self.native
    }
    async fn compact_stream(
        &self,
        _: &ModelId,
        request: ProviderRequest,
        context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        ensure!(self.native);
        kraai_provider_core::ResolvedImages::resolve(&request.messages, context).await?;
        self.respond(request)
    }
    async fn generate_reply_stream(
        &self,
        _: &ModelId,
        request: ProviderRequest,
        context: &ProviderRequestContext,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        ensure!(
            !self.native,
            "Native compaction must not use text summarization"
        );
        kraai_provider_core::ResolvedImages::resolve(&request.messages, context).await?;
        self.respond(request)
    }
}

impl Summarizer {
    fn respond(
        &self,
        request: ProviderRequest,
    ) -> Result<BoxStream<'static, Result<ProviderStreamEvent>>> {
        let script_bytes: usize = request
            .messages
            .iter()
            .map(|item| {
                if let ConversationItem::ScriptResult { output, .. } = &**item {
                    output.display_text().len()
                } else {
                    0
                }
            })
            .sum();
        let too_large = script_bytes > 1000;
        let tool_call = self.calls_tool && request.script_tool.is_some();
        let attempt = {
            let mut requests = self.requests.lock().map_err(|e| eyre!("{e}"))?;
            requests.push(request);
            requests.len()
        };
        match self.large_input.filter(|_| too_large) {
            Some(Overflow::Rejected) => {
                return Err(kraai_provider_core::ProviderError::ContextWindowExceeded(
                    "test context limit".into(),
                )
                .into());
            }
            Some(Overflow::Truncated) => {
                return Ok(Box::pin(stream::iter([
                    Ok(ProviderStreamEvent::TextDelta {
                        item_id: "summary".into(),
                        phase: AssistantPhase::FinalAnswer,
                        delta: "cut off".into(),
                    }),
                    Ok(ProviderStreamEvent::Finished {
                        stop_reason: kraai_provider_core::StopReason::MaxOutputTokens,
                    }),
                ])));
            }
            None => {}
        }
        if tool_call {
            return Ok(Box::pin(stream::iter([Ok(
                ProviderStreamEvent::ScriptCall(ScriptCall {
                    call_id: ToolCallId::new("unexpected"),
                    name: "kraai_nushell".into(),
                    input: "ls".into(),
                    arguments_error: None,
                    rewrite: None,
                }),
            )])));
        }
        let mut events: Vec<_> = self.events.iter().cloned().map(Ok).collect();
        if attempt <= self.interruptions {
            events.push(Err(kraai_provider_core::ProviderError::StreamInterrupted(
                "disconnected".into(),
            )
            .into()));
        }
        if self.fail {
            events.push(Err(eyre!("summary stream disconnected")));
        }
        Ok(Box::pin(stream::iter(events)))
    }
}

fn file(text: &str, state: ContextEntryState) -> ContextEntry {
    ContextEntry {
        id: None,
        anchor: Some(MessageId::new("result")),
        source: ContextSource::File {
            path: "file.rs".into(),
            opened_event: "open".into(),
        },
        state,
        text: text.into(),
        changes: 0,
        changed_at: 0,
        added: false,
    }
}

fn files(text: &str) -> Vec<ContextEntry> {
    vec![file(text, ContextEntryState::Current)]
}

fn base<'a>(
    prefix: &'a str,
    previous: Option<&'a CompactionCheckpoint>,
    tool: Option<&'a kraai_provider_core::ScriptToolDefinition>,
) -> AssemblyBase<'a> {
    static OPTIONS: std::sync::LazyLock<kraai_types::ModelOptionValues> =
        std::sync::LazyLock::new(Default::default);
    AssemblyBase {
        prefix,
        previous,
        pinned_user: None,
        tool,
        options: &OPTIONS,
    }
}

struct Prepared {
    compaction: ContextCompaction,
    original: ProviderRequest,
}

impl Prepared {
    fn with_image_resolver(
        mut self,
        resolver: Arc<dyn kraai_provider_core::ImageResolver>,
    ) -> Self {
        self.compaction = self.compaction.with_image_resolver(resolver);
        self
    }

    async fn run(
        &self,
        providers: &ProviderManager,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> Result<CompactionOutcome> {
        self.compaction
            .run(&self.original, providers, provider_id, model_id)
            .await
    }
}

impl std::ops::Deref for Prepared {
    type Target = ContextCompaction;

    fn deref(&self) -> &ContextCompaction {
        &self.compaction
    }
}

impl std::ops::DerefMut for Prepared {
    fn deref_mut(&mut self) -> &mut ContextCompaction {
        &mut self.compaction
    }
}

fn fixture(
    native: bool,
    mut events: Vec<ProviderStreamEvent>,
    fail: bool,
) -> (Prepared, ProviderManager, Requests, std::path::PathBuf) {
    let root = data_dir();
    let context = prepare(
        &root,
        vec![
            user("Preserve the filesystem"),
            call("call"),
            result("result", "call", &"firmware output ".repeat(20_000)),
        ],
        3,
        vec![None; 3],
    );
    events.push(ProviderStreamEvent::Usage(TokenUsage {
        input_tokens: 100,
        output_tokens: 10,
        ..Default::default()
    }));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut manager = ProviderManager::new();
    manager.register_provider(
        ProviderId::new("test"),
        Box::new(Summarizer {
            requests: requests.clone(),
            native,
            events,
            fail,
            large_input: None,
            interruptions: 0,
            calls_tool: false,
        }),
    );
    (context, manager, requests, root)
}

fn data_dir() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("compaction-agent-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&root).expect("create compaction data directory");
    root
}

fn prepare(
    root: &std::path::Path,
    history: Vec<HistoryMessage>,
    tail_start: usize,
    measured_through: Vec<Option<usize>>,
) -> Prepared {
    let history: Arc<[HistoryMessage]> = history.into();
    let tool = kraai_provider_core::ScriptToolDefinition::nushell();
    let assembled = assemble(
        &base("instructions", None, Some(&tool)),
        &files("open files"),
        &history,
        &[],
    );
    Prepared {
        compaction: ContextCompaction {
            store: SqliteCompactionStore::new(root),
            usage_store: Arc::new(kraai_persistence::SqliteRequestUsageStore::new(root)),
            context_store: Arc::new(SqliteContextStateStore::new(root)),
            session_id: SessionId::new("session"),
            prompt_cache_key: "session".into(),
            prefix: "instructions".into(),
            entries: files("open files"),
            dropped: Vec::new(),
            generation: 0,
            history,
            message_indices: assembled.indices,
            measured_through,
            tail_start,
            previous_boundary: None,
            on_usage: None,
            usage_barrier: None,
            image_resolver: None,
        },
        original: assembled.request,
    }
}

fn user(text: &str) -> HistoryMessage {
    message(
        "user",
        ConversationItem::User {
            content: text.into(),
        },
    )
}

fn call(id: &str) -> HistoryMessage {
    message(
        id,
        ConversationItem::Assistant {
            items: vec![
                AssistantItem::Reasoning {
                    provider_id: ProviderId::new("test"),
                    provider_type: "mock".into(),
                    payload: serde_json::json!({"type":"reasoning","encrypted_content":"encrypted-reasoning"}),
                },
                AssistantItem::ScriptCall(ScriptCall {
                    call_id: ToolCallId::new(id),
                    name: "kraai_nushell".into(),
                    input: "inspect".into(),
                    arguments_error: None,
                    rewrite: None,
                }),
            ],
        },
    )
}

fn result(id: &str, call: &str, output: &str) -> HistoryMessage {
    message(
        id,
        ConversationItem::ScriptResult {
            outcome: kraai_execution_types::ScriptExecutionOutcome {
                status: kraai_execution_types::ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
            call_id: ToolCallId::new(call),
            output: output.into(),
            abridged: None,
        },
    )
}

fn message(id: &str, content: ConversationItem) -> HistoryMessage {
    kraai_types::Message {
        id: MessageId::new(id),
        parent_id: None,
        content,
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    }
    .into()
}

#[tokio::test]
async fn native_compaction_preserves_encrypted_input_and_persists_replayable_output() {
    let payload = serde_json::json!({"type":"compaction","encrypted_content":"opaque-checkpoint","id":"cmp-1"});
    let (context, providers, requests, root) = fixture(
        true,
        vec![ProviderStreamEvent::Compaction {
            payload: payload.clone(),
        }],
        false,
    );
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    {
        let requests = requests.lock().unwrap();
        assert!(requests.len() == 1);
        let sent = requests.first().expect("missing request");
        assert!(sent.messages == context.original.messages);
        assert!(sent.script_tool == context.original.script_tool);
        drop(requests);
    }
    assert!(outcome.requests.len() == 1 && outcome.requests.iter().all(|r| r.usage.is_some()));
    let saved = SqliteCompactionStore::new(&root)
        .get(&SessionId::new("session"), &MessageId::new("result"))
        .await
        .unwrap()
        .expect("missing checkpoint");
    assert!(
        saved.replacement
            == vec![
                ConversationItem::User {
                    content: "Preserve the filesystem".into()
                },
                ConversationItem::Compaction {
                    provider_id: ProviderId::new("test"),
                    provider_type: "mock".into(),
                    payload: payload.clone()
                },
            ]
    );
    let (test, other) = (ProviderId::new("test"), ProviderId::new("other"));
    let model = ModelId::new("model");
    assert!(saved.compatible_with(&test, Some("mock"), &model));
    assert!(!saved.compatible_with(&other, Some("mock"), &model));
    assert!(!saved.compatible_with(&test, Some("other"), &model));
    assert!(!saved.compatible_with(&test, None, &model));
    assert!(!saved.compatible_with(&test, Some("mock"), &ModelId::new("other")));
    let replay = assemble(
        &base(
            "new instructions",
            Some(&saved),
            context.original.script_tool.as_ref(),
        ),
        &files("updated files"),
        &[],
        &[],
    )
    .request;
    assert!(
        replay
            .messages
            .get(1..3)
            .is_some_and(|items| items == saved.replacement)
    );
    assert!(
        matches!(outcome.request.messages.last().map(|item| &**item), Some(ConversationItem::FileContext { text }) if text == "open files")
    );
    assert!(
        outcome
            .request
            .messages
            .iter()
            .filter(|item| matches!(&***item, ConversationItem::FileContext { .. }))
            .count()
            == 1
    );
    assert!(
        !saved
            .replacement
            .iter()
            .any(|item| matches!(item, ConversationItem::FileContext { .. }))
    );
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn fallback_uses_one_conversation_request_and_accepts_large_summary() {
    let summary = "Important progress and next steps. ".repeat(3000);
    let (context, providers, requests, root) = fixture(
        false,
        vec![ProviderStreamEvent::TextDelta {
            item_id: "summary".into(),
            phase: AssistantPhase::FinalAnswer,
            delta: summary.clone(),
        }],
        false,
    );
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    {
        let requests = requests.lock().unwrap();
        assert!(requests.len() == 1);
        let sent = requests.first().expect("missing request");
        let expected = &context.original.messages;
        assert!(sent.messages.get(..expected.len()) == Some(expected.as_slice()));
        assert!(sent.messages.len() == expected.len() + 1);
        assert!(sent.script_tool == context.original.script_tool);
        assert!(
            matches!(sent.messages.last().map(|item| &**item), Some(ConversationItem::User { content: text }) if text.display_text().contains("Summarize this conversation"))
        );
        drop(requests);
    }
    assert!(
        outcome
            .request
            .messages
            .iter()
            .any(|item| item.display_text().contains(&summary))
    );
    assert!(
        !outcome
            .request
            .messages
            .iter()
            .any(|item| matches!(&**item, ConversationItem::ScriptResult { .. }))
    );
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn failed_or_malformed_native_compaction_never_replaces_history_or_uses_text_fallback() {
    let payload = serde_json::json!({"type":"compaction","encrypted_content":"opaque"});
    for (events, fail) in [
        (
            vec![
                ProviderStreamEvent::Compaction {
                    payload: payload.clone()
                };
                2
            ],
            false,
        ),
        (vec![ProviderStreamEvent::Compaction { payload }], true),
    ] {
        let (context, providers, requests, root) = fixture(true, events, fail);
        assert!(
            context
                .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
                .await
                .is_err()
        );
        assert!(requests.lock().unwrap().len() == 1);
        assert!(
            context
                .store
                .get(&SessionId::new("session"), &MessageId::new("result"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            context
                .usage_store
                .load(&SessionId::new("session"))
                .await
                .unwrap()
                .len()
                == 1
        );
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}

#[test]
fn user_retention_prioritizes_recent_requests_and_preserves_unicode_boundaries() {
    let messages = vec![
        ConversationItem::User {
            content: "older".into(),
        },
        ConversationItem::User {
            content: "😀中hello".into(),
        },
    ];
    assert_eq!(
        retained_users(&messages, 2),
        vec![
            ConversationItem::User {
                content: "ol".into()
            },
            ConversationItem::User {
                content: "😀".into()
            }
        ]
    );
}

fn summarizing(large_input: Option<Overflow>) -> (ProviderManager, Requests) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut providers = ProviderManager::new();
    providers.register_provider(
        ProviderId::new("test"),
        Box::new(Summarizer {
            requests: requests.clone(),
            native: false,
            fail: false,
            large_input,
            interruptions: 0,
            calls_tool: false,
            events: vec![ProviderStreamEvent::TextDelta {
                item_id: "summary".into(),
                phase: AssistantPhase::FinalAnswer,
                delta: "continue investigation".into(),
            }],
        }),
    );
    (providers, requests)
}

fn text(request: &ProviderRequest) -> String {
    request
        .messages
        .iter()
        .map(|item| item.display_text())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn compaction_keeps_the_last_response_and_its_results_after_the_summary() {
    let root = data_dir();
    let context = prepare(
        &root,
        vec![
            user("Preserve the filesystem"),
            call("first"),
            result("first-result", "first", "first output"),
            call("last"),
            result("result", "last", "last output"),
        ],
        3,
        vec![None; 5],
    );
    let (providers, requests) = summarizing(None);
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    {
        let requests = requests.lock().unwrap();
        let [sent] = requests.as_slice() else {
            panic!("expected one summary request, got {}", requests.len());
        };
        let kept = context.message_indices[3];
        assert_eq!(
            sent.messages.get(..kept),
            context.original.messages.get(..kept)
        );
        assert_eq!(sent.messages.len(), kept + 1);
        drop(requests);
    }
    let tail: Vec<_> = context.history[3..]
        .iter()
        .map(|message| message.content.clone())
        .chain([ConversationItem::FileContext {
            text: "open files".into(),
        }])
        .map(kraai_provider_core::RequestItem::from)
        .collect();
    assert!(outcome.request.messages.ends_with(&tail));
    assert!(text(&outcome.request).contains("continue investigation"));
    assert!(!text(&outcome.request).contains("first output"));
    let saved = context
        .store
        .get(&SessionId::new("session"), &MessageId::new("first-result"))
        .await
        .unwrap()
        .expect("missing checkpoint");
    assert_eq!(
        saved.superseded_usage,
        vec![MessageId::new("last"), MessageId::new("result")]
    );
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn only_unanswered_user_messages_do_not_count_as_context_after_a_compaction() {
    let mut sizes = Vec::new();
    let cut_off = kraai_types::Message {
        status: MessageStatus::Cancelled,
        ..(*call("cut-off")).clone()
    };
    for later in [
        vec![],
        vec![user("next"), cut_off.into()],
        vec![
            user("next"),
            call("newer"),
            result("newer-result", "newer", "newer output"),
        ],
    ] {
        let root = data_dir();
        let mut history = vec![
            user("Preserve the filesystem"),
            call("first"),
            result("first-result", "first", "first output"),
            call("last"),
            result("result", "last", "last output"),
        ];
        history.extend(later);
        let messages = history.len();
        let context = prepare(&root, history, 3, vec![None; messages]);
        let (providers, _) = summarizing(None);
        let outcome = context
            .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
            .await
            .unwrap();
        let saved = context
            .store
            .latest_context(&SessionId::new("session"))
            .await
            .unwrap()
            .expect("missing checkpoint");
        sizes.push((
            saved.context_tokens.expect("missing context size"),
            outcome.request.input_tokens(),
        ));
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
    let [
        (answered, whole),
        (with_unanswered, larger),
        (with_answered, all),
    ] = sizes[..]
    else {
        panic!("expected three compactions");
    };
    assert_eq!(answered, with_unanswered);
    assert!(whole < larger);
    assert_eq!(with_answered - answered, all - whole);
}

#[tokio::test]
async fn an_overflowing_compaction_summarizes_the_older_part_first() {
    let output = |text: &str| text.repeat(600);
    for overflow in [Overflow::Rejected, Overflow::Truncated] {
        let root = data_dir();
        let context = prepare(
            &root,
            vec![
                user("Preserve the filesystem"),
                call("a"),
                result("a-result", "a", &output("a")),
                call("b"),
                result("b-result", "b", &output("b")),
                call("c"),
                result("result", "c", &output("c")),
            ],
            5,
            vec![Some(100), None, Some(300), None, Some(20_000), None, None],
        );
        let (providers, requests) = summarizing(Some(overflow));
        let outcome = context
            .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
            .await
            .unwrap();
        let sent: Vec<_> = requests.lock().unwrap().iter().map(text).collect();
        assert_eq!(sent.len(), 3);
        assert!(sent[0].contains(&output("a")) && sent[0].contains(&output("b")));
        assert!(sent[1].contains(&output("a")) && !sent[1].contains(&output("b")));
        assert!(sent[2].contains("continue investigation"));
        assert!(sent[2].contains(&output("b")) && !sent[2].contains(&output("a")));
        let kept = text(&outcome.request);
        assert!(kept.contains(&output("c")));
        assert!(!kept.contains(&output("a")) && !kept.contains(&output("b")));
        let first = context
            .store
            .get(&SessionId::new("session"), &MessageId::new("a-result"))
            .await
            .unwrap()
            .expect("missing first checkpoint");
        assert_eq!(first.previous_boundary, None);
        assert_eq!(
            first.superseded_usage,
            ["b", "b-result", "c", "result"].map(MessageId::new)
        );
        let second = context
            .store
            .get(&SessionId::new("session"), &MessageId::new("b-result"))
            .await
            .unwrap()
            .expect("missing second checkpoint");
        assert_eq!(second.previous_boundary, Some(MessageId::new("a-result")));
        assert_eq!(second.superseded_usage, ["c", "result"].map(MessageId::new));
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}

async fn checkpointed(context: &Prepared, id: &str) -> bool {
    context
        .store
        .get(&SessionId::new("session"), &MessageId::new(id))
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn an_overflowing_compaction_without_measurements_splits_at_an_estimated_turn() {
    let root = data_dir();
    let context = prepare(
        &root,
        vec![
            user("Preserve the filesystem"),
            call("a"),
            result("a-result", "a", &"a".repeat(600)),
            call("b"),
            result("b-result", "b", &"b".repeat(600)),
        ],
        5,
        vec![None; 5],
    );
    let (providers, requests) = summarizing(Some(Overflow::Rejected));
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    let sent: Vec<_> = requests.lock().unwrap().iter().map(text).collect();
    assert_eq!(sent.len(), 3);
    assert!(sent[1].contains(&"a".repeat(600)) && !sent[1].contains(&"b".repeat(600)));
    assert!(sent[2].contains("continue investigation") && sent[2].contains(&"b".repeat(600)));
    assert!(checkpointed(&context, "a-result").await);
    assert!(checkpointed(&context, "b-result").await);
    assert!(!text(&outcome.request).contains(&"b".repeat(600)));
    tokio::fs::remove_dir_all(root).await.unwrap();
}

/// Estimates that keep missing the context window halve the next split instead of stepping
/// back one turn at a time.
#[tokio::test]
async fn repeated_overflow_halves_the_estimated_split() {
    let output = |text: &str| text.repeat(400);
    let mut history = vec![user("Preserve the filesystem")];
    for turn in ["a", "b", "c", "d", "e"] {
        history.push(call(turn));
        history.push(result(&format!("{turn}-result"), turn, &output(turn)));
    }
    let root = data_dir();
    let context = prepare(&root, history, 9, vec![None; 11]);
    let (providers, requests) = summarizing(Some(Overflow::Rejected));
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    let sent: Vec<_> = requests.lock().unwrap().iter().map(text).collect();
    let shows = |request: &str| {
        ["a", "b", "c", "d", "e"]
            .into_iter()
            .filter(|turn| request.contains(&output(turn)))
            .collect::<Vec<_>>()
    };
    let shown: Vec<_> = sent.iter().map(|request| shows(request)).collect();
    assert_eq!(
        shown,
        [
            vec!["a", "b", "c", "d"],
            vec!["a", "b", "c"],
            vec!["a"],
            vec!["b", "c", "d"],
            vec!["b"],
            vec!["c", "d"],
        ]
    );
    assert_eq!(shows(&text(&outcome.request)), ["e"]);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn an_overflowing_compaction_with_no_turn_to_split_at_explains_why() {
    let root = data_dir();
    let context = prepare(
        &root,
        vec![
            user("Preserve the filesystem"),
            call("a"),
            result("a-result", "a", &"a".repeat(1_200)),
        ],
        3,
        vec![None; 3],
    );
    let (providers, requests) = summarizing(Some(Overflow::Rejected));
    let error = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .err()
        .expect("an unsplittable overflow should fail");
    assert!(kraai_provider_core::is_context_overflow_error(&error));
    assert!(
        format!("{error:#}").starts_with("No earlier turn splits the compaction input"),
        "{error:#}"
    );
    assert_eq!(requests.lock().unwrap().len(), 3);
    assert!(checkpointed(&context, "user").await);
    assert!(!checkpointed(&context, "a-result").await);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn native_stream_retries_are_bounded_and_each_attempt_is_accounted() {
    let (context, mut providers, requests, root) = fixture(true, vec![], false);
    providers.register_provider(
        ProviderId::new("test"),
        Box::new(Summarizer {
            requests: requests.clone(),
            native: true,
            fail: false,
            large_input: None,
            interruptions: usize::MAX,
            calls_tool: false,
            events: vec![ProviderStreamEvent::Usage(TokenUsage {
                input_tokens: 10,
                ..Default::default()
            })],
        }),
    );
    assert!(
        context
            .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
            .await
            .is_err()
    );
    assert!(requests.lock().unwrap().len() == 3);
    let usage = context
        .usage_store
        .load(&SessionId::new("session"))
        .await
        .unwrap();
    assert!(usage.len() == 3);
    assert!(
        context
            .store
            .get(&SessionId::new("session"), &MessageId::new("result"))
            .await
            .unwrap()
            .is_none()
    );
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn invalid_fallback_response_preserves_existing_context() {
    for events in [
        vec![],
        vec![ProviderStreamEvent::ScriptCall(ScriptCall {
            call_id: ToolCallId::new("unexpected"),
            name: "kraai_nushell".into(),
            input: "# timeout=1sec\nls".into(),
            arguments_error: None,
            rewrite: None,
        })],
    ] {
        let (context, providers, _, root) = fixture(false, events, false);
        assert!(
            context
                .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
                .await
                .is_err()
        );
        assert!(
            context
                .store
                .get(&SessionId::new("session"), &MessageId::new("result"))
                .await
                .unwrap()
                .is_none()
        );
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}

#[tokio::test]
async fn fallback_retries_without_the_tool_after_an_unexpected_tool_call() {
    let (context, mut providers, requests, root) = fixture(false, vec![], false);
    providers.register_provider(
        ProviderId::new("test"),
        Box::new(Summarizer {
            requests: requests.clone(),
            native: false,
            fail: false,
            large_input: None,
            interruptions: 0,
            calls_tool: true,
            events: vec![ProviderStreamEvent::TextDelta {
                item_id: "summary".into(),
                phase: AssistantPhase::FinalAnswer,
                delta: "continue investigation".into(),
            }],
        }),
    );
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    {
        let requests = requests.lock().unwrap();
        assert!(requests.len() == 2);
        assert!(requests.first().is_some_and(|r| r.script_tool.is_some()));
        assert!(requests.last().is_some_and(|r| {
            r.script_tool.is_none()
                && requests
                    .first()
                    .is_some_and(|first| first.messages == r.messages)
        }));
        drop(requests);
    }
    assert!(
        outcome
            .request
            .messages
            .iter()
            .any(|item| item.display_text().contains("continue investigation"))
    );
    assert!(outcome.request.script_tool == context.original.script_tool);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn native_compaction_recovers_after_interruption_without_duplicate_checkpoint_items() {
    let (context, mut providers, requests, root) = fixture(true, vec![], false);
    let payload = serde_json::json!({"type":"compaction","encrypted_content":"checkpoint"});
    providers.register_provider(
        ProviderId::new("test"),
        Box::new(Summarizer {
            requests: requests.clone(),
            native: true,
            fail: false,
            large_input: None,
            interruptions: 1,
            calls_tool: false,
            events: vec![
                ProviderStreamEvent::Compaction {
                    payload: payload.clone(),
                },
                ProviderStreamEvent::Usage(TokenUsage {
                    input_tokens: 10,
                    ..Default::default()
                }),
            ],
        }),
    );
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    assert!(outcome.requests.len() == 2);
    {
        let requests = requests.lock().unwrap().clone();
        assert!(requests.len() == 2);
        assert!(
            requests
                .iter()
                .all(|request| request.messages == context.original.messages)
        );
    }
    let saved = context
        .store
        .get(&SessionId::new("session"), &MessageId::new("result"))
        .await
        .unwrap()
        .expect("missing checkpoint");
    let checkpoints: Vec<_> = saved
        .replacement
        .iter()
        .filter_map(|item| {
            if let ConversationItem::Compaction { payload, .. } = item {
                Some(payload)
            } else {
                None
            }
        })
        .collect();
    assert!(checkpoints == vec![&payload]);
    assert!(
        context
            .usage_store
            .load(&SessionId::new("session"))
            .await
            .unwrap()
            .len()
            == 2
    );
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[test]
fn user_retention_stops_when_no_character_fits_the_remaining_budget() {
    let messages = vec![
        ConversationItem::User {
            content: "older".into(),
        },
        ConversationItem::User {
            content: "😀".into(),
        },
        ConversationItem::User {
            content: "abc".into(),
        },
    ];
    assert_eq!(
        retained_users(&messages, 1),
        vec![ConversationItem::User {
            content: "abc".into()
        }]
    );
}

#[test]
fn empty_user_messages_do_not_discard_older_requests() {
    let messages = vec![
        ConversationItem::User {
            content: "older".into(),
        },
        ConversationItem::User {
            content: String::new().into(),
        },
        ConversationItem::User {
            content: "newer".into(),
        },
    ];
    assert_eq!(retained_users(&messages, 10), messages);
}

#[test]
fn image_request_budget_keeps_recent_images_and_reopenable_references() {
    let image = |index: usize| kraai_types::ContentPart::Image {
        image: kraai_execution_types::ImageAttachment {
            id: format!("{index:064x}"),
            mime_type: "image/png".into(),
            width: 1,
            height: 1,
            byte_length: 100,
        },
    };
    let mut request = ProviderRequest {
        measured: None,
        options: Default::default(),
        messages: (0..40)
            .map(|index| {
                ConversationItem::User {
                    content: kraai_types::MessageContent(vec![image(index)]),
                }
                .into()
            })
            .collect(),
        script_tool: None,
    };
    limit_request_images(&mut request);
    let count = request
        .messages
        .iter()
        .filter_map(|message| {
            if let ConversationItem::User { content } = &**message {
                Some(content.images().count())
            } else {
                None
            }
        })
        .sum::<usize>();
    assert_eq!(count, kraai_execution_types::image::MAX_REQUEST_IMAGES);
    assert!(request.messages.first().is_some_and(|message| {
        message
            .display_text()
            .contains("kraai-view-image --attachment")
    }));
    assert!(
        matches!(request.messages.last().map(|item| &**item), Some(ConversationItem::User { content }) if content.has_images())
    );
}

#[tokio::test]
async fn compaction_preserves_options_for_summary_and_following_generation() {
    for native in [false, true] {
        let events = if native {
            vec![ProviderStreamEvent::Compaction {
                payload: serde_json::json!({"type":"compaction","encrypted_content":"opaque"}),
            }]
        } else {
            vec![ProviderStreamEvent::TextDelta {
                item_id: "summary".into(),
                phase: AssistantPhase::FinalAnswer,
                delta: "Retained context".into(),
            }]
        };
        let (mut context, providers, requests, root) = fixture(native, events, false);
        let options = kraai_types::ModelOptionValues::from([
            (
                "effort".into(),
                kraai_types::ModelOptionValue::Choice("high".into()),
            ),
            (
                "fast_mode".into(),
                kraai_types::ModelOptionValue::Boolean(true),
            ),
        ]);
        context.original.options = options.clone();
        let outcome = context
            .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
            .await
            .unwrap();
        assert!(outcome.request.options == options);
        let requests = requests.lock().unwrap();
        assert!(!requests.is_empty());
        assert!(requests.iter().all(|request| request.options == options));
        drop(requests);
        std::fs::remove_dir_all(root).unwrap();
    }
}

struct TestImageResolver;

#[async_trait::async_trait]
impl kraai_provider_core::ImageResolver for TestImageResolver {
    async fn resolve(&self, _: &kraai_execution_types::ImageAttachment) -> Result<Vec<u8>> {
        Ok(vec![1, 2, 3])
    }
}

#[tokio::test]
async fn compaction_reads_images_but_retains_only_reopenable_references() {
    let image = kraai_execution_types::ImageAttachment {
        id: "a".repeat(64),
        mime_type: "image/png".into(),
        width: 2,
        height: 3,
        byte_length: 3,
    };
    for native in [false, true] {
        let events = if native {
            vec![ProviderStreamEvent::Compaction {
                payload: serde_json::json!({"type":"compaction","encrypted_content":"opaque"}),
            }]
        } else {
            vec![ProviderStreamEvent::TextDelta {
                item_id: "summary".into(),
                phase: AssistantPhase::FinalAnswer,
                delta: "Screenshot inspected".into(),
            }]
        };
        let (mut context, providers, requests, root) = fixture(native, events, false);
        let user = ConversationItem::User {
            content: kraai_types::MessageContent(vec![
                kraai_types::ContentPart::Text {
                    text: "Inspect the screenshot".into(),
                },
                kraai_types::ContentPart::Image {
                    image: image.clone(),
                },
            ]),
        };
        context.original.messages.insert(1, user.clone().into());
        let outcome = context
            .with_image_resolver(Arc::new(TestImageResolver))
            .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
            .await
            .unwrap();
        {
            let requests = requests.lock().unwrap().clone();
            assert!(
                requests
                    .first()
                    .is_some_and(|request| request.messages.iter().any(|item| **item == user))
            );
        }
        let saved = SqliteCompactionStore::new(&root)
            .get(&SessionId::new("session"), &MessageId::new("result"))
            .await
            .unwrap()
            .expect("missing checkpoint");
        let sent: Vec<_> = outcome
            .request
            .messages
            .iter()
            .map(|item| ConversationItem::clone(item))
            .collect();
        for messages in [&sent, &saved.replacement] {
            assert!(messages.iter().all(|message| !matches!(message, ConversationItem::User { content } if content.has_images())));
            assert!(
                messages
                    .iter()
                    .any(|message| message.display_text().contains(&image.id))
            );
            assert!(
                messages
                    .iter()
                    .any(|message| message.display_text().contains("Inspect the screenshot"))
            );
        }
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}

fn file_contexts(request: &ProviderRequest) -> Vec<&str> {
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

#[tokio::test]
async fn compaction_keeps_only_current_entries_and_returns_what_it_saved() {
    let (mut context, providers, _, root) = fixture(
        true,
        vec![ProviderStreamEvent::Compaction {
            payload: serde_json::json!({"type":"compaction", "encrypted_content":"opaque"}),
        }],
        false,
    );
    let other = |text: &str, state| ContextEntry {
        source: ContextSource::File {
            path: "closed.rs".into(),
            opened_event: "open".into(),
        },
        ..file(text, state)
    };
    context.entries = crate::context_plan::compacted(
        [
            file("old contents", ContextEntryState::Superseded),
            other("closed contents", ContextEntryState::Superseded),
            other("closed.rs was closed", ContextEntryState::Withdrawal),
            other(
                "gone.rs was automatically closed",
                ContextEntryState::Notice,
            ),
            file("open files", ContextEntryState::Current),
        ],
        &|_| false,
        &HashSet::new(),
        &[],
        0,
    );
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    assert_eq!(file_contexts(&outcome.request), ["open files"]);
    let stored = SqliteContextStateStore::new(&root)
        .load(&SessionId::new("session"))
        .await
        .unwrap();
    assert_eq!(
        stored.entries,
        [ContextEntry {
            id: Some(0),
            anchor: None,
            ..file("open files", ContextEntryState::Current)
        }]
    );
    assert_eq!(
        outcome.saved,
        Some(SavedContext {
            generation: stored.generation,
            latest: MessageId::new("result"),
        })
    );
    assert!(stored.layouts.0.is_empty());
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn compaction_that_could_not_save_its_entries_returns_nothing_to_record() {
    let (mut context, providers, _, root) = fixture(
        true,
        vec![ProviderStreamEvent::Compaction {
            payload: serde_json::json!({"type":"compaction", "encrypted_content":"opaque"}),
        }],
        false,
    );
    context.generation = 7;
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    assert_eq!(file_contexts(&outcome.request), ["open files"]);
    assert_eq!(outcome.saved, None);
    let stored = SqliteContextStateStore::new(&root)
        .load(&SessionId::new("session"))
        .await
        .unwrap();
    assert_eq!(stored.generation, 0);
    assert!(stored.entries.is_empty());
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn file_removal_notifications_survive_compaction_without_becoming_retained_users() {
    let (mut context, providers, _, root) = fixture(
        true,
        vec![ProviderStreamEvent::Compaction {
            payload: serde_json::json!({"type":"compaction", "encrypted_content":"opaque"}),
        }],
        false,
    );
    let notice = |text: &str| ContextEntry {
        source: ContextSource::File {
            path: "removed.txt".into(),
            opened_event: "open".into(),
        },
        ..file(text, ContextEntryState::Notice)
    };
    let shown = "seen.txt was automatically closed because it no longer exists.";
    let unseen = "removed.txt was automatically closed because it no longer exists.";
    context.entries = crate::context_plan::compacted(
        [
            notice(shown),
            file("open files", ContextEntryState::Current),
            notice(unseen),
        ],
        &|index| index == 2,
        &HashSet::new(),
        &[],
        0,
    );
    let outcome = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    assert_eq!(file_contexts(&outcome.request), ["open files", unseen]);
    let checkpoint = context
        .store
        .get(&SessionId::new("session"), &MessageId::new("result"))
        .await
        .unwrap()
        .expect("missing checkpoint");
    assert!(
        !checkpoint
            .replacement
            .iter()
            .any(|item| item.display_text().contains("removed.txt"))
    );
    let stored = SqliteContextStateStore::new(&root)
        .load(&SessionId::new("session"))
        .await
        .unwrap();
    let texts: Vec<_> = stored
        .entries
        .iter()
        .map(|entry| (entry.anchor.clone(), entry.text.as_str()))
        .collect();
    assert_eq!(texts, [(None, "open files"), (None, unseen)]);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

mod chat_completions;

mod assembly;

mod native_fallback;
