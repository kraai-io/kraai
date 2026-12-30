use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, ClientRequest, PaginatedRequestParams, ProtocolVersion,
    ServerResult, Tool,
};
use rmcp::service::{NotificationContext, PeerRequestOptions, RunningService};
use rmcp::transport::TokioChildProcess;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, ClientLifecycleMode, ClientServiceExt, Peer, RoleClient};
use tokio::sync::Mutex;

use crate::config::{ServerConfig, TransportConfig};

mod connection;
mod http;

use connection::Connection;

pub(crate) struct Server {
    pub(crate) config: ServerConfig,
    pub(crate) auth: Option<Arc<crate::auth::Auth>>,
    state: Mutex<State>,
    generation: Arc<AtomicU64>,
    process_guard: Option<kraai_sandbox::ProcessGuard>,
    environment: Option<Arc<BTreeMap<String, String>>>,
}

#[derive(Default)]
struct State {
    connection: Option<Box<dyn Connection>>,
    tools: Arc<[Tool]>,
    expires: Option<Instant>,
    catalog_generation: u64,
    catalog_failure: Option<(Instant, String)>,
    failure: Option<(Instant, String)>,
}

#[derive(Clone)]
struct Handler {
    generation: Arc<AtomicU64>,
    protocol: ProtocolVersion,
}

impl ClientHandler for Handler {
    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn get_info(&self) -> rmcp::model::ClientConfig {
        rmcp::model::ClientConfig::default().with_protocol_version(self.protocol.clone())
    }
}

impl Server {
    pub(crate) fn new(
        config: ServerConfig,
        name: String,
        root: Option<Arc<crate::auth::Storage>>,
        server: std::sync::Weak<Self>,
        events: tokio::sync::broadcast::Sender<crate::McpAuthStatus>,
        process_guard: Option<kraai_sandbox::ProcessGuard>,
        environment: Option<Arc<BTreeMap<String, String>>>,
    ) -> Self {
        let auth = match &config.transport {
            TransportConfig::Http {
                url,
                bearer_token_env: None,
                headers,
                oauth,
            } if !crate::headers::has_authorization(headers) => {
                Some(Arc::new(crate::auth::Auth::new(
                    name,
                    url.clone(),
                    oauth.clone().unwrap_or_default(),
                    root,
                    server,
                    events,
                )))
            }
            TransportConfig::Stdio { .. } | TransportConfig::Http { .. } => None,
        };
        Self {
            config,
            auth,
            state: Mutex::default(),
            generation: Arc::new(AtomicU64::new(1)),
            process_guard,
            environment,
        }
    }

    async fn peer(&self) -> Result<Peer<RoleClient>, String> {
        let mut state = self.state.lock().await;
        if let Some(connection) = &state.connection
            && !connection.peer().is_transport_closed()
        {
            return Ok(connection.peer().clone());
        }
        if let Some((until, error)) = &state.failure
            && *until > Instant::now()
        {
            return Err(error.clone());
        }
        state.connection = None;
        self.generation.fetch_add(1, Ordering::AcqRel);
        let result = tokio::time::timeout(
            Duration::from_secs(self.config.startup_timeout_secs),
            self.connect(),
        )
        .await
        .map_err(|_error| String::from("MCP server startup timed out"))
        .and_then(|result| result);
        match result {
            Ok(connection) => {
                let peer = connection.peer().clone();
                state.connection = Some(Box::new(connection));
                state.failure = None;
                state.catalog_failure = None;
                drop(state);
                Ok(peer)
            }
            Err(error) => {
                state.failure = Some((Instant::now() + Duration::from_secs(10), error.clone()));
                drop(state);
                Err(error)
            }
        }
    }

    fn bearer_token(&self, name: &str) -> Result<String, String> {
        let token = match self.environment.as_deref() {
            Some(environment) if cfg!(windows) => environment
                .iter()
                .rfind(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone()),
            Some(environment) => environment.get(name).cloned(),
            None => std::env::var(name).ok(),
        }
        .ok_or_else(|| format!("Missing MCP credential environment variable {name}"))?;
        if token.trim().is_empty() {
            return Err(format!(
                "MCP credential environment variable {name} is empty"
            ));
        }
        Ok(token)
    }

