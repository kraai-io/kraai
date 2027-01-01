use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Router,
    body::{Body, Bytes},
    http::header,
    response::IntoResponse,
    routing::{get, post},
};
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio_util::task::AbortOnDropHandle;

pub enum Reply {
    Text(String),
    Measured(String, Value),
    Script(String),
    Streaming,
    Truncated(String),
    Chunks(usize),
    RateLimited,
}

impl From<&str> for Reply {
    fn from(value: &str) -> Self {
        Self::Text(value.into())
    }
}

pub struct Harness {
    pub root: tempfile::TempDir,
    pub child: Child,
    pub input: Option<ChildStdin>,
    pub output: BufReader<ChildStdout>,
    pub model_requests: Arc<AtomicUsize>,
    pub provider_payloads: Arc<Mutex<Vec<Value>>>,
    _server: AbortOnDropHandle<()>,
}

impl Harness {
    pub async fn new(replies: Vec<Reply>) -> Self {
        Self::new_with_env(replies, &[]).await
    }

    pub async fn new_with_env(replies: Vec<Reply>, env: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let model_requests = Arc::new(AtomicUsize::new(0));
        let received_requests = model_requests.clone();
        let provider_payloads = Arc::new(Mutex::new(Vec::new()));
        let received_payloads = provider_payloads.clone();
        let router = Router::new()
            .route(
                "/v1/models",
                get(async || {
                    axum::Json(json!({"data":[{"id":"mock-model"},{"id":"mock-alternate"}]}))
                }),
            )
            .route(
                "/v1/chat/completions",
                post(move |axum::Json(payload): axum::Json<Value>| {
                    let replies = replies.clone();
                    let payloads = received_payloads.clone();
                    let index = received_requests.fetch_add(1, Ordering::SeqCst);
                    async move {
                        payloads.lock().await.push(payload);
                        let reply = replies.lock().await.pop_front();
                        if let Some(Reply::RateLimited) = reply {
                            return (axum::http::StatusCode::TOO_MANY_REQUESTS, "slow down").into_response();
                        }
                        if let Some(Reply::Chunks(count)) = reply {
                            let chunks = (0..count).map(|index| {
                                let chunk = json!({"choices":[{"index":0,"delta":{"content":format!("chunk-{index} ")},"finish_reason":null}]});
                                Ok::<_, std::io::Error>(Bytes::from(format!("data: {chunk}\n\n")))
                            }).chain([Ok(Bytes::from_static(b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"))]);
                            let paced = stream::iter(chunks).then(async |chunk| {
                                tokio::time::sleep(Duration::from_millis(1)).await;
                                chunk
                            });
                            return ([(header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(paced)).into_response();
                        }
                        let usage = match &reply {
                            Some(Reply::Measured(_, usage)) => usage.clone(),
                            _ => Value::Null,
                        };
                        let (delta, finish_reason) = match reply {
                            Some(Reply::Text(text) | Reply::Measured(text, _)) => (json!({"content":text}), Some("stop")),
                            Some(Reply::Script(input)) => (
                                json!({"tool_calls":[{"index":0,"id":format!("call-{index}"),"type":"function","function":{"name":"kraai_nushell","arguments":json!({"input":input}).to_string()}}]}),
                                Some("tool_calls"),
                            ),
                            Some(Reply::Streaming) => (json!({"content":"partial"}), None),
                            Some(Reply::Truncated(text)) => (json!({"content":text}), Some("length")),
                            Some(Reply::Chunks(_) | Reply::RateLimited) => unreachable!(),
                            None => (json!({"content":"Unexpected extra model request"}), Some("stop")),
                        };
                        let chunk =
                            json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish_reason}],"usage":usage});
                        let first = format!("data: {chunk}\n\n");
                        let tail = if finish_reason.is_none() {
                            stream::pending::<std::result::Result<Bytes, std::io::Error>>().boxed()
                        } else {
                            stream::iter([Ok(Bytes::from_static(b"data: [DONE]\n\n"))]).boxed()
                        };
                        let body =
                            Body::from_stream(stream::iter([Ok(Bytes::from(first))]).chain(tail));
                        ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
                    }
                }),
            );
        let server = AbortOnDropHandle::new(tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        }));
        tokio::fs::write(
            root.path().join("providers.toml"),
            format!(
                r#"
[[provider]]
id = "mock"
type = "openai-chat-completions"
base_url = "http://{address}/v1"
api_key = "test-key"
only_listed_models = true

[[model]]
id = "mock-model"
provider_id = "mock"
supports_images = true

[[model]]
id = "mock-alternate"
provider_id = "mock"
supports_images = true
"#
            ),
        )
        .await
        .unwrap();
        let (child, input, output) =
            Self::spawn(root.path(), Some("mock"), Some("mock-model"), &[], env);
        Self {
            root,
            child,
            input: Some(input),
            output,
            model_requests,
            provider_payloads,
            _server: server,
        }
    }

