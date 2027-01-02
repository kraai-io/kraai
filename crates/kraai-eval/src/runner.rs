use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use color_eyre::eyre::{Context, Result, bail};

use crate::command::{CommandOutcome, run_trusted};
use crate::event_log::{EventLog, unix_timestamp_ms};
use crate::sandbox::{ResourceLimits, rust_environment};
use crate::temporary_directory::TemporaryDirectory;
use crate::{
    ControllerFailure, EvaluationMetrics, ExperimentIdentity, KraaiProviderConfig,
    ModelProxyRequest, ProcessRecord, ProgressReporter, ResultStore, RunResult, RunStatus,
    SandboxRecord, TaskManifest, cache, execution, sandbox,
};

#[derive(Debug, Clone)]
pub struct RunRequest {
    pub task_path: PathBuf,
    pub runner_program: PathBuf,
    pub runner_programs: Vec<PathBuf>,
    pub runner_args: Vec<String>,
    pub runner_files: BTreeMap<String, String>,
    pub runner_env: BTreeMap<String, String>,
    pub runner_version: String,
    pub harness_name: Option<String>,
    pub model_label: Option<String>,
    pub attempt: u64,
    pub eval_root: PathBuf,
    pub artifact_path: PathBuf,
    pub staging_dir: PathBuf,
    pub model_proxy: Option<ModelProxyRequest>,
    pub proxy_bridge: Option<PathBuf>,
    pub kraai_provider: Option<KraaiProviderConfig>,
    pub progress: Option<ProgressReporter>,
    pub max_reruns: u64,
}

impl RunRequest {
    pub(crate) fn resolved_harness_name(&self) -> String {
        self.harness_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                self.runner_program
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| String::from("unnamed-harness"))
    }

    pub(crate) fn resolved_model_label(&self) -> Option<String> {
        self.model_label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
    }
}

pub fn run(request: &RunRequest) -> Result<RunResult> {
    if request.runner_version.trim().is_empty() {
        bail!("runner version must not be empty");
    }
    if request.artifact_path.as_os_str().is_empty()
        || !request
            .artifact_path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        bail!("attempt artifact path must be relative to the eval directory");
    }
    let mut task = TaskManifest::load(&request.task_path)?;
    let task_dir = request.task_path.parent().unwrap_or_else(|| Path::new("."));
    task.validate(task_dir)?;
    task.resolve_source_revision(task_dir)?;
    if task.runner.max_context.is_some() && request.kraai_provider.is_none() {
        bail!(
            "task {} limits the model context, which only a harness with kraai_provider supports",
            task.id
        );
    }

    let harness_name = request.resolved_harness_name();
    let model_label = request.resolved_model_label();
    if let Some(progress) = &request.progress {
        progress.initialize(
            &task.id,
            &harness_name,
            &request.runner_version,
            model_label.as_deref(),
            request.attempt,
        );
    }

    let runner_artifact_sha256 = cache::hash_file(&request.runner_program)?;
    let task_sha256 = task.public_digest(task_dir)?;
    let grader_sha256 = task.grader_digest(task_dir)?;
    if let Some(config) = &request.kraai_provider
        && request.model_proxy.as_ref().map(ModelProxyRequest::kind) != Some(config.kind().proxy())
    {
        bail!(
            "kraai_provider {} needs a {} model proxy",
            config.kind().type_id(),
            config.kind().proxy().name()
        );
    }
    let provider_config_sha256 = request
        .kraai_provider
        .as_ref()
        .map(KraaiProviderConfig::digest)
        .transpose()?;
    let rust_environment = task
        .runner
        .rust_toolchain
        .then(rust_environment)
        .transpose()?;
    let rust_environment_programs = rust_environment
        .as_ref()
        .map(sandbox::RustEnvironment::program_identity)
        .transpose()?;
    let identity = ExperimentIdentity {
        schema_version: 6,
        task_sha256,
        grader_sha256,
        runner_artifact_sha256,
        runner_version: request.runner_version.clone(),
        harness_name,
        model_label,
        attempt: request.attempt,
        runner_programs: runner_program_identity(&request.runner_programs)?,
        runner_args: request.runner_args.clone(),
        runner_files: request.runner_files.clone(),
        runner_env: request.runner_env.clone(),
        sandbox_network: task.runner.network.clone(),
        model_proxy: request
            .model_proxy
            .as_ref()
            .map(|proxy| proxy.identity(task.runner.max_requests))
            .transpose()?,
        provider_config_sha256,
        rust_environment_programs,
    };
    let experiment_id = identity.digest()?;
    let cache_dir = request.eval_root.join(".cache");
    let store = ResultStore::new(
        &request.eval_root,
        &request.staging_dir,
        &request.artifact_path,
    );
    let attempt = Attempt {
        request,
        task: &task,
        task_dir,
        cache_dir: &cache_dir,
        identity: &identity,
        experiment_id: &experiment_id,
        rust_environment: rust_environment.as_ref(),
        store: &store,
    };
    let mut saved = store.load_result()?;
    loop {
        if let Some(result) = saved {
            if result.discard_reason().is_none() || store.discarded()? >= request.max_reruns {
                return Ok(result);
            }
            store.discard()?;
        }
        saved = Some(attempt.run()?);
    }
}

