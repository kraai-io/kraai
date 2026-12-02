mod auth;
mod cancellation;
mod catalog;
mod config;
mod headers;
mod server;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use color_eyre::eyre::Report;
use futures::{StreamExt, stream};
use kraai_execution_types::{DomainError, McpRequest};
use serde_json::{Value, json};

pub use auth::{McpAuthState, McpAuthStatus};
pub use catalog::McpPrompt;
use catalog::ToolDefinition;
pub use config::{McpConfig, OAuthConfig, ServerConfig, TransportConfig};
use server::Server;

#[async_trait::async_trait]
pub trait McpHost: Send + Sync {
    async fn execute(&self, request: McpRequest) -> Result<Value, String>;
}

pub struct McpManager {
    servers: BTreeMap<String, Arc<Server>>,
    owned_servers: Vec<Arc<Server>>,
    aliases: BTreeSet<String>,
    prompt_max_bytes: usize,
    auth_events: tokio::sync::broadcast::Sender<McpAuthStatus>,
    process_guard: Option<kraai_sandbox::ProcessGuard>,
}

impl Default for McpManager {
    fn default() -> Self {
        Self {
            servers: BTreeMap::new(),
            owned_servers: Vec::new(),
            aliases: BTreeSet::new(),
            prompt_max_bytes: 16384,
            auth_events: tokio::sync::broadcast::channel(64).0,
            process_guard: None,
        }
    }
}

impl McpManager {
    pub fn new(config: McpConfig) -> Result<Self, String> {
        Self::build(config, None, tokio::sync::broadcast::channel(64).0, None)
    }

    pub fn with_auth_storage(
        config: McpConfig,
        storage_root: std::path::PathBuf,
        root: std::path::PathBuf,
        process_guard: Option<kraai_sandbox::ProcessGuard>,
    ) -> Result<Self, String> {
        Self::with_storage(
            config,
            storage_root,
            root,
            auth::DEFAULT_LOCK_TIMEOUT,
            process_guard,
        )
    }

    pub fn with_auth_storage_lock_timeout(
        config: McpConfig,
        storage_root: std::path::PathBuf,
        root: std::path::PathBuf,
        lock_timeout: std::time::Duration,
    ) -> Result<Self, String> {
        Self::with_storage(config, storage_root, root, lock_timeout, None)
    }

    fn with_storage(
        config: McpConfig,
        storage_root: std::path::PathBuf,
        root: std::path::PathBuf,
        lock_timeout: std::time::Duration,
        process_guard: Option<kraai_sandbox::ProcessGuard>,
    ) -> Result<Self, String> {
        Self::build(
            config,
            Some(Arc::new(auth::Storage::new(
                kraai_io::fs::DirectoryBootstrap::new(storage_root, root),
                lock_timeout,
            ))),
            tokio::sync::broadcast::channel(64).0,
            process_guard,
        )
    }

    fn build(
        config: McpConfig,
        root: Option<Arc<auth::Storage>>,
        auth_events: tokio::sync::broadcast::Sender<McpAuthStatus>,
        process_guard: Option<kraai_sandbox::ProcessGuard>,
    ) -> Result<Self, String> {
        config.validate()?;
        let aliases = config.servers.keys().cloned().collect();
        let servers: BTreeMap<_, _> = config
            .servers
            .into_iter()
            .filter(|(_, server)| server.enabled)
            .map(|(name, config)| {
                let server = Arc::new_cyclic(|weak| {
                    Server::new(
                        config,
                        name.clone(),
                        root.clone(),
                        weak.clone(),
                        auth_events.clone(),
                        process_guard.clone(),
                    )
                });
                (name, server)
            })
            .collect();
        Ok(Self {
            prompt_max_bytes: config.prompt_max_bytes,
            owned_servers: servers.values().cloned().collect(),
            servers,
            aliases,
            auth_events,
            process_guard,
        })
    }

    pub fn with_session_servers(&self, config: McpConfig) -> Result<Self, String> {
        if let Some(alias) = config
            .servers
            .keys()
            .find(|alias| self.aliases.contains(*alias))
        {
            return Err(format!("MCP server alias {alias:?} is already configured"));
        }
        let mut overlay = Self::build(
            config,
            None,
            tokio::sync::broadcast::channel(64).0,
            self.process_guard.clone(),
        )?;
        overlay.servers.extend(self.servers.clone());
        overlay.aliases.extend(self.aliases.iter().cloned());
        overlay.prompt_max_bytes = self.prompt_max_bytes;
        Ok(overlay)
    }

    pub fn has_servers(&self) -> bool {
        !self.servers.is_empty()
    }

