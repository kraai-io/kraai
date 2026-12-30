use color_eyre::eyre::{ContextCompat, Result};
use directories::BaseDirs;
use std::path::PathBuf;

mod commit;
mod compaction;
mod context;
mod database;
mod executions;
mod fork;
mod history;
mod ids;
mod images;
mod keyed_locks;
mod leases;
mod legacy_layout;
mod message_references;
mod messages;
mod model_lists;
mod outline;
mod preferences;
mod provider_types;
mod queue;
mod repository;
mod sessions;
mod settled_history;
mod stream_deltas;
mod turns;
mod usage;
pub use compaction::{CompactedContext, CompactionCheckpoint, SqliteCompactionStore};
pub use database::Database as SqliteDatabase;
pub use fork::ForkRequest;
pub use history::{HistoryCursor, history_by_id};
pub use ids::next_id;
pub use images::FileImageStore;
pub use leases::{
    ForeignSessionActivity, LEASE_DURATION, LEASE_RENEWAL_INTERVAL, SessionObservation,
    SnapshotStatus,
};
pub use legacy_layout::move_legacy_state;
pub use messages::{ConversationSnapshot, LinkRequest, MessageStore, SqliteMessageStore};
pub use model_lists::{ModelListVersion, SqliteModelListStore, StoredModelList};
pub use outline::MessageOutline;
pub use preferences::{WorkspacePreferences, WorkspacePreferencesStore};
pub use queue::{QueuedEntry, QueuedMessage};
pub use repository::Persistence;
pub use sessions::{SessionMeta, SessionStore, SqliteSessionStore};
pub use stream_deltas::StreamDelta;
pub use usage::{RequestUsageStore, SqliteRequestUsageStore};

pub use context::{
    CacheObservation, ContextEntry, ContextEntryState, ContextRefresh, ContextSource,
    ContextStateDocument, ContextStateStore, DroppedLines, DroppedRead, MeasuredReply, ModelLayout,
    ModelLayouts, OpenedFile, ReplyUsage, RequestLayout, RereadContext, SavedRefresh,
    SessionLayouts, SqliteContextStateStore,
};
pub use executions::{
    NewScriptExecution, PersistedScriptOutput, ScriptExecutionCompletion, ScriptExecutionRecord,
    ScriptExecutionStore, SqliteScriptExecutionStore,
};
pub use turns::{
    AppendMessageRequest, AppendedMessage, AppendedMessages, ConversationStore,
    IdempotentAppendOutcome, NewMessage,
};

pub fn agent_state_root() -> Result<PathBuf> {
    let base_dirs = BaseDirs::new().context("Failed to determine home directory")?;
    Ok(base_dirs.home_dir().join(".kraai"))
}

#[cfg(test)]
mod tests;