    async fn connect(&self) -> Result<RunningService<RoleClient, Handler>, String> {
        let handler = Handler {
            generation: self.generation.clone(),
            protocol: ProtocolVersion::LATEST,
        };
        let lifecycle = ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::LATEST],
            legacy_version: None,
        };
        match &self.config.transport {
            TransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                let mut process =
                    kraai_sandbox::process_tree(command, args, self.process_guard.as_ref());
                if let Some(environment) = self.environment.as_deref() {
                    process.command_mut().env_clear().envs(environment);
                }
                process.command_mut().envs(env);
                if let Some(cwd) = cwd {
                    process.command_mut().current_dir(cwd);
                }
                let (transport, _) = kraai_sandbox::spawn_with(|| {
                    TokioChildProcess::builder(process)
                        .stderr(Stdio::null())
                        .spawn()
                })
                .map_err(|error| format!("Unable to start MCP process: {error}"))?;
                handler
                    .serve_with_lifecycle(transport, lifecycle)
                    .await
                    .map_err(|error| error.to_string())
            }
            TransportConfig::Http {
                url,
                bearer_token_env,
                headers,
                ..
            } => {
                let mut config = StreamableHttpClientTransportConfig::with_uri(url.clone());
                if let Some(name) = bearer_token_env {
                    config = config.auth_header(self.bearer_token(name)?);
                }
                let client = kraai_io::http::client_builder(
                    kraai_io::http::HttpTimeouts::default(),
                    reqwest::redirect::Policy::none(),
                )
                .default_headers(crate::headers::parse(headers)?)
                .build()
                .map_err(|error| error.to_string())?;
                if let Some(auth) = &self.auth
                    && let Some(client) = auth.client(client.clone()).await?
                {
                    return http::connect(client, config, handler, lifecycle).await;
                }
                http::connect(client, config, handler, lifecycle).await
            }
        }
    }

    pub(crate) async fn tools(&self) -> (Arc<[Tool]>, Option<String>) {
        let peer = match self.peer().await {
            Ok(peer) => peer,
            Err(error) => return (self.state.lock().await.tools.clone(), Some(error)),
        };
        let mut state = self.state.lock().await;
        let generation = self.generation.load(Ordering::Acquire);
        if generation == state.catalog_generation
            && state
                .expires
                .is_some_and(|expires| expires > Instant::now())
        {
            return (state.tools.clone(), None);
        }
        if let Some((until, error)) = &state.catalog_failure
            && *until > Instant::now()
        {
            return (state.tools.clone(), Some(error.clone()));
        }
        let result = tokio::time::timeout(
            Duration::from_secs(self.config.startup_timeout_secs),
            list_tools(&peer),
        )
        .await;
        drop(peer);
        match result {
            Ok(Ok((tools, ttl))) => {
                let tools: Arc<[Tool]> = tools.into();
                state.tools = tools.clone();
                state.expires = Some(Instant::now() + ttl);
                state.catalog_generation = generation;
                state.catalog_failure = None;
                drop(state);
                (tools, None)
            }
            result => {
                let error = match result {
                    Ok(Err(error)) => error,
                    _ => String::from("MCP tool discovery timed out"),
                };
                state.catalog_failure =
                    Some((Instant::now() + Duration::from_secs(10), error.clone()));
                (state.tools.clone(), Some(error))
            }
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "tools/call only answers with a tool result or an input request"
    )]
    pub(crate) async fn call(
        &self,
        tool: String,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(
            CallToolRequestParams::new(tool).with_arguments(arguments),
        ));
        let options =
            PeerRequestOptions::with_timeout(Duration::from_secs(self.config.call_timeout_secs));
        let response = crate::cancellation::respond(
            self.peer()
                .await?
                .send_request_with_option(request, options)
                .await
                .map_err(|error| format!("MCP call could not be sent: {error}"))?,
        )
        .await
        .map_err(|error| {
            format!(
                "MCP call failed: {error}. The operation may have completed; it was not retried."
            )
        })?;
        match response {
            ServerResult::CallToolResult(result) => {
                serde_json::to_value(result).map_err(|error| error.to_string())
            }
            ServerResult::InputRequiredResult(_) => Err(String::from(
                "MCP tool requires an interaction that Kraai does not support",
            )),
            _ => Err(String::from(
                "Unexpected MCP tool response; the call was not retried",
            )),
        }
    }

    pub(crate) async fn shutdown(&self) {
        let close = async {
            if let Some(mut connection) = self.disconnect().await {
                connection.close().await;
            }
        };
        if let Some(auth) = &self.auth {
            auth.shutdown(close).await;
        } else {
            close.await;
        }
    }

    pub(crate) async fn invalidate(&self) {
        if let Some(connection) = self.disconnect().await {
            connection.cancel();
        }
    }

    async fn disconnect(&self) -> Option<Box<dyn Connection>> {
        let mut state = self.state.lock().await;
        let connection = state.connection.take();
        *state = State::default();
        self.generation.fetch_add(1, Ordering::AcqRel);
        drop(state);
        connection
    }
}

async fn list_tools(peer: &Peer<RoleClient>) -> Result<(Vec<Tool>, Duration), String> {
    let mut tools = Vec::new();
    let mut cursor = None;
    let mut cursors = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut ttl = Duration::from_secs(60);
    let mut bytes = 0usize;
    loop {
        let mut params = PaginatedRequestParams::default();
        params.cursor = cursor;
        let page = peer
            .list_tools(Some(params))
            .await
            .map_err(|error| error.to_string())?;
        if let Some(ms) = page.ttl_ms {
            ttl = ttl.min(Duration::from_millis(ms));
        }
        for tool in page.tools {
            if !names.insert(tool.name.to_string()) {
                return Err(format!("Duplicate MCP tool name {}", tool.name));
            }
            bytes = bytes.saturating_add(
                serde_json::to_vec(&tool)
                    .map_err(|error| error.to_string())?
                    .len(),
            );
            if bytes > 8 * 1024 * 1024 || tools.len() >= 10_000 {
                return Err(String::from("MCP tool catalog exceeds discovery limits"));
            }
            tools.push(tool);
        }
        cursor = page.next_cursor;
        let Some(next) = &cursor else {
            break;
        };
        if !cursors.insert(next.clone()) || cursors.len() > 1_000 {
            return Err(String::from("MCP server returned invalid pagination"));
        }
    }
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((tools, ttl))
}
