mod api;
mod handle;
mod runtime;
mod settings;
mod shared;
mod timing;
pub use timing::TurnTimer;

pub use api::{
    AgentProfileCatalog, ContextCompactionState, CreateSessionRequest, Event, EventCallback,
    FieldViolation, HistoryPage, LoginMethod, Model, PROTOCOL_VERSION, PendingBrowserLogin,
    PendingDeviceCodeLogin, PendingScriptInfo, ProviderAuthStatus, ProviderLoginState,
    RuntimeError, RuntimeErrorKind, RuntimeEvent, RuntimeResult, RuntimeStartupState,
    ScriptOutputLine, Session, SessionActivity, SessionContextUsage, SessionSnapshot,
    SubmitMessageOutcome, TurnOutcome, WorkspaceState,
};
pub use handle::{RuntimeEventReceiver, RuntimeHandle};
pub use kraai_mcp::{McpAuthState, McpAuthStatus, McpConfig};
pub use kraai_provider_core::{
    DynamicValue as SettingsValue, FieldDefinition, FieldValueKind, ModelCatalog,
    ProviderDefinition, ProviderSet, ProviderSetup,
};
#[doc(hidden)]
pub use kraai_types as __types;
pub use kraai_types::{
    AgentProfileSource, AgentProfileSummary, AgentProfileWarning, AgentProfilesState, Message,
    MessageId, TokenUsage,
};
pub use runtime::{RuntimeBuilder, RuntimeClient};

pub const VERSION: &str = match option_env!("KRAAI_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
pub use settings::{FieldValueEntry, ModelSettings, ProviderSettings, SettingsDocument};

/// Frontend executables that opt into `RuntimeBuilder::use_current_executable_as_nushell_host`
/// must call this before parsing their own command-line arguments.
pub fn run_internal_process() -> Option<i32> {
    if shared::invoked() {
        return Some(shared::run(None));
    }
    (std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(
            kraai_nushell_runtime::INTERNAL_HOST_ARGUMENT,
        )))
    .then(kraai_nushell_runtime::run_host_process)
}

pub fn run_internal_server_with_catalog(snapshot: &'static [u8]) -> Option<i32> {
    shared::invoked().then(|| shared::run(Some(snapshot)))
}
