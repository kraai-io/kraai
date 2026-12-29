mod compaction;
mod error;
pub use error::{AgentError, AgentResult};
mod context_plan;
mod context_state;
mod image_budget;
mod manager;
mod profiles;
mod request_usage;
mod rereads;
pub use request_usage::{AuxiliaryRequestUsage, AuxiliaryUsageRecorder};
pub use rereads::could_contain_reread;
mod skills;
mod turn_history;

pub use compaction::{CompactionOutcome, ContextCompaction, SavedContext};
pub use skills::discover_skill_read_roots;

pub use manager::{
    AbridgedStdout, AgentManager, CancelledStreamResult, CompactionPreparation, HistoryChange,
    HistoryObserver, PendingCompaction, PendingStreamRequest, SNAPSHOT_HISTORY_LIMIT,
    ScriptResultOutput, ScriptTurnContext, SessionContextUsage, SessionSnapshotData,
    SessionSnapshotReader, StreamedItem,
};