    pub fn subscribe_auth(&self) -> tokio::sync::broadcast::Receiver<McpAuthStatus> {
        self.auth_events.subscribe()
    }

    pub async fn auth_statuses(&self) -> Vec<McpAuthStatus> {
        let mut statuses = Vec::new();
        for (name, server) in &self.servers {
            statuses.push(match &server.auth {
                Some(auth) => auth.status().await,
                None => McpAuthStatus {
                    server: name.clone(),
                    sequence: 0,
                    state: McpAuthState::Unavailable,
                    error: None,
                },
            });
        }
        statuses
    }

    fn auth(&self, name: &str) -> Result<&Arc<auth::Auth>, DomainError> {
        self.server(name)?.auth.as_ref().ok_or_else(|| {
            DomainError::invalid_argument(
                "OAuth login is available for HTTP MCP servers without explicit authorization",
            )
        })
    }

    pub async fn start_login(&self, name: &str) -> Result<McpAuthStatus, Report> {
        self.auth(name)?.start().await.map_err(Report::msg)
    }

    pub async fn cancel_login(&self, name: &str) -> Result<McpAuthStatus, Report> {
        self.auth(name)?.cancel(false).await.map_err(Report::msg)
    }

    pub async fn logout(&self, name: &str) -> Result<McpAuthStatus, Report> {
        self.auth(name)?.cancel(true).await.map_err(Report::msg)
    }

    fn server(&self, name: &str) -> Result<&Server, DomainError> {
        self.servers
            .get(name)
            .map(Arc::as_ref)
            .ok_or_else(|| DomainError::not_found(format!("MCP server {name:?} is not enabled")))
    }

    fn server_list(&self) -> Value {
        json!(self.servers.iter().map(|(name, server)| json!({"server": name, "description": server.config.description})).collect::<Vec<_>>())
    }

    async fn catalog(&self) -> (Vec<ToolDefinition>, Vec<String>) {
        let results = stream::iter(self.servers.clone())
            .map(|(name, server)| async move { (name, server.tools().await) })
            .buffered(8)
            .collect::<Vec<_>>()
            .await;
        let mut definitions = Vec::new();
        let mut warnings = Vec::new();
        for (name, (tools, warning)) in results {
            if let Some(error) = warning {
                warnings.push(format!("MCP server {name}: {error}"));
            }
            definitions.extend(tools.into_iter().map(|tool| ToolDefinition {
                server: name.clone(),
                tool,
            }));
        }
        (definitions, warnings)
    }

    async fn server_tools(&self, name: &str) -> Result<Vec<rmcp::model::Tool>, String> {
        match self
            .server(name)
            .map_err(|error| error.to_string())?
            .tools()
            .await
        {
            (tools, Some(error)) if tools.is_empty() => Err(error),
            (tools, _) => Ok(tools),
        }
    }

    pub async fn prompt(&self) -> McpPrompt {
        let (definitions, warnings) = self.catalog().await;
        McpPrompt {
            text: catalog::render(&definitions, self.server_list(), self.prompt_max_bytes),
            warnings,
        }
    }

    pub async fn shutdown(&self) {
        stream::iter(self.owned_servers.iter().cloned())
            .map(|server| async move { server.shutdown().await })
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
    }
}

#[async_trait::async_trait]
impl McpHost for McpManager {
    async fn execute(&self, request: McpRequest) -> Result<Value, String> {
        request.validate()?;
        let result = match request {
            McpRequest::Servers => self.server_list(),
            McpRequest::Tools { server } => {
                json!(self.server_tools(&server).await?.into_iter().map(|tool| json!({"server": server, "name": tool.name, "description": tool.description})).collect::<Vec<_>>())
            }
            McpRequest::Describe { server, tool } => {
                let definition = self
                    .server_tools(&server)
                    .await?
                    .into_iter()
                    .find(|candidate| candidate.name == tool)
                    .ok_or_else(|| format!("Unknown MCP tool {server}/{tool}"))?;
                json!(ToolDefinition {
                    server,
                    tool: definition
                })
            }
            McpRequest::Search { query, limit } => {
                let (definitions, warnings) = self.catalog().await;
                catalog::search(definitions, &query, limit, warnings)
            }
            McpRequest::Call {
                server,
                tool,
                arguments,
            } => {
                self.server(&server)
                    .map_err(|error| error.to_string())?
                    .call(tool, arguments)
                    .await?
            }
        };
        if serde_json::to_vec(&result)
            .map_err(|error| error.to_string())?
            .len()
            > 8 * 1024 * 1024
        {
            return Err(String::from(
                "MCP response exceeds 8 MiB; the operation may have completed and was not retried",
            ));
        }
        Ok(result)
    }
}