struct Attempt<'a> {
    request: &'a RunRequest,
    task: &'a TaskManifest,
    task_dir: &'a Path,
    cache_dir: &'a Path,
    identity: &'a ExperimentIdentity,
    experiment_id: &'a str,
    rust_environment: Option<&'a sandbox::RustEnvironment>,
    store: &'a ResultStore,
}

impl Attempt<'_> {
    fn run(&self) -> Result<RunResult> {
        let Self {
            request,
            task,
            task_dir,
            cache_dir,
            identity,
            experiment_id,
            rust_environment,
            store,
        } = *self;
        let run_root = std::env::temp_dir().join("kraai-eval").join(format!(
            "{}-{}",
            task.id,
            ulid::Ulid::generate()
        ));
        fs::create_dir_all(&run_root)?;
        let workspace = TemporaryDirectory::new(run_root.clone());
        let staging = store.begin()?;
        let artifact_dir = staging.path();
        let started = Instant::now();
        let started_at_ms = unix_timestamp_ms()?;
        let result = execution::execute(execution::Execution {
            request,
            task,
            task_dir,
            cache_dir,
            run_root: &run_root,
            experiment_id,
            identity,
            rust_environment,
            artifact_path: store.relative_dir(),
            artifact_dir,
            started,
            started_at_ms,
        });
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                let phase = request.progress.as_ref().map_or_else(
                    || String::from("evaluation controller"),
                    |progress| progress.snapshot().phase,
                );
                let error = format!("{error:#}");
                fs::write(
                    artifact_dir.join("controller-error.log"),
                    format!("{error}\n"),
                )?;
                EventLog::append(artifact_dir.join("events.jsonl"))?.write(
                    "controller_failed",
                    serde_json::json!({"phase": phase, "error": error}),
                )?;
                RunResult {
                    schema_version: 7,
                    experiment_id: experiment_id.to_owned(),
                    artifact_path: store.relative_dir().to_path_buf(),
                    task_id: task.id.clone(),
                    harness_name: identity.harness_name.clone(),
                    model_label: identity.model_label.clone(),
                    attempt: request.attempt,
                    runner_version: request.runner_version.clone(),
                    runner_artifact_sha256: identity.runner_artifact_sha256.clone(),
                    task_sha256: identity.task_sha256.clone(),
                    grader_sha256: identity.grader_sha256.clone(),
                    sandbox: SandboxRecord {
                        backend: String::from("bubblewrap+systemd-cgroup-v2"),
                        network: task.runner.network.clone(),
                        environment_cleared: true,
                        max_memory_bytes: task.runner.max_memory_bytes,
                        max_processes: task.runner.max_processes,
                        cpu_quota_percent: task.runner.cpu_quota_percent,
                    },
                    status: RunStatus::ControllerFailed,
                    runner: None,
                    graders: Vec::new(),
                    tests: None,
                    submission_sha256: None,
                    started_at_ms,
                    completed_at_ms: unix_timestamp_ms()?,
                    duration_ms: started.elapsed().as_millis(),
                    model_proxy: None,
                    metrics: EvaluationMetrics::default(),
                    controller_failure: Some(ControllerFailure {
                        phase,
                        error,
                        retained_work_path: run_root,
                    }),
                    provider_config_sha256: identity.provider_config_sha256.clone(),
                    rust_environment_programs: identity.rust_environment_programs.clone(),
                }
            }
        };
        store.commit(
            artifact_dir,
            &identity_json(request, task, &result)?,
            &result,
        )?;
        if result.status == RunStatus::ControllerFailed {
            workspace.keep();
        }
        Ok(result)
    }
}

