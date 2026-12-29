use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kraai_execution_types::{
    NushellStartup, OutputByteCounts, SandboxCapabilities, SandboxHint, ScriptExecutionId,
};
use kraai_sandbox::{ExecutionOutput, LaunchPlan, OutputEvent, OutputStream, PrivateTempConfig};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::effects::{RejectStateEffects, StateEffectHandler};
use crate::host_calls::{HostServices, serve};
use crate::images::{ImageAttachmentHandler, RejectImageAttachments};
use crate::rendering::{Limits, Marker, OutputFiles, RenderTargets};
use crate::request::{HOST_PROTOCOL_VERSION, HostRequest};
use crate::sandbox_hints::{HintContext, HintScan};
use crate::transport;
use crate::wire::write_request;

const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const RAW_OUTPUT_EVENTS: usize = 64;
const OUTPUT_FRAMES: usize = 16;

pub type LiveOutput = Box<dyn Fn(OutputStream, &[u8]) + Send + Sync>;

pub struct ScriptExecutionPlan {
    pub execution_id: ScriptExecutionId,
    pub host_executable: PathBuf,
    pub host_arguments: Vec<OsString>,
    pub source: Vec<u8>,
    pub workspace_root: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub isolated_environment: bool,
    pub runtime_roots: Vec<PathBuf>,
    pub denied_paths: Vec<PathBuf>,
    pub capabilities: SandboxCapabilities,
    pub timeout: Duration,
    pub startup_timeout: Duration,
    pub execution_started: Option<tokio::sync::oneshot::Receiver<tokio::time::Instant>>,
    pub active_commands: Vec<String>,
    pub nushell_startup: NushellStartup,
    pub output_events: Option<UnboundedSender<OutputEvent>>,
    pub live_output: Option<LiveOutput>,
    pub output_files: OutputFiles,
    pub private_temp: PrivateTempConfig,
    pub web_search: Arc<dyn kraai_web::WebSearch>,
    pub mcp: Arc<dyn kraai_mcp::McpHost>,
    pub state_effect_handler: Arc<dyn StateEffectHandler>,
    pub image_attachment_handler: Arc<dyn ImageAttachmentHandler>,
}

impl ScriptExecutionPlan {
    pub fn new(
        execution_id: ScriptExecutionId,
        host_executable: PathBuf,
        source: Vec<u8>,
        workspace_root: PathBuf,
        capabilities: SandboxCapabilities,
        timeout: Duration,
        output_files: OutputFiles,
    ) -> Self {
        Self {
            execution_id,
            host_executable,
            host_arguments: Vec::new(),
            source,
            workspace_root,
            environment: BTreeMap::new(),
            isolated_environment: false,
            runtime_roots: Vec::new(),
            denied_paths: Vec::new(),
            capabilities,
            timeout,
            startup_timeout: Duration::from_secs(5),
            execution_started: None,
            active_commands: Vec::new(),
            nushell_startup: NushellStartup::Clean,
            output_events: None,
            live_output: None,
            output_files,
            private_temp: PrivateTempConfig::default(),
            web_search: Arc::new(kraai_web::ExaSearch::default()),
            mcp: Arc::new(kraai_mcp::McpManager::default()),
            state_effect_handler: Arc::new(RejectStateEffects),
            image_attachment_handler: Arc::new(RejectImageAttachments),
        }
    }
}

#[derive(Debug)]
pub struct ScriptExecutionResult {
    pub execution_id: ScriptExecutionId,
    pub output: ExecutionOutput,
    pub output_bytes: OutputByteCounts,
    pub sandbox_hint: Option<SandboxHint>,
}

