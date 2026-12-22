mod accounting;
mod benchmark;
mod cache;
mod cargo_dependencies;
mod command;
mod containers;
mod event_log;
mod execution;
mod harbor_metrics;
mod harness;
mod layout;
mod manifest;
mod metrics;
mod prices;
mod progress;
mod provider_config;
mod proxy;
mod records;
mod runner;
mod sandbox;
mod suite;
mod temporary_directory;
mod test_counts;
mod validation;
pub mod viewer;
mod workspace;

pub use accounting::{
    AccountingSummary, ContextMetrics, RequestAccounting, analyze_requests, load_accounting,
};
pub use benchmark::{BenchmarkSpec, prepare_benchmark_spec, runner_store_root};
pub use cache::{ExperimentIdentity, ResultStore, hash_file, load_run_result, path_segment};
pub use containers::{benchmark_environment, docker_proxy_host};
pub use harness::{HarnessProfile, ProxyKind, ResolvedHarness};
pub use layout::{EvalRoot, HarnessDir, model_dir};
pub use manifest::{CommandSpec, NetworkPolicy, TaskManifest};
pub use metrics::{EvaluationMetrics, HarnessMetrics, ProxyMetrics, UsageMetrics};
pub use prices::{ModelPrice, Prices};
pub use provider_config::{KraaiProviderConfig, KraaiProviderKind};
pub use proxy::service::{ProxyServiceRequest, serve_model_proxy};
pub use proxy::{EvalUpstream, ModelProxyRequest};
pub use suite::{DiscardedAttempt, SuiteOutcome, SuiteRequest, SuiteResult, run_suite};
pub use test_counts::TestCounts;
pub use validation::{MutationValidation, TaskValidation, validate_task};

pub use progress::{ProgressReporter, ProgressSnapshot};
pub use records::{
    ControllerFailure, ProcessRecord, ProxyRecord, RunResult, RunStatus, SandboxRecord,
};
pub use runner::{RunRequest, run};
pub use sandbox::{PROXY_BRIDGE_COMMAND, ProxyBridgeRequest, run_proxy_bridge};

#[cfg(test)]
fn eval_assets_directory() -> std::path::PathBuf {
    std::env::var_os("KRAAI_EVAL_ASSETS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals"))
}