pub(crate) fn set_progress(request: &RunRequest, phase: impl Into<String>) {
    if let Some(progress) = &request.progress {
        progress.set_phase(phase);
    }
}

pub(crate) fn resource_limits(task: &TaskManifest) -> ResourceLimits {
    ResourceLimits {
        max_memory_bytes: task.runner.max_memory_bytes,
        max_processes: task.runner.max_processes,
        cpu_quota_percent: task.runner.cpu_quota_percent,
    }
}

pub(crate) fn expand_runner_command(
    request: &RunRequest,
    task: &TaskManifest,
    workspace: &Path,
    proxy_url: Option<&str>,
    provider_config: Option<&Path>,
    provider_id: Option<&str>,
) -> Result<Vec<String>> {
    if proxy_url.is_none()
        && request
            .runner_args
            .iter()
            .any(|argument| argument.contains("{base_url}"))
    {
        bail!("runner arguments use {{base_url}} without enabling a model proxy");
    }
    if provider_config.is_none()
        && request
            .runner_args
            .iter()
            .any(|argument| argument.contains("{provider_config}"))
    {
        bail!("runner arguments use {{provider_config}} without a sanitized provider config");
    }
    if provider_id.is_none()
        && request
            .runner_args
            .iter()
            .any(|argument| argument.contains("{provider_id}"))
    {
        bail!("runner arguments use {{provider_id}} without a selected Kraai provider");
    }
    let program = request
        .runner_program
        .canonicalize()
        .wrap_err("canonicalize runner program")?;
    let workspace = workspace.to_string_lossy();
    let mut command = vec![program.to_string_lossy().into_owned()];
    let config = provider_config
        .map(|path| path.to_string_lossy())
        .unwrap_or_default();
    let replacements = [
        ("{workspace}", workspace.as_ref()),
        ("{prompt}", task.prompt.as_str()),
        ("{base_url}", proxy_url.unwrap_or_default()),
        ("{provider_id}", provider_id.unwrap_or_default()),
        ("{provider_config}", config.as_ref()),
    ];
    command.extend(
        request
            .runner_args
            .iter()
            .map(|arg| expand_argument(arg, &replacements)),
    );
    Ok(command)
}

pub(crate) fn expand_runner_files(
    request: &RunRequest,
    proxy_url: Option<&str>,
) -> Result<BTreeMap<String, String>> {
    if let Some(path) = request
        .runner_files
        .keys()
        .find(|path| !crate::harness::valid_home_path(path))
    {
        bail!("runner file {path} must be a relative path without . or .. components");
    }
    if proxy_url.is_none()
        && request
            .runner_files
            .values()
            .any(|contents| contents.contains("{base_url}"))
    {
        bail!("runner files use {{base_url}} without enabling a model proxy");
    }
    let replacements = [("{base_url}", proxy_url.unwrap_or_default())];
    Ok(request
        .runner_files
        .iter()
        .map(|(path, contents)| (path.clone(), expand_argument(contents, &replacements)))
        .collect())
}

