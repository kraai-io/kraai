use super::*;

impl AgentManager {
    pub fn session_mcp(&self, session_id: &SessionId) -> Arc<kraai_mcp::McpManager> {
        lock(&self.session_mcp)
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| self.mcp())
    }

    pub(super) fn available_commands(
        &self,
        session_id: &SessionId,
        commands: &[String],
    ) -> Vec<String> {
        let mcp = self.session_mcp(session_id).has_servers();
        commands
            .iter()
            .filter(|id| mcp || *id != kraai_commands::mcp::METADATA.id)
            .cloned()
            .collect()
    }

    pub async fn replace_session_mcp_servers(
        &self,
        session_id: &SessionId,
        config: kraai_mcp::McpConfig,
        environment: Option<Arc<BTreeMap<String, String>>>,
    ) -> AgentResult<Option<Arc<kraai_mcp::McpManager>>> {
        self.require_session(session_id).await?;
        self.persistence
            .sessions()
            .ensure_writable(session_id)
            .await?;
        if self.is_turn_active(session_id) {
            return Err(AgentError::conflict(
                "Cannot change MCP servers while the current turn is active",
            ));
        }
        if config.servers.is_empty() {
            config.validate().map_err(AgentError::invalid_argument)?;
            return Ok(self.take_session_mcp(session_id));
        }
        let mcp = self
            .mcp()
            .with_session_servers(config, environment)
            .map_err(AgentError::invalid_argument)?;
        Ok(lock(&self.session_mcp).insert(session_id.clone(), Arc::new(mcp)))
    }

    pub fn take_session_mcp(&self, session: &SessionId) -> Option<Arc<kraai_mcp::McpManager>> {
        lock(&self.session_mcp).remove(session)
    }

    pub fn take_mcp_managers(&self) -> Vec<Arc<kraai_mcp::McpManager>> {
        let sessions = std::mem::take(&mut *lock(&self.session_mcp));
        sessions
            .into_values()
            .chain(std::iter::once(std::mem::take(&mut *write(&self.mcp))))
            .collect()
    }
}