    fn spawn(
        root: &std::path::Path,
        provider: Option<&str>,
        model: Option<&str>,
        options: &[&str],
        env: &[(&str, &str)],
    ) -> (Child, ChildStdin, BufReader<ChildStdout>) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kraai-acp"));
        if let Some(provider) = provider {
            command.args(["--provider", provider]);
        }
        if let Some(model) = model {
            command.args(["--model", model]);
        }
        for option in options {
            command.args(["--option", option]);
        }
        let mut child = command
            .arg("--storage-root")
            .arg(root.join("state"))
            .arg("--provider-config")
            .arg(root.join("providers.toml"))
            .envs(env.iter().copied())
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = child.stdin.take().expect("missing stdin");
        let output = BufReader::new(child.stdout.take().expect("missing stdout"));
        (child, input, output)
    }

    pub async fn send(&mut self, value: Value) {
        let input = self.input.as_mut().expect("stdin is closed");
        input
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
        input.flush().await.unwrap();
    }

    pub async fn read(&mut self) -> Value {
        let mut line = String::new();
        let bytes = kraai_test_support::hang_guard(self.output.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        if bytes == 0 {
            panic!("ACP subprocess closed stdout");
        }
        serde_json::from_str(&line).unwrap()
    }

    pub async fn until(&mut self, predicate: impl Fn(&Value) -> bool + Send + Sync) -> Vec<Value> {
        kraai_test_support::hang_guard(async {
            let mut messages = Vec::new();
            loop {
                let value = self.read().await;
                let done = predicate(&value);
                messages.push(value);
                if done {
                    return messages;
                }
            }
        })
        .await
        .unwrap()
    }

    pub async fn request(&mut self, id: u64, method: &str, params: Value) -> Vec<Value> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await;
        self.until(|value| value.get("id") == Some(&json!(id)))
            .await
    }

    pub async fn initialize(&mut self) -> Value {
        self.initialize_with(json!({"protocolVersion":2,"info":{"name":"kraai-acp-tests","version":"0.0.0"},"capabilities":{}}))
        .await
    }

    pub async fn initialize_like_t3_code(&mut self) -> Value {
        self.initialize_with(json!({
            "protocolVersion":2,
            "info":{"name":"t3-code","version":"0.0.0"},
            "capabilities":{"elicitation":{"form":{}}},
            "clientInfo":{"name":"t3-code","version":"0.0.0"},
            "clientCapabilities":{
                "fs":{"readTextFile":false,"writeTextFile":false},
                "terminal":false,
                "session":{"notices":{},"compaction":{}},
                "elicitation":{"form":{}}
            }
        }))
        .await
    }

    async fn initialize_with(&mut self, params: Value) -> Value {
        let values = self.request(0, "initialize", params).await;
        values.last().cloned().expect("missing initialize response")
    }

    pub async fn session(&mut self) -> String {
        let values = self
            .request(
                1,
                "session/new",
                json!({"cwd":self.root.path(),"mcpServers":[]}),
            )
            .await;
        values
            .last()
            .and_then(|value| value.pointer("/result/sessionId"))
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| panic!("missing session ID: {values:?}"))
    }

    pub async fn load_session(&mut self, session: &str, id: u64) -> Vec<Value> {
        self.request(
            id,
            "session/load",
            json!({"sessionId":session,"cwd":self.root.path(),"mcpServers":[]}),
        )
        .await
    }

    pub async fn stop(&mut self) {
        drop(self.input.take());
        let status = kraai_test_support::hang_guard(self.child.wait())
            .await
            .unwrap()
            .unwrap();
        if !status.success() {
            panic!("ACP subprocess failed: {status}");
        }
    }

    pub async fn restart(&mut self) {
        self.restart_with_selection(Some("mock"), Some("mock-model"))
            .await
    }

    pub async fn restart_with_selection(&mut self, provider: Option<&str>, model: Option<&str>) {
        self.restart_with_options(provider, model, &[]).await
    }

    pub async fn restart_with_options(
        &mut self,
        provider: Option<&str>,
        model: Option<&str>,
        options: &[&str],
    ) {
        self.stop().await;
        self.start_with_options(provider, model, options);
    }

    pub fn start(&mut self) {
        self.start_with_options(Some("mock"), Some("mock-model"), &[]);
    }

    fn start_with_options(
        &mut self,
        provider: Option<&str>,
        model: Option<&str>,
        options: &[&str],
    ) {
        let (child, input, output) = Self::spawn(self.root.path(), provider, model, options, &[]);
        self.child = child;
        self.input = Some(input);
        self.output = output;
    }

    pub async fn configure_model(&self, settings: &str) {
        let config = self.root.path().join("providers.toml");
        let providers = tokio::fs::read_to_string(&config).await.unwrap().replacen(
            "id = \"mock-model\"\n",
            &format!("id = \"mock-model\"\n{settings}\n"),
            1,
        );
        tokio::fs::write(&config, providers).await.unwrap();
    }

    pub async fn install_profile(&self) {
        let directory = self.root.path().join(".kraai");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("agents.toml"),
            format!(
                r#"[[profiles]]
id = "{PROFILE_ID}"
display_name = "Workspace Test"
description = "ACP integration test profile"
system_prompt = "{PROFILE_PROMPT}"
commands = []
capabilities = ["workspace-read"]
escalation_policy = "prompt"
environment = "minimal"
nushell_startup = "clean"
path = "inherit"
"#
            ),
        )
        .await
        .unwrap();
    }
}

pub const PROFILE_ID: &str = "workspace-test";
pub const PROFILE_PROMPT: &str = "ACP workspace profile instruction marker";

pub fn prompt(session: &str) -> Value {
    text_prompt(session, "Run the task")
}

pub fn text_prompt(session: &str, text: &str) -> Value {
    json!({"sessionId":session,"prompt":[{"type":"text","text":text}]})
}

pub fn client_prompt(session: &str, text: &str) -> Value {
    json!({"sessionId":session,"prompt":[{"type":"text","text":text},{"type":"text","text":"<runtime_info>Client context</runtime_info>"}]})
}

pub fn updates<'a>(response: &'a [Value], kind: &'a str) -> impl Iterator<Item = &'a Value> {
    response
        .iter()
        .filter_map(|value| value.pointer("/params/update"))
        .filter(move |update| update.get("sessionUpdate") == Some(&json!(kind)))
}

pub fn profile_option(message: &Value) -> Option<&Value> {
    message
        .pointer("/result/configOptions")
        .or_else(|| message.pointer("/params/update/configOptions"))?
        .as_array()?
        .iter()
        .find(|option| option.get("id") == Some(&json!("profile")))
}
