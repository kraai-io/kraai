use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use agent_client_protocol::{Agent, Client, Lines, v1::ConnectionTo};
use axum::{
    Router,
    body::{Body, Bytes},
    routing::{get, post},
};
use futures::{StreamExt, stream};
use kraai_runtime::RuntimeBuilder;
use kraai_types::AssistantItem;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::task::AbortOnDropHandle;

use super::*;
use crate::transport::Connection;

mod resync;

enum Reply {
    Text(&'static str),
    Measured(&'static str, u64),
    Held(&'static str, &'static str, Arc<Notify>),
    Dropped(&'static str, Arc<Notify>),
    Script(&'static str),
}

fn start_prompt(
    runtime: &RuntimeHandle,
    model: &Model,
    task: Task,
) -> (Start, oneshot::Receiver<Result<acp::PromptResponse>>) {
    let (done, response) = oneshot::channel();
    let start = Start {
        runtime: runtime.clone(),
        task,
        model: model.clone(),
        token: CancellationToken::new(),
        done,
    };
    (start, response)
}

struct Fixture {
    runtime: RuntimeHandle,
    id: SessionId,
    session: Arc<crate::session::Session>,
    inner: ConnectionTo<Client>,
    lines: Arc<std::sync::Mutex<Vec<String>>>,
    requests: Arc<AtomicUsize>,
    providers: std::path::PathBuf,
    client: crate::transport::ClientFeatures,
    _protocol: AbortOnDropHandle<agent_client_protocol::Result<()>>,
    _server: AbortOnDropHandle<std::io::Result<()>>,
    root: tempfile::TempDir,
}

fn router(replies: Vec<Reply>, requests: Arc<AtomicUsize>) -> Router {
    let replies = Arc::new(std::sync::Mutex::new(VecDeque::from(replies)));
    Router::new()
        .route(
            "/models",
            get(async || axum::Json(json!({"data":[{"id":"mock-model"}]}))),
        )
        .route(
            "/chat/completions",
            post(move || {
                let index = requests.fetch_add(1, Ordering::SeqCst);
                let reply = replies.lock().unwrap().pop_front();
                async move {
                    let body = match reply {
                        Some(Reply::Text(text)) => {
                            stream::iter([Ok::<_, std::io::Error>(sse(&text_chunk(text, true), true))]).boxed()
                        }
                        Some(Reply::Measured(text, prompt_tokens)) => {
                            let mut chunk = text_chunk(text, true);
                            chunk["usage"] = json!({"prompt_tokens":prompt_tokens,"completion_tokens":1,"total_tokens":prompt_tokens + 1});
                            stream::iter([Ok(sse(&chunk, true))]).boxed()
                        }
                        Some(Reply::Held(start, tail, release)) => {
                            stream::iter([Ok(sse(&text_chunk(start, false), false))])
                                .chain(stream::once(async move {
                                    release.notified().await;
                                    Ok(sse(&text_chunk(tail, true), true))
                                }))
                                .boxed()
                        }
                        Some(Reply::Dropped(start, release)) => {
                            stream::iter([Ok(sse(&text_chunk(start, false), false))])
                                .chain(stream::once(async move {
                                    release.notified().await;
                                    Err(std::io::Error::other("connection dropped"))
                                }))
                                .boxed()
                        }
                        Some(Reply::Script(input)) => {
                            let call = json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":format!("call-{index}"),"type":"function","function":{"name":"kraai_nushell","arguments":json!({"input":input}).to_string()}}]},"finish_reason":"tool_calls"}]});
                            stream::iter([Ok(sse(&call, true))]).boxed()
                        }
                        None => stream::iter([Ok(sse(&text_chunk("unexpected", true), true))])
                            .boxed(),
                    };
                    (
                        [("content-type", "text/event-stream")],
                        Body::from_stream(body),
                    )
                }
            }),
        )
}

fn sse(chunk: &Value, done: bool) -> Bytes {
    let done = if done { "data: [DONE]\n\n" } else { "" };
    Bytes::from(format!("data: {chunk}\n\n{done}"))
}

fn text_chunk(text: &str, last: bool) -> Value {
    json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":if last {Some("stop")} else {None}}]})
}

fn options() -> crate::Options {
    crate::Options {
        options: Vec::new(),
        provider: Some("mock".into()),
        model: Some("mock-model".into()),
        profile: None,
    }
}

async fn build_runtime(root: &std::path::Path, providers: &std::path::Path) -> RuntimeHandle {
    let runtime = RuntimeBuilder::new(kraai_providers::DefaultProviders)
        .storage_root(root.join("state"))
        .provider_config_path(providers.to_path_buf())
        .mcp_config_path(root.join("mcp.toml"))
        .model_catalog(std::sync::Arc::new(
            kraai_runtime::ModelCatalog::from_snapshot(br#"{"openai":{"models":{}}}"#.to_vec())
                .await
                .unwrap(),
        ))
        .build_on(&tokio::runtime::Handle::current());
    let startup = runtime.wait_for_startup().await.unwrap();
    assert!(
        startup == RuntimeStartupState::ready(),
        "Runtime fixture did not become ready: {startup:?}"
    );
    runtime
}

impl Fixture {
    async fn new(replies: Vec<Reply>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let router = router(replies, requests.clone());
        let server =
            AbortOnDropHandle::new(tokio::spawn(
                async move { axum::serve(listener, router).await },
            ));
        let providers = root.path().join("providers.toml");
        tokio::fs::write(
            &providers,
            format!(
                r#"
[[provider]]
id = "mock"
type = "openai-chat-completions"
base_url = "http://{address}"
api_key = "test"
only_listed_models = true

[[model]]
id = "mock-model"
provider_id = "mock"
supports_images = true
"#
            ),
        )
        .await
        .unwrap();
        let runtime = build_runtime(root.path(), &providers).await;
        let id = runtime
            .create_session_with(kraai_runtime::CreateSessionRequest {
                workspace_dir: Some(root.path().to_string_lossy().into_owned()),
                profile_id: None,
            })
            .await
            .unwrap();
        let model = crate::session::select_model(&runtime, &options(), None)
            .await
            .unwrap();
        runtime
            .set_session_model(id.clone(), model.selection().unwrap())
            .await
            .unwrap();
        let session = Arc::new(crate::session::Session::new(Arc::default()));
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = futures::sink::unfold(lines.clone(), async |lines, line: String| {
            if let Ok(mut captured) = lines.lock() {
                captured.push(line);
            }
            Ok::<_, std::io::Error>(lines)
        });
        let transport = Lines::new(sink, stream::pending::<std::io::Result<String>>());
        let (connection_tx, connection_rx) = tokio::sync::oneshot::channel();
        let protocol = AbortOnDropHandle::new(tokio::spawn(Agent.v1().connect_with(
            transport,
            async move |connection| {
                connection_tx
                    .send(connection)
                    .map_err(|_connection| error::internal("connection fixture closed"))?;
                futures::future::pending::<agent_client_protocol::Result<()>>().await
            },
        )));
        let inner = connection_rx.await.unwrap();
        Self {
            runtime,
            id,
            session,
            inner,
            lines,
            requests,
            providers,
            client: Default::default(),
            _protocol: protocol,
            _server: server,
            root,
        }
    }

    fn connection(&self) -> Connection {
        Connection::new(self.inner.clone(), crate::Stdio::new().budget, self.client)
    }

    fn follow_with(&self, events: kraai_runtime::RuntimeEventReceiver) {
        self.follow_rendering(events, Renderer::new(self.id.clone(), self.connection(), 0));
    }

    fn follow_rendering(&self, events: kraai_runtime::RuntimeEventReceiver, render: Renderer) {
        let (release, released) = oneshot::channel();
        self.session.install_follower(
            Follower::new(
                self.runtime.clone(),
                events,
                render,
                self.session.config_refresh.clone(),
                None,
            )
            .spawn(released, watch::channel(self.runtime.clone()).1)
            .unwrap(),
        );
        release.send(()).unwrap();
    }

    fn follow(&self) {
        self.follow_with(self.runtime.subscribe_session(&self.id));
    }

    async fn reload(&self) {
        self.session.take_follower().unwrap().stop().await;
        let events = self.runtime.subscribe_session(&self.id);
        let snapshot = self
            .runtime
            .get_session_snapshot(self.id.clone())
            .await
            .unwrap();
        let mut render = Renderer::new(self.id.clone(), self.connection(), snapshot.event_sequence);
        for message in snapshot.history.values() {
            render.absorb(message);
        }
        self.follow_rendering(events, render);
    }

    async fn other_client(&self) -> RuntimeHandle {
        build_runtime(self.root.path(), &self.providers).await
    }

    fn messages(&self) -> Vec<Value> {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn updates(&self, kind: &str, text: &str) -> usize {
        self.messages()
            .iter()
            .filter(|value| {
                value.pointer("/params/update/sessionUpdate") == Some(&json!(kind))
                    && value
                        .pointer("/params/update/content/text")
                        .and_then(Value::as_str)
                        .is_some_and(|value| value.contains(text))
            })
            .count()
    }

    async fn until(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        kraai_test_support::hang_guard(async {
            loop {
                let messages = self.messages();
                if done(&messages) {
                    return messages;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_elapsed| panic!("timed out waiting for {what}: {:#?}", self.messages()))
    }

    async fn until_update(&self, kind: &str, text: &str) {
        self.until(&format!("{kind} {text}"), |_| self.updates(kind, text) > 0)
            .await;
    }

    async fn send(&self, runtime: &RuntimeHandle, text: &str) -> SubmitMessageOutcome {
        runtime
            .send_message(
                self.id.clone(),
                text.into(),
                "mock-model".into(),
                "mock".into(),
                Default::default(),
            )
            .await
            .unwrap()
    }

    async fn prompt(&self, text: &str) -> Result<acp::PromptResponse> {
        crate::prompt::run(
            &self.runtime,
            self.session.begin_turn().unwrap(),
            acp::PromptRequest::new(self.id.to_string(), vec![content::text(text)]),
            self.connection(),
        )
        .await
    }

    fn spawn_prompt(&self, text: &str) -> tokio::task::JoinHandle<Result<acp::PromptResponse>> {
        let runtime = self.runtime.clone();
        let turn = self.session.begin_turn().unwrap();
        let request = acp::PromptRequest::new(self.id.to_string(), vec![content::text(text)]);
        let connection = self.connection();
        tokio::spawn(async move { crate::prompt::run(&runtime, turn, request, connection).await })
    }

    async fn queued(&self, count: usize) {
        kraai_test_support::hang_guard(async {
            while self
                .runtime
                .get_session_snapshot(self.id.clone())
                .await
                .unwrap()
                .queued_messages
                < count
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    async fn idle(&self, runtime: &RuntimeHandle) {
        kraai_test_support::hang_guard(async {
            while runtime
                .get_session_snapshot(self.id.clone())
                .await
                .unwrap()
                .session
                .is_running
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn another_clients_turn_streams_to_an_idle_editor() {
    let release = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![Reply::Held(
        "other-start",
        "other-tail",
        release.clone(),
    )])
    .await;
    fixture.follow();
    fixture.send(&fixture.runtime, "from another client").await;
    fixture
        .until_update("agent_message_chunk", "other-start")
        .await;
    release.notify_one();
    fixture
        .until_update("agent_message_chunk", "other-tail")
        .await;
    assert_eq!(
        fixture.updates("user_message_chunk", "from another client"),
        1
    );
    assert_eq!(fixture.updates("agent_message_chunk", "other-start"), 1);
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn prompt_is_refused_while_another_client_runs_a_turn() {
    let release = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![
        Reply::Held("other-start", "other-tail", release.clone()),
        Reply::Text("own-reply"),
    ])
    .await;
    fixture.follow();
    fixture.send(&fixture.runtime, "other").await;
    fixture
        .until_update("agent_message_chunk", "other-start")
        .await;
    let refused = kraai_test_support::hang_guard(fixture.prompt("own"))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        refused.message.contains("running a turn"),
        "{}",
        refused.message
    );
    let snapshot = fixture
        .runtime
        .get_session_snapshot(fixture.id.clone())
        .await
        .unwrap();
    assert!(snapshot.session.is_running);
    assert_eq!(snapshot.queued_messages, 0);
    release.notify_one();
    fixture.idle(&fixture.runtime).await;
    let response = fixture.prompt("own").await.unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    assert_eq!(fixture.updates("agent_message_chunk", "own-reply"), 1);
    assert_eq!(fixture.updates("user_message_chunk", "own"), 0);
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 2);
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn load_mid_turn_follows_the_live_turn() {
    let release = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![
        Reply::Held("other-start", "other-tail", release.clone()),
        Reply::Text("own-reply"),
    ])
    .await;
    let other = fixture.other_client().await;
    assert!(other.load_session(fixture.id.clone()).await.unwrap());
    fixture.send(&other, "from another client").await;
    kraai_test_support::hang_guard(async {
        loop {
            let snapshot = fixture
                .runtime
                .get_session_snapshot(fixture.id.clone())
                .await
                .unwrap();
            if snapshot.session.is_running
                && snapshot
                    .history
                    .values()
                    .any(|message| message.display_text().contains("other-start"))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let server = crate::Server {
        budget: crate::Stdio::new().budget,
        client: Arc::default(),
        runtimes: Arc::new(fixture.runtime.clone().into()),
        options: options(),
        initialized: AtomicBool::new(true),
        sessions: tokio::sync::Mutex::new(BTreeMap::new()),
        config_updated: Arc::default(),
    };
    let connection = fixture.connection();
    let session = {
        let prepared = server
            .load(
                acp::LoadSessionRequest::new(fixture.id.to_string(), fixture.root.path()),
                &connection,
            )
            .await
            .unwrap();
        let session = prepared.session.clone();
        prepared.respond(|_response| Ok(())).unwrap();
        session
    };
    fixture
        .until_update("user_message_chunk", "from another client")
        .await;
    fixture
        .until_update("agent_message_chunk", "other-start")
        .await;
    release.notify_one();
    fixture
        .until_update("agent_message_chunk", "other-tail")
        .await;
    assert_eq!(
        fixture.updates("user_message_chunk", "from another client"),
        1
    );
    assert_eq!(fixture.updates("agent_message_chunk", "other-start"), 1);
    fixture.idle(&fixture.runtime).await;
    let response = crate::prompt::run(
        &fixture.runtime,
        session.begin_turn().unwrap(),
        acp::PromptRequest::new(fixture.id.to_string(), vec![content::text("own")]),
        connection,
    )
    .await
    .unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    assert_eq!(fixture.updates("agent_message_chunk", "own-reply"), 1);
    other.shutdown().await.unwrap();
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn approval_answered_elsewhere_resolves_the_editors_request() {
    let fixture = Fixture::new(vec![
        Reply::Script("# timeout=10min permissions=no-sandbox\nprint 'must-not-run'"),
        Reply::Text("after denial"),
    ])
    .await;
    fixture.follow();
    fixture.send(&fixture.runtime, "other").await;
    let messages = fixture
        .until("permission request", |messages| {
            messages
                .iter()
                .any(|value| value.get("method") == Some(&json!("session/request_permission")))
        })
        .await;
    let request = messages
        .iter()
        .find(|value| value.get("method") == Some(&json!("session/request_permission")))
        .and_then(|value| value.get("id"))
        .cloned()
        .unwrap();
    let pending = fixture
        .runtime
        .get_pending_script(fixture.id.clone())
        .await
        .unwrap()
        .unwrap();
    fixture
        .runtime
        .deny_script(fixture.id.clone(), pending.execution_id)
        .await
        .unwrap();
    fixture
        .until("cancelled permission request", |messages| {
            messages.iter().any(|value| {
                value.get("method") == Some(&json!("$/cancel_request"))
                    && value.pointer("/params/requestId") == Some(&request)
            })
        })
        .await;
    fixture
        .until_update("agent_message_chunk", "after denial")
        .await;
    assert!(fixture.messages().iter().any(|value| {
        value.pointer("/params/update/toolCallId") == Some(&json!(pending.call_id))
            && value.pointer("/params/update/status") == Some(&json!("failed"))
    }));
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn dismissing_another_clients_approval_denies_only_that_script() {
    let fixture = Fixture::new(vec![
        Reply::Script("# timeout=10min permissions=no-sandbox\nprint 'must-not-run'"),
        Reply::Text("after dismissal"),
    ])
    .await;
    let mut follower = Follower::new(
        fixture.runtime.clone(),
        fixture.runtime.subscribe_session(&fixture.id),
        Renderer::new(fixture.id.clone(), fixture.connection(), 0),
        fixture.session.config_refresh.clone(),
        None,
    );
    fixture.send(&fixture.runtime, "other").await;
    let pending = kraai_test_support::hang_guard(async {
        loop {
            if let Some(pending) = fixture
                .runtime
                .get_pending_script(fixture.id.clone())
                .await
                .unwrap()
            {
                return pending;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    follower.request(pending).unwrap();
    follower
        .answer(Ok(acp::RequestPermissionResponse::new(
            acp::RequestPermissionOutcome::Cancelled,
        )))
        .await
        .unwrap();
    assert!(follower.permission.is_none());
    fixture.idle(&fixture.runtime).await;
    let snapshot = fixture
        .runtime
        .get_session_snapshot(fixture.id.clone())
        .await
        .unwrap();
    assert!(snapshot.pending_script.is_none());
    assert!(matches!(
        snapshot.turn_outcome,
        Some(TurnOutcome::Completed)
    ));
    let texts: Vec<_> = snapshot
        .history
        .values()
        .map(|message| message.display_text().into_owned())
        .collect();
    assert!(texts.iter().any(|text| text.contains("after dismissal")));
    assert!(texts.iter().any(|text| text.contains("status=\"denied\"")));
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 2);
    fixture.runtime.shutdown().await.unwrap();
}
#[tokio::test]
async fn a_prompt_sent_during_a_turn_steers_it() {
    let release = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![
        Reply::Held("first-start", "first-tail", release.clone()),
        Reply::Text("steered-reply"),
    ])
    .await;
    fixture.follow();
    let first = fixture.spawn_prompt("first");
    fixture
        .until_update("agent_message_chunk", "first-start")
        .await;

    let steers = [fixture.spawn_prompt("steer"), fixture.spawn_prompt("again")];
    let response = first.await.unwrap().unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    assert_eq!(fixture.updates("agent_message_chunk", "first-tail"), 0);
    fixture.queued(2).await;
    release.notify_one();
    for steer in steers {
        let response = steer.await.unwrap().unwrap();
        assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    }

    assert_eq!(fixture.updates("agent_message_chunk", "steered-reply"), 1);
    for own in ["first", "steer", "again"] {
        assert_eq!(fixture.updates("user_message_chunk", own), 0);
    }
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 2);
    let response = fixture.prompt("next").await.unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelling_a_steered_turn_drops_the_waiting_message() {
    let fixture = Fixture::new(vec![
        Reply::Held("start", "tail", Arc::default()),
        Reply::Text("after"),
    ])
    .await;
    fixture.follow();
    let first = fixture.spawn_prompt("first");
    fixture.until_update("agent_message_chunk", "start").await;
    let steer = fixture.spawn_prompt("steer");
    first.await.unwrap().unwrap();
    fixture.queued(1).await;

    fixture.session.cancel();
    let response = steer.await.unwrap().unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::Cancelled);
    fixture.idle(&fixture.runtime).await;
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);

    let response = fixture.prompt("next").await.unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    assert_eq!(fixture.updates("agent_message_chunk", "after"), 1);
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failed_turn_reports_the_error_and_goes_on_with_the_steering_message() {
    let dropped = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![
        Reply::Held("start", "tail", dropped.clone()),
        Reply::Text("steered-reply"),
    ])
    .await;
    let (events, forwarded) = broadcast::channel(256);
    let mut received = fixture.runtime.subscribe_session(&fixture.id);
    fixture.follow_with(forwarded.into());
    let session_id = fixture.id.clone();
    let _forward = AbortOnDropHandle::new(tokio::spawn(async move {
        while let Ok(mut event) = received.recv().await {
            if matches!(event.event, Event::TurnCompleted { .. }) {
                event.event = Event::ContinuationFailed {
                    session_id: session_id.clone(),
                    error: "provider failed".into(),
                };
                let _ = events.send(Arc::new(event));
                while let Ok(event) = received.recv().await {
                    let _ = events.send(Arc::new(event));
                }
                return;
            }
            let _ = events.send(Arc::new(event));
        }
    }));
    let first = fixture.spawn_prompt("first");
    fixture.until_update("agent_message_chunk", "start").await;
    let steer = fixture.spawn_prompt("steer");
    first.await.unwrap().unwrap();
    fixture.queued(1).await;
    dropped.notify_one();

    let response = steer.await.unwrap().unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    assert_eq!(fixture.updates("agent_message_chunk", "steered-reply"), 1);
    assert!(
        fixture
            .messages()
            .iter()
            .any(|message| message.to_string().contains("provider failed"))
    );
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_steering_prompt_ends_when_the_runtime_stops_and_the_next_one_resumes() {
    for (lagged, reloaded) in [(false, false), (true, false), (false, true)] {
        let fixture = Fixture::new(vec![
            Reply::Script("# timeout=10min permissions=no-sandbox\nprint 'must-not-run'"),
            Reply::Text("resumed"),
        ])
        .await;
        let mut received = fixture.runtime.subscribe_session(&fixture.id);
        let (events, forwarded) = broadcast::channel(256);
        fixture.follow_with(forwarded.into());
        let _forward = AbortOnDropHandle::new(tokio::spawn({
            let session_id = fixture.id.clone();
            async move {
                while let Ok(mut event) = received.recv().await {
                    if lagged
                        && matches!(
                            event.event,
                            Event::ContinuationFailed { .. } | Event::SessionError { .. }
                        )
                    {
                        event.event = Event::HistoryUpdated {
                            session_id: session_id.clone(),
                        };
                    }
                    let _ = events.send(Arc::new(event));
                }
            }
        }));
        let first = fixture.spawn_prompt("first");
        fixture
            .until("permission request", |messages| {
                messages
                    .iter()
                    .any(|value| value.get("method") == Some(&json!("session/request_permission")))
            })
            .await;
        let steer = fixture.spawn_prompt("steer");
        first.await.unwrap().unwrap();
        fixture.queued(1).await;
        let instructions = fixture.root.path().join("AGENTS.md");
        tokio::fs::write(&instructions, [0xff]).await.unwrap();
        let pending = fixture
            .runtime
            .get_pending_script(fixture.id.clone())
            .await
            .unwrap()
            .unwrap();
        fixture
            .runtime
            .deny_script(fixture.id.clone(), pending.execution_id)
            .await
            .unwrap();
        kraai_test_support::hang_guard(steer)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        fixture.queued(1).await;
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
        fixture.prompt("/compact").await.unwrap_err();
        if reloaded {
            fixture.reload().await;
        }
        kraai_test_support::hang_guard(fixture.prompt("retry"))
            .await
            .unwrap()
            .unwrap_err();
        fixture.queued(2).await;

        tokio::fs::remove_file(&instructions).await.unwrap();
        let response = kraai_test_support::hang_guard(fixture.prompt("next"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
        assert_eq!(fixture.updates("agent_message_chunk", "resumed"), 1);
        for (own, shown) in [
            ("first", 0),
            ("steer", usize::from(reloaded)),
            ("retry", 0),
            ("next", 0),
        ] {
            assert_eq!(fixture.updates("user_message_chunk", own), shown);
        }
        fixture.runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn a_steering_prompt_that_starts_a_turn_ends_with_it_after_missed_events() {
    for lagged in [false, true] {
        let release = Arc::new(Notify::new());
        let fixture = Fixture::new(vec![
            Reply::Text("first-reply"),
            Reply::Held("steered-start", "steered-tail", release.clone()),
        ])
        .await;
        let mut received = fixture.runtime.subscribe_session(&fixture.id);
        let (events, forwarded) = broadcast::channel(256);
        fixture.follow_with(forwarded.into());
        let _forward = AbortOnDropHandle::new(tokio::spawn({
            let session_id = fixture.id.clone();
            async move {
                let mut held = Vec::new();
                while let Ok(mut event) = received.recv().await {
                    if matches!(event.event, Event::TurnCompleted { .. }) && held.is_empty() {
                        event.event = Event::HistoryUpdated {
                            session_id: session_id.clone(),
                        };
                        held.push(event);
                        continue;
                    }
                    if held.is_empty() {
                        let _ = events.send(Arc::new(event));
                        continue;
                    }
                    let steered = matches!(event.event, Event::StreamStart { .. });
                    held.push(event);
                    if steered {
                        break;
                    }
                }
                for event in held {
                    let _ = events.send(Arc::new(event));
                }
                if lagged {
                    for _ in 0..512 {
                        let _ = events.send(Arc::new(RuntimeEvent {
                            sequence: 0,
                            event: Event::ConfigLoaded,
                        }));
                    }
                }
                while !events.is_empty() {
                    tokio::task::yield_now().await;
                }
                while let Ok(event) = received.recv().await {
                    if !matches!(event.event, Event::HistoryUpdated { .. }) {
                        let _ = events.send(Arc::new(event));
                    }
                }
            }
        }));
        let first = fixture.spawn_prompt("first");
        fixture
            .until_update("agent_message_chunk", "first-reply")
            .await;
        fixture.idle(&fixture.runtime).await;

        let steer = fixture.spawn_prompt("steer");
        let response = kraai_test_support::hang_guard(first)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
        fixture
            .until_update("agent_message_chunk", "steered-start")
            .await;
        assert!(!steer.is_finished());
        release.notify_one();
        let response = kraai_test_support::hang_guard(steer)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
        assert_eq!(fixture.updates("agent_message_chunk", "steered-tail"), 1);
        assert_eq!(fixture.updates("user_message_chunk", "steer"), 0);
        fixture.runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn a_failed_steering_snapshot_does_not_reattach_the_previous_prompt() {
    let release = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![
        Reply::Measured("first reply", 11),
        Reply::Held("steered start", " tail", release.clone()),
        Reply::Measured("last reply", 23),
    ])
    .await;
    let model = crate::session::selected_model(&fixture.runtime, &fixture.id)
        .await
        .unwrap();
    let start = |text: &str| start_prompt(&fixture.runtime, &model, Task::Message(text.into()));
    let (events, forwarded) = broadcast::channel(1);
    let mut follower = Follower::new(
        fixture.runtime.clone(),
        forwarded.into(),
        Renderer::new(fixture.id.clone(), fixture.connection(), 0),
        fixture.session.config_refresh.clone(),
        None,
    );
    let (prompt, mut first) = start("first");
    follower.start(prompt).await;
    fixture.idle(&fixture.runtime).await;

    let mut actual = fixture.runtime.subscribe_session(&fixture.id);
    let (prompt, mut steer) = start("steer");
    follower.start(prompt).await;
    kraai_test_support::hang_guard(async {
        loop {
            let event = actual.recv().await.unwrap();
            let ready = matches!(event.event, Event::ItemStarted { .. });
            events.send(Arc::new(event)).unwrap();
            if ready {
                break;
            }
        }
    })
    .await
    .unwrap();
    follower.render.session_id = SessionId::new("missing-session");
    let error = follower.drain().await.unwrap_err();
    follower.render.session_id = fixture.id.clone();
    follower.fail(error).await;
    follower.drain().await.unwrap();

    let response = first.try_recv().unwrap().unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    assert_eq!(response.usage.unwrap().input_tokens, 11);
    assert!(matches!(
        steer.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    let (prompt, mut last) = start("again");
    follower.start(prompt).await;
    let response = steer.try_recv().unwrap().unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    assert!(response.usage.is_none());
    fixture.queued(1).await;
    release.notify_one();
    kraai_test_support::hang_guard(async {
        while follower.own.is_some() {
            follower.event(actual.recv().await.unwrap()).await.unwrap();
        }
    })
    .await
    .unwrap();
    let response = last.try_recv().unwrap().unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
    assert_eq!(response.usage.unwrap().input_tokens, 23);
    fixture
        .until_update("agent_message_chunk", "last reply")
        .await;
    for text in ["first reply", "steered start", " tail", "last reply"] {
        assert_eq!(fixture.updates("agent_message_chunk", text), 1);
    }
    assert_eq!(fixture.updates("user_message_chunk", ""), 0);
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 3);
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelling_a_prompt_keeps_other_clients_queued_messages() {
    let release = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![
        Reply::Held("own-start", "own-tail", release),
        Reply::Text("queued-reply"),
    ])
    .await;
    fixture.follow();
    let prompt = tokio::spawn({
        let runtime = fixture.runtime.clone();
        let turn = fixture.session.begin_turn().unwrap();
        let request = acp::PromptRequest::new(fixture.id.to_string(), vec![content::text("own")]);
        let connection = fixture.connection();
        async move { crate::prompt::run(&runtime, turn, request, connection).await }
    });
    fixture
        .until_update("agent_message_chunk", "own-start")
        .await;
    assert!(matches!(
        fixture.send(&fixture.runtime, "queued elsewhere").await,
        SubmitMessageOutcome::Queued { .. }
    ));
    fixture.session.cancel();
    let response = prompt.await.unwrap().unwrap();
    assert_eq!(response.stop_reason, acp::StopReason::Cancelled);
    fixture
        .until_update("agent_message_chunk", "queued-reply")
        .await;
    assert_eq!(fixture.updates("user_message_chunk", "queued elsewhere"), 1);
    assert_eq!(fixture.updates("user_message_chunk", "own"), 0);
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn lag_resyncs_missed_output_once_without_ending_the_turn() {
    let release = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![Reply::Held("partial", "tail", release.clone())]).await;
    let mut actual = fixture.runtime.subscribe_session(&fixture.id);
    fixture.send(&fixture.runtime, "other").await;
    let (missed, message_id) = loop {
        let event = actual.recv().await.unwrap();
        if let Event::ItemStarted {
            ref message_id,
            item: AssistantItem::Text { ref text, .. },
            ..
        } = event.event
            && text == "partial"
        {
            let message_id = message_id.clone();
            break (event, message_id);
        }
    };
    let delta = |sequence, delta: &str| RuntimeEvent {
        sequence,
        event: Event::ItemDelta {
            session_id: fixture.id.clone(),
            message_id: message_id.clone(),
            item_index: 0,
            delta: delta.into(),
        },
    };
    let (sender, lagged) = broadcast::channel(2);
    sender
        .send(Arc::new(RuntimeEvent {
            sequence: 1,
            event: Event::HistoryUpdated {
                session_id: fixture.id.clone(),
            },
        }))
        .unwrap();
    sender.send(Arc::new(missed)).unwrap();
    sender.send(Arc::new(delta(2, "stale"))).unwrap();
    fixture.follow_with(lagged.into());
    fixture.until_update("agent_message_chunk", "partial").await;
    sender.send(Arc::new(delta(u64::MAX, "fresh"))).unwrap();
    fixture.until_update("agent_message_chunk", "fresh").await;
    assert!(
        fixture
            .runtime
            .get_session_snapshot(fixture.id.clone())
            .await
            .unwrap()
            .session
            .is_running
    );
    release.notify_one();
    fixture.idle(&fixture.runtime).await;
    assert_eq!(fixture.updates("agent_message_chunk", "partial"), 1);
    assert_eq!(fixture.updates("agent_message_chunk", "stale"), 0);
    assert_eq!(fixture.updates("user_message_chunk", "other"), 1);
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_compaction_cut_off_by_cancellation_does_not_stay_running() {
    let mut fixture = Fixture::new(vec![]).await;
    fixture.client.compaction = true;
    let (events, receiver) = broadcast::channel(8);
    fixture.follow_with(receiver.into());
    for (sequence, event) in [
        Event::ContextCompactionChanged {
            session_id: fixture.id.clone(),
            compaction_id: "compaction".into(),
            state: kraai_runtime::ContextCompactionState::Running,
        },
        Event::StreamCancelled {
            session_id: fixture.id.clone(),
            message_id: "reply".into(),
        },
    ]
    .into_iter()
    .enumerate()
    {
        events
            .send(Arc::new(RuntimeEvent {
                sequence: sequence as u64 + 1,
                event,
            }))
            .unwrap();
    }
    fixture
        .until("cancelled compaction", |messages| {
            messages.iter().any(|value| {
                value.pointer("/params/update/compactionId") == Some(&json!("compaction"))
                    && value.pointer("/params/update/status") == Some(&json!("cancelled"))
            })
        })
        .await;
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_compaction_that_ends_reports_the_context_that_is_stored() {
    let fixture = Fixture::new(vec![Reply::Text("first")]).await;
    let (events, receiver) = broadcast::channel(8);
    fixture.follow_with(receiver.into());
    fixture.send(&fixture.runtime, "prompt").await;
    fixture.idle(&fixture.runtime).await;
    let boundary = fixture
        .runtime
        .get_tip(fixture.id.clone())
        .await
        .unwrap()
        .unwrap();
    rusqlite::Connection::open(fixture.root.path().join("state/data/kraai.sqlite3"))
        .unwrap()
        .execute(
            "INSERT INTO records(kind, id, session_id, data) VALUES ('compaction', ?1 || ':' || ?2, ?1, ?3)",
            rusqlite::params![
                fixture.id.as_str(),
                boundary,
                json!({
                    "covered_through": boundary,
                    "context_tokens": 123,
                    "max_context": 456,
                    "previous_boundary": null,
                    "replacement": [{"type": "user", "content": "summary"}],
                    "model_id": "mock-model",
                    "provider_id": "mock",
                    "prompt_version": 1,
                    "usage": null,
                })
                .to_string(),
            ],
        )
        .unwrap();
    events
        .send(Arc::new(RuntimeEvent {
            sequence: 1,
            event: Event::ContextCompactionChanged {
                session_id: fixture.id.clone(),
                compaction_id: "compaction".into(),
                state: kraai_runtime::ContextCompactionState::Cancelled,
            },
        }))
        .unwrap();
    fixture
        .until("refreshed usage", |messages| {
            messages.iter().any(|value| {
                value.pointer("/params/update/used") == Some(&json!(123))
                    && value.pointer("/params/update/size") == Some(&json!(456))
            })
        })
        .await;
    fixture.runtime.shutdown().await.unwrap();
}