pub async fn execute(
    plan: ScriptExecutionPlan,
    cancellation: CancellationToken,
) -> Result<ScriptExecutionResult, RuntimeError> {
    let workspace_root = plan.workspace_root.canonicalize().map_err(|error| {
        RuntimeError::Sandbox(kraai_sandbox::SandboxError::MissingWorkspace(format!(
            "unable to resolve '{}': {error}",
            plan.workspace_root.display()
        )))
    })?;
    let execution_id = plan.execution_id.clone();
    let timeout = plan.timeout;
    let startup_timeout = plan.startup_timeout;
    let secret = rand::random::<[u8; 32]>();
    let output_marker = Marker::random();
    let startup_files = crate::startup_files(
        plan.nushell_startup,
        &plan.environment,
        plan.isolated_environment,
    )
    .map_err(RuntimeError::Startup)?;
    let startup_restriction =
        crate::request::StartupRestriction::for_capabilities(&plan.capabilities);
    let hints = (!plan.capabilities.is_unsandboxed()).then(|| HintContext {
        workspace_roots: vec![plan.workspace_root.clone(), workspace_root.clone()],
        #[cfg(unix)]
        agent_socket: plan.environment.get("SSH_AUTH_SOCK").map(PathBuf::from),
    });
    let mut environment = plan.environment;
    let deferred_environment =
        if cfg!(unix) && plan.isolated_environment && !plan.capabilities.is_unsandboxed() {
            defer_client_variables(&mut environment)
        } else {
            BTreeMap::new()
        };
    let host_request = HostRequest {
        protocol_version: HOST_PROTOCOL_VERSION,
        execution_id: execution_id.clone(),
        source: plan.source,
        workspace_root: workspace_root.clone(),
        deferred_environment,
        active_commands: plan.active_commands,
        nushell_startup: plan.nushell_startup,
        startup_files,
        event_secret: secret,
        output_marker: output_marker.clone(),
        startup_restriction,
    };

    let private_temp = plan.private_temp.reserve();
    #[cfg(windows)]
    let private_temp = private_temp.map_err(|error| error.with_workspace_root(&workspace_root));
    let private_temp = private_temp.map_err(RuntimeError::Sandbox)?;
    let transport_directory = private_temp
        .path()
        .ok_or_else(|| RuntimeError::Transport(String::from("private temp was not reserved")))?;
    let mut listener = transport::Listener::bind(transport_directory)
        .map_err(|error| RuntimeError::Transport(error.to_string()))?;

    let process_guard =
        kraai_sandbox::ProcessGuard::new(plan.host_executable.clone(), plan.host_arguments.clone());
    let mut launch = LaunchPlan::new(
        plan.host_executable,
        workspace_root,
        plan.capabilities,
        plan.timeout,
    );
    launch.environment = environment
        .into_iter()
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect();
    launch.runtime_roots = plan.runtime_roots;
    launch.denied_paths = plan.denied_paths;
    #[cfg(target_os = "linux")]
    {
        launch.restricts_host_ipc =
            startup_restriction == crate::request::StartupRestriction::HostIpc;
    }
    let (raw_output, raw_output_rx) = tokio::sync::mpsc::channel(RAW_OUTPUT_EVENTS);
    let (output_frames, output_frames_rx) = tokio::sync::mpsc::channel(OUTPUT_FRAMES);
    launch.output_events = Some(raw_output);
    let renderer = AbortOnDropHandle::new(tokio::spawn(crate::rendering::render(
        output_marker,
        output_frames_rx,
        raw_output_rx,
        RenderTargets {
            files: plan.output_files,
            limits: Limits::default(),
            events: plan.output_events,
            live_output: plan.live_output,
            hints: hints.map(HintScan::new),
        },
    )));
    launch.private_temp = private_temp;
    launch.process_guard = Some(process_guard);
    launch.args(plan.host_arguments);
    listener.configure_launch(&mut launch);
    let (spawned_tx, spawned_rx) = tokio::sync::oneshot::channel();
    launch.process_spawned = Some(spawned_tx);
    let (execution_tx, execution_rx) = tokio::sync::oneshot::channel();
    launch.execution_started = Some(execution_rx);
    let (timeout_started_tx, mut timeout_started) = tokio::sync::watch::channel(None);
    let requested_start = plan.execution_started;

    let channel_execution_id = execution_id.clone();
    let connected = Arc::new(AtomicBool::new(false));
    let connected_for_task = connected.clone();
    let channel_stop = CancellationToken::new();
    let stopped = channel_stop.clone();
    let mut channel_task = AbortOnDropHandle::new(tokio::spawn(async move {
        let transport = transport::accept(listener, spawned_rx, startup_timeout)
            .await
            .map_err(|error| ChannelError::Accept(error.to_string()))?;
        let connected_at = tokio::time::Instant::now();
        connected_for_task.store(true, Ordering::Release);
        let start_timeout = async move {
            let started = match requested_start {
                Some(requested) => requested
                    .await
                    .map_or(connected_at, |requested| requested.max(connected_at)),
                None => connected_at,
            };
            timeout_started_tx.send_replace(Some(started));
            let _ = execution_tx.send(started);
        };
        let session = async move {
            let (channel_reader, mut channel_writer) = tokio::io::split(transport);
            write_request(&mut channel_writer, &host_request)
                .await
                .map_err(|error| ChannelError::Request(error.to_string()))?;
            serve(
                tokio::io::BufReader::new(channel_reader),
                channel_writer,
                channel_execution_id,
                secret,
                HostServices {
                    effects: plan.state_effect_handler,
                    web: plan.web_search,
                    mcp: plan.mcp,
                    images: plan.image_attachment_handler,
                    output: output_frames,
                },
                &host_request.active_commands,
                &stopped,
            )
            .await
            .map_err(|error| ChannelError::Host(error.to_string()))
        };
        tokio::pin!(start_timeout, session);
        let mut timeout_pending = true;
        loop {
            tokio::select! {
                biased;
                () = &mut start_timeout, if timeout_pending => timeout_pending = false,
                result = &mut session => return result,
            }
        }
    }));
    let host_cancellation = cancellation.child_token();
    let output = kraai_sandbox::run(launch, host_cancellation.clone());
    tokio::pin!(output);
    let (output, channel) = tokio::select! {
        biased;
        result = &mut channel_task => {
            let result = channel_result(result);
            if result.is_err() {
                host_cancellation.cancel();
            }
            (output.await, Some(result))
        }
        output = &mut output => (output, None),
    };

    match output {
        Ok(mut output) => {
            let channel = if let Some(channel) = channel {
                channel
            } else if matches!(
                output.termination,
                kraai_sandbox::Termination::Exited { .. }
            ) {
                if !connected.load(Ordering::Acquire) && !channel_task.is_finished() {
                    channel_task.abort();
                    Err(RuntimeError::Transport(String::from(
                        "Nushell host exited before connecting to the private transport",
                    )))
                } else {
                    let deadline = async {
                        let started = timeout_started
                            .wait_for(Option::is_some)
                            .await
                            .ok()
                            .and_then(|started| *started);
                        let Some(started) = started else {
                            return std::future::pending::<()>().await;
                        };
                        match started.checked_add(timeout) {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending::<()>().await,
                        }
                    };
                    tokio::select! {
                        biased;
                        () = cancellation.cancelled() => {
                            drain_output(&mut channel_task, &channel_stop).await;
                            Ok(())
                        }
                        result = &mut channel_task => channel_result(result),
                        () = deadline => {
                            channel_task.abort();
                            output.termination = kraai_sandbox::Termination::TimedOut;
                            Ok(())
                        }
                    }
                }
            } else {
                drain_output(&mut channel_task, &channel_stop).await;
                Ok(())
            };
            let rendered = renderer
                .await
                .map_err(|error| RuntimeError::ChannelTask(error.to_string()))?;
            output.stdout = rendered.stdout;
            output.stderr = rendered.stderr;
            if cancellation.is_cancelled() {
                output.termination = kraai_sandbox::Termination::Cancelled;
                output.sandbox_denied = false;
            } else if output.termination != kraai_sandbox::Termination::TimedOut {
                channel?;
            }
            let (output, sandbox_hint) = match rendered.hints {
                Some(hints) => tokio::task::spawn_blocking(move || {
                    let hint = hints.hint(&output);
                    (output, hint)
                })
                .await
                .map_err(|error| RuntimeError::ChannelTask(error.to_string()))?,
                None => (output, None),
            };
            Ok(ScriptExecutionResult {
                execution_id,
                output,
                output_bytes: rendered.byte_counts,
                sandbox_hint,
            })
        }
        Err(error) => {
            channel_task.abort();
            Err(RuntimeError::Sandbox(error))
        }
    }
}

