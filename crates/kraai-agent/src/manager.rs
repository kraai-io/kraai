use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex as StdMutex, MutexGuard, PoisonError, RwLock as StdRwLock, RwLockReadGuard,
    RwLockWriteGuard,
};

use color_eyre::eyre::{Result, eyre};
use kraai_execution_types::ScriptProfileSnapshot;
use kraai_persistence::{
    AppendMessageRequest, ContextStateStore, ConversationStore, HistoryCursor, MessageStore,
    SessionMeta, SessionStore,
};
use kraai_provider_core::{
    Model, ProviderManager, ProviderManagerConfig, ProviderRegistry, ProviderRequest,
    ScriptToolDefinition,
};
use kraai_types::{
    AgentProfilesState, AssistantItem, AssistantPhase, ChatRole, ConversationItem, Message,
    MessageGeneration, MessageId, MessageStatus, ModelId, ModelOptionValues, ProviderId, SessionId,
    StreamId, TokenUsage, ToolCallId,
};
use tokio::sync::{Mutex, RwLock};
use ulid::Ulid;

use crate::error::{AgentError, AgentResult};
use crate::profiles::{AgentProfile, ResolvedProfiles, resolve_profiles};
use crate::turn_history::TurnHistory;

mod ancestry;
mod history_changes;
mod intercepted;
mod live_reasoning;
mod mcp;
mod model_context;
mod prompts;
mod rereads;
mod sessions;
mod snapshot;
mod stream_requests;
mod streaming;
mod streaming_messages;
mod usage;

pub use history_changes::{HistoryChange, HistoryObserver, StreamedItem};
pub use rereads::AbridgedStdout;
pub use snapshot::{SNAPSHOT_HISTORY_LIMIT, SessionSnapshotData, SessionSnapshotReader};
pub use streaming::ScriptResultOutput;

#[cfg(test)]
mod tests;

const DEFAULT_AGENT_PROFILE_ID: &str = "coding";
const AGENTS_MD_FILE_NAME: &str = "AGENTS.md";
const SESSION_TITLE_MAX_CHARS: usize = 60;

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read<T>(lock: &StdRwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &StdRwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

fn title_from_user_prompt(prompt: &str) -> Option<String> {
    let title: String = prompt
        .split_whitespace()
        .flat_map(|word| std::iter::once(' ').chain(word.chars()))
        .skip(1)
        .take(SESSION_TITLE_MAX_CHARS)
        .collect();
    if title.is_empty() { None } else { Some(title) }
}

fn current_unix_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or(std::time::Duration::ZERO)
        .as_secs()
}

#[derive(Clone, Debug)]
pub struct PendingStreamRequest {
    pub message_id: MessageId,
    pub providers: ProviderManager,
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub provider_request: ProviderRequest,
    pub prompt_cache_key: String,
    pub context_notifications: Vec<String>,
    pub context_compaction: Option<crate::ContextCompaction>,
    pub compact_first: bool,
    pub saved_context: crate::SavedContext,
}

#[derive(Clone, Debug, Default)]
pub struct CompactionPreparation {
    pub notifications: Vec<String>,
    /// `None` when there is nothing to compact.
    pub compaction: Option<PendingCompaction>,
}