pub(crate) fn expand_runner_env(
    request: &RunRequest,
    proxy_url: Option<&str>,
    token: Option<&str>,
) -> Result<BTreeMap<String, String>> {
    if (proxy_url.is_none() || token.is_none())
        && request
            .runner_env
            .values()
            .any(|value| value.contains("{base_url}") || value.contains("{api_key}"))
    {
        bail!("runner env uses {{base_url}} or {{api_key}} without enabling a model proxy");
    }
    let replacements = [
        ("{base_url}", proxy_url.unwrap_or_default()),
        ("{api_key}", token.unwrap_or_default()),
    ];
    Ok(request
        .runner_env
        .iter()
        .map(|(name, value)| (name.clone(), expand_argument(value, &replacements)))
        .collect())
}

fn expand_argument(argument: &str, replacements: &[(&str, &str)]) -> String {
    let mut expanded = String::new();
    let mut remaining = argument;
    while let Some(start) = remaining.find('{') {
        expanded.push_str(remaining.get(..start).unwrap_or_default());
        remaining = remaining.get(start..).unwrap_or_default();
        if let Some((placeholder, value)) = replacements
            .iter()
            .find(|(key, _)| remaining.starts_with(key))
        {
            expanded.push_str(value);
            remaining = remaining.get(placeholder.len()..).unwrap_or_default();
        } else {
            expanded.push('{');
            remaining = remaining.get(1..).unwrap_or_default();
        }
    }
    expanded.push_str(remaining);
    expanded
}

pub(crate) fn apply_patch(workspace: &Path, patch: &Path) -> Result<()> {
    let patch = patch.canonicalize()?;
    let outcome = run_trusted(
        &[
            String::from("git"),
            String::from("apply"),
            patch.to_string_lossy().into_owned(),
        ],
        workspace,
        Duration::from_secs(30),
    )?;
    if !outcome.success() {
        bail!(
            "hidden grader patch failed: {}",
            String::from_utf8_lossy(&outcome.stderr).trim()
        );
    }
    Ok(())
}

pub(crate) fn process_record(outcome: &CommandOutcome) -> ProcessRecord {
    ProcessRecord {
        command: outcome.command.clone(),
        exit_code: outcome.exit_code,
        timed_out: outcome.timed_out,
        output_limit_exceeded: outcome.output_limit_exceeded,
        duration_ms: outcome.duration.as_millis(),
    }
}

pub(crate) fn write_process_logs(dir: &Path, name: &str, outcome: &CommandOutcome) -> Result<()> {
    fs::write(dir.join(format!("{name}.stdout.log")), &outcome.stdout)?;
    fs::write(dir.join(format!("{name}.stderr.log")), &outcome.stderr)?;
    Ok(())
}

pub(crate) fn runner_program_identity(programs: &[PathBuf]) -> Result<Vec<String>> {
    let mut identity = Vec::new();
    for program in programs {
        let target = program.canonicalize()?;
        if let Some(name) = program.file_name()
            && target.file_name() != Some(name)
        {
            identity.push(name.to_string_lossy().into_owned());
        }
        identity.push(target.to_string_lossy().into_owned());
        if !target.starts_with(sandbox::NIX_STORE) {
            identity.push(cache::sha256_file(&target)?);
        }
    }
    Ok(identity)
}

pub(crate) fn outcome_json(outcome: &CommandOutcome) -> serde_json::Value {
    serde_json::json!({
        "command": outcome.command,
        "exit_code": outcome.exit_code,
        "timed_out": outcome.timed_out,
        "output_limit_exceeded": outcome.output_limit_exceeded,
        "duration_ms": outcome.duration.as_millis(),
    })
}

fn identity_json(
    request: &RunRequest,
    task: &TaskManifest,
    result: &RunResult,
) -> Result<serde_json::Value> {
    Ok(serde_json::json!({
        "task_path": request.task_path,
        "runner_program": request.runner_program,
        "runner_programs": request.runner_programs,
        "runner_args": request.runner_args,
        "runner_files": request.runner_files,
        "runner_env": request.runner_env,
        "task": task,
        "result": result,
    }))
}

#[cfg(test)]
mod tests;