fn defer_client_variables(launcher: &mut BTreeMap<String, String>) -> BTreeMap<String, String> {
    launcher
        .extract_if(.., |name, _| !launcher_variable(name))
        .collect()
}

fn launcher_variable(name: &str) -> bool {
    name.eq_ignore_ascii_case("PATH")
        || matches!(
            name,
            "HOME"
                | "XDG_CONFIG_HOME"
                | "XDG_CACHE_HOME"
                | "XDG_DATA_HOME"
                | "XDG_DATA_DIRS"
                | "TMPDIR"
                | "TMP"
                | "TEMP"
                | "PWD"
                | "config"
                | "ENV_CONVERSIONS"
        )
}

async fn drain_output(
    channel_task: &mut AbortOnDropHandle<Result<(), ChannelError>>,
    stop: &CancellationToken,
) {
    stop.cancel();
    if tokio::time::timeout(OUTPUT_DRAIN_TIMEOUT, &mut *channel_task)
        .await
        .is_err()
    {
        channel_task.abort();
    }
}

fn channel_result(
    result: Result<Result<(), ChannelError>, tokio::task::JoinError>,
) -> Result<(), RuntimeError> {
    result
        .map_err(|error| RuntimeError::ChannelTask(error.to_string()))?
        .map_err(|error| match error {
            ChannelError::Accept(message) => RuntimeError::Transport(message),
            ChannelError::Request(message) => RuntimeError::RequestChannel(message),
            ChannelError::Host(message) => RuntimeError::HostChannel(message),
        })
}

enum ChannelError {
    Accept(String),
    Request(String),
    Host(String),
}

#[derive(Debug)]
pub enum RuntimeError {
    Transport(String),
    RequestChannel(String),
    ChannelTask(String),
    HostChannel(String),
    Startup(String),
    Sandbox(kraai_sandbox::SandboxError),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(message) => write!(f, "unable to create host transport: {message}"),
            Self::RequestChannel(message) => write!(f, "unable to send host request: {message}"),
            Self::ChannelTask(message) => write!(f, "host channel task failed: {message}"),
            Self::HostChannel(message) => write!(f, "host channel failed: {message}"),
            Self::Startup(message) => write!(f, "{message}; script was not executed"),
            Self::Sandbox(error) => write!(f, "unable to execute Nushell host: {error}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

#[cfg(test)]
mod tests;