#[derive(Clone, Debug)]
pub struct PendingCompaction {
    pub providers: ProviderManager,
    pub selection: kraai_types::ModelSelection,
    pub request: ProviderRequest,
    pub compaction: crate::ContextCompaction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptTurnContext {
    pub workspace_dir: PathBuf,
    pub profile: ScriptProfileSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelledStreamResult {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub persisted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionContextUsage {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub max_context: Option<usize>,
    pub usage: TokenUsage,
}

#[derive(Clone)]
struct ActiveTurn {
    workspace_dir: PathBuf,
    profile: Arc<AgentProfile>,
    history: Arc<TurnHistory>,
}

impl ActiveTurn {
    fn new(profile: AgentProfile, workspace_dir: PathBuf) -> Self {
        Self {
            workspace_dir,
            profile: Arc::new(profile),
            history: Arc::default(),
        }
    }
}

#[derive(Default)]
struct SessionStates {
    idle_ids: HashSet<SessionId>,
    live: HashMap<SessionId, SessionRuntimeState>,
}

#[derive(Clone, Default)]
struct SessionRuntimeState {
    pending_workspace_dir: Option<PathBuf>,
    last_selection: Option<kraai_types::ModelSelection>,
    active_turn: Option<ActiveTurn>,
    reported_discovery_warnings: Vec<String>,
}

impl SessionRuntimeState {
    fn is_empty(&self) -> bool {
        self.active_turn.is_none()
            && self.pending_workspace_dir.is_none()
            && self.last_selection.is_none()
            && self.reported_discovery_warnings.is_empty()
    }

    fn refresh_workspace(&mut self, workspace_dir: &Path) {
        if self.active_turn.is_none()
            && self
                .pending_workspace_dir
                .as_deref()
                .is_some_and(|pending| pending != workspace_dir)
        {
            self.pending_workspace_dir = None;
        }
    }

    fn turn_or_start(&mut self, profile: AgentProfile, workspace_dir: &Path) -> &ActiveTurn {
        self.active_turn.get_or_insert_with(|| {
            let workspace = self
                .pending_workspace_dir
                .take()
                .unwrap_or_else(|| workspace_dir.to_path_buf());
            ActiveTurn::new(profile, workspace)
        })
    }

    fn take_unreported_discovery_warnings(&mut self, warnings: Vec<String>) -> Vec<String> {
        let unreported = warnings
            .iter()
            .filter(|warning| !self.reported_discovery_warnings.contains(warning))
            .cloned()
            .collect();
        self.reported_discovery_warnings = warnings;
        unreported
    }
}

#[derive(Debug)]
struct StreamingMessageState {
    session_id: SessionId,
    previous_tip: Option<MessageId>,
    previous_title: Option<String>,
    message: Arc<Message>,
    text_item_ids: HashMap<String, usize>,
    publish_deltas: bool,
    pending_deltas: Vec<kraai_persistence::StreamDelta>,
    first_pending_sequence: u64,
    sealed_deltas: usize,
    publish_failed: bool,
    request_started_at: u64,
    unpriced_attempts: u32,
    reissued_attempts: u32,
    subscription: bool,
    usage_order: Arc<Mutex<()>>,
}

impl StreamingMessageState {
    fn record(&mut self, delta: kraai_persistence::StreamDelta) -> Result<()> {
        delta.apply(Arc::make_mut(&mut self.message))?;
        if self.publish_deltas {
            self.queue_delta(delta);
        }
        Ok(())
    }

    fn queue_delta(&mut self, delta: kraai_persistence::StreamDelta) {
        let unsealed = self.pending_deltas.len() > self.sealed_deltas;
        let unmerged = match self.pending_deltas.last_mut() {
            Some(last) if unsealed => last.coalesce(delta),
            _ => Some(delta),
        };
        self.pending_deltas.extend(unmerged);
    }
}

pub struct AgentManager {
    mcp: StdRwLock<Arc<kraai_mcp::McpManager>>,
    session_mcp: StdMutex<BTreeMap<SessionId, Arc<kraai_mcp::McpManager>>>,
    usage_store: Arc<dyn kraai_persistence::RequestUsageStore>,
    providers: StdRwLock<ProviderManager>,
    default_workspace_dir: PathBuf,
    storage_root: PathBuf,
    user_agents_path: Option<PathBuf>,
    persistence: kraai_persistence::Persistence,
    conversation_store: ConversationStore,
    message_store: Arc<dyn MessageStore>,
    session_store: Arc<dyn SessionStore>,
    context_state_store: Arc<dyn ContextStateStore>,
    session_states: StdMutex<SessionStates>,
    last_used_profile_id: StdMutex<Option<String>>,
    streaming_messages: RwLock<streaming_messages::StreamingMessages>,
    streaming_persistence: Mutex<()>,
    history_observer: StdRwLock<Option<HistoryObserver>>,
}

impl AgentManager {
    pub fn mcp(&self) -> Arc<kraai_mcp::McpManager> {
        read(&self.mcp).clone()
    }

    pub fn set_mcp(&self, mcp: Arc<kraai_mcp::McpManager>) {
        *write(&self.mcp) = mcp;
    }

    pub fn image_store(&self) -> kraai_persistence::FileImageStore {
        self.persistence.images().as_ref().clone()
    }
}
