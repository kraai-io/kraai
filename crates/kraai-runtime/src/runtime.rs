mod bash_habits;
mod builder;
mod by_session;
mod client_view;
mod compaction;
mod config;
pub(crate) mod core;
mod dispatch;
mod merged_calls;
mod model_catalog;
mod model_lists;
mod nushell_host;
mod observed_sessions;
mod request_usage;
pub(crate) mod script_environment;
mod script_execution;
mod script_output_tail;
mod script_recovery;
mod session;
mod session_maintenance;
mod state_effects;
mod stream_driver;
mod stream_tasks;

pub use builder::{RuntimeBuilder, RuntimeClient};

#[cfg(test)]
mod tests;

mod images;
mod mcp_auth;
mod mcp_sessions;
