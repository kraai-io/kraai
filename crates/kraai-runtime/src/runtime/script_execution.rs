use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{Context, Result, eyre};
use kraai_agent::{AbridgedStdout, ScriptResultOutput};
use kraai_execution_types::{
    SandboxCapabilities, SandboxCapability, ScriptExecutionId, ScriptExecutionStatus,
    ScriptOutputStream, ScriptProfileSnapshot, ScriptRewrites,
};
use kraai_nushell_runtime::{LiveOutput, OutputFiles, RuntimeError, ScriptExecutionPlan};
use kraai_persistence::{
    NewScriptExecution, PersistedScriptOutput, ScriptExecutionCompletion, ScriptExecutionRecord,
};
use kraai_sandbox::{OutputEvent, OutputStream, SandboxError, Termination};
use kraai_script_protocol::{
    ToolCallResultView, channel_needs_output_file, render_tool_call_result,
};
use kraai_types::{MessageId, SessionId, ToolCallId};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::core::RuntimeCore;
use super::nushell_host::resolve_nushell_host;
use super::script_output_tail::OutputTail;
use super::state_effects::DurableStateEffects;
use crate::handle::RuntimeEventSender;

#[derive(Clone)]
pub(crate) struct EffectiveScriptRequest {
    pub(crate) id: ScriptExecutionId,
    pub(crate) session_id: SessionId,
    pub(crate) source_message_id: MessageId,
    pub(crate) call_id: ToolCallId,
    pub(crate) profile: ScriptProfileSnapshot,
    pub(crate) source: Vec<u8>,
    pub(crate) rewrites: ScriptRewrites,
    pub(crate) workspace_root: PathBuf,
    pub(crate) requested_capabilities: SandboxCapabilities,
    pub(crate) effective_capabilities: SandboxCapabilities,
    pub(crate) timeout: Duration,
    pub(crate) environment: BTreeMap<String, String>,
    pub(crate) isolated_environment: bool,
    pub(crate) runtime_roots: Vec<PathBuf>,
}

pub(crate) struct CompletedScriptExecution {
    pub(crate) record: ScriptExecutionRecord,
    pub(crate) output: PersistedScriptOutput,
}

#[derive(Clone)]
pub(crate) struct PendingScriptApproval {
    pub(crate) request: EffectiveScriptRequest,
    pub(crate) additions: Vec<SandboxCapability>,
}

impl CompletedScriptExecution {
    fn render_text(
        &self,
        stdout: &[u8],
        stdout_file: Option<&Path>,
        stderr_file: Option<&Path>,
        notices: &[String],
    ) -> Result<String> {
        let outcome = self.record.outcome()?;
        Ok(render_tool_call_result(ToolCallResultView {
            status: outcome.status,
            exit_code: outcome.exit_code,
            elapsed_millis: self.record.elapsed_millis(),
            stdout,
            stderr: &self.output.stderr,
            output_bytes: self.record.output_bytes,
            diagnostic: self.record.error.as_deref(),
            stdout_file,
            stderr_file,
            sandbox_blocked: self
                .record
                .sandbox_denied
                .then_some(&self.record.effective_capabilities),
            sandbox_hint: self.record.sandbox_hint,
            rewrites: &self.record.rewrites,
            notices,
        }))
    }

    fn render_result(
        &self,
        stdout_file: Option<&Path>,
        stderr_file: Option<&Path>,
    ) -> Result<kraai_types::MessageContent> {
        let text = self.render_text(&self.output.stdout, stdout_file, stderr_file, &[])?;
        let mut content = kraai_types::MessageContent::from(text);
        content.0.extend(
            self.record
                .images
                .values()
                .cloned()
                .map(|image| kraai_types::ContentPart::Image { image }),
        );
        Ok(content)
    }
}

impl RuntimeCore {
    pub(crate) async fn render_script_result(
        &self,
        completed: &CompletedScriptExecution,
        workspace: Option<&Path>,
    ) -> Result<ScriptResultOutput> {
        let files = OutputFiles::new(
            &self.config.script_output_dir(&completed.record.session_id),
            &completed.record.id,
        );
        let totals = completed.record.output_bytes;
        let (stdout_file, stderr_file) = tokio::join!(
            saved_output_file(files.stdout, &completed.output.stdout, totals.stdout),
            saved_output_file(files.stderr, &completed.output.stderr, totals.stderr),
        );
        let (stdout_file, stderr_file) = (stdout_file.as_deref(), stderr_file.as_deref());
        let output = completed.render_result(stdout_file, stderr_file)?;
        let abridged = match workspace {
            Some(workspace) => match self.abridge_rereads(completed, workspace).await {
                Ok(abridged) => abridged,
                Err(error) => {
                    tracing::warn!(execution_id = %completed.record.id, error = %format!("{error:#}"), "Unable to abridge reread files");
                    None
                }
            },
            None => None,
        };
        let abridged = match abridged {
            Some(abridged) => Some(kraai_types::AbridgedOutput {
                text: completed.render_text(
                    abridged.stdout.as_bytes(),
                    stdout_file,
                    stderr_file,
                    &abridged.notices,
                )?,
                references: abridged.references,
                reminder: abridged.reminder,
            }),
            None => None,
        };
        Ok(ScriptResultOutput { output, abridged })
    }

    async fn abridge_rereads(
        &self,
        completed: &CompletedScriptExecution,
        workspace: &Path,
    ) -> Result<Option<AbridgedStdout>> {
        if channel_needs_output_file(
            &completed.output.stdout,
            completed.record.output_bytes.stdout,
        ) {
            return Ok(None);
        }
        let Ok(stdout) = std::str::from_utf8(&completed.output.stdout) else {
            return Ok(None);
        };
        if !kraai_agent::could_contain_reread(stdout) {
            return Ok(None);
        }
        let source = self
            .execution_store
            .read_source(&completed.record.id)
            .await?;
        Ok(self
            .agent_manager
            .abridge_rereads(
                &completed.record,
                &String::from_utf8_lossy(&source),
                workspace,
                stdout,
            )
            .await?)
    }

    pub(crate) async fn prepare_script_execution(
        &self,
        request: &EffectiveScriptRequest,
    ) -> Result<ScriptExecutionRecord> {
        self.execution_store
            .create(NewScriptExecution {
                id: request.id.clone(),
                session_id: request.session_id.clone(),
                source_message_id: request.source_message_id.clone(),
                call_id: request.call_id.clone(),
                profile: request.profile.clone(),
                source: request.source.clone(),
                rewrites: request.rewrites.clone(),
                requested_capabilities: request.requested_capabilities.clone(),
                effective_capabilities: request.effective_capabilities.clone(),
                timeout: Some(request.timeout),
            })
            .await
            .with_context(|| format!("Failed to create execution record {}", request.id))
    }

    pub(crate) async fn execute_prepared_script(
        &self,
        request: EffectiveScriptRequest,
        cancellation: CancellationToken,
    ) -> Result<CompletedScriptExecution> {
        let execution_id = request.id.clone();
        let host = resolve_nushell_host(
            self.config.nushell_host_path.as_deref(),
            self.config.use_current_executable_as_nushell_host,
        );
        #[cfg(target_os = "linux")]
        let host = match host {
            Ok(host) if !request.effective_capabilities.is_unsandboxed() => {
                host.for_sandbox().await
            }
            host => host,
        };
        let host = match host {
            Ok(host) => host,
            Err(error) => {
                let record = self
                    .execution_store
                    .finish(
                        &execution_id,
                        ScriptExecutionCompletion {
                            status: ScriptExecutionStatus::HostUnavailable,
                            exit_code: None,
                            sandbox_denied: false,
                            sandbox_hint: None,
                            error: Some(format!("{error:#}")),
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                            output_bytes: Default::default(),
                        },
                    )
                    .await?;
                let output = self.execution_store.read_output(&execution_id).await?;
                return Ok(CompletedScriptExecution { record, output });
            }
        };
        self.execution_store
            .mark_running(&execution_id)
            .await
            .with_context(|| format!("Failed to mark execution {execution_id} running"))?;
        self.send_event(crate::Event::ScriptStarted {
            session_id: request.session_id.clone(),
            call_id: request.call_id.to_string(),
            timeout_millis: u64::try_from(request.timeout.as_millis()).unwrap_or(u64::MAX),
        });
        let (output_tx, output_rx) = tokio::sync::mpsc::unbounded_channel();
        let output_task = tokio::spawn(persist_output_events(
            self.execution_store.clone(),
            execution_id.clone(),
            output_rx,
        ));
        let sink = TailSink {
            events: self.event_tx.clone(),
            session_id: request.session_id.clone(),
            call_id: request.call_id.to_string(),
        };
        let (live_output, tail) = live_output_channel();

        let host_path = host.executable.display().to_string();
        let mut plan = ScriptExecutionPlan::new(
            execution_id.clone(),
            host.executable,
            request.source,
            request.workspace_root.clone(),
            request.effective_capabilities.clone(),
            request.timeout,
            OutputFiles::new(
                &self.config.script_output_dir(&request.session_id),
                &execution_id,
            ),
        );
        plan.host_arguments = host.arguments;
        plan.environment = request.environment;
        plan.isolated_environment = request.isolated_environment;
        plan.runtime_roots = request.runtime_roots;
        plan.denied_paths = self.config.script_denied_paths.clone();
        if !plan
            .runtime_roots
            .iter()
            .any(|root| plan.host_executable.starts_with(root))
        {
            plan.runtime_roots.push(plan.host_executable.clone());
        }
        plan.active_commands = request.profile.commands;
        plan.mcp = self.agent_manager.session_mcp(&request.session_id);
        plan.nushell_startup = request.profile.nushell_startup;
        plan.output_events = Some(output_tx);
        plan.live_output = Some(live_output);
        plan.image_attachment_handler = Arc::new(super::images::DurableImageAttachments {
            session_id: request.session_id.clone(),
            agent: self.agent_manager.clone(),
            execution_id: execution_id.clone(),
            images: self.image_store.clone(),
            executions: self.execution_store.clone(),
        });
        let barrier = self.sessions.barrier(&request.session_id);
        plan.state_effect_handler = Arc::new(DurableStateEffects {
            session_task: Arc::new(self.stream_tasks.session_token(&request.session_id)),
            execution_id: execution_id.clone(),
            session_id: request.session_id,
            workspace_root: request.workspace_root,
            effective_capabilities: request.effective_capabilities,
            store: self.context_state_store.clone(),
            barrier,
        });

        let execution = kraai_nushell_runtime::execute(plan, cancellation);
        tokio::pin!(execution);
        let execution = tokio::select! {
            biased;
            () = sink.forward(tail) => execution.await,
            result = &mut execution => result,
        };
        let output_persistence_error = output_task
            .await
            .map_err(|error| eyre!("output persistence task failed: {error}"))?
            .err();

        let completion = match execution {
            Ok(result) => completion_from_output(result, output_persistence_error),
            Err(error) => {
                let error = match error {
                    RuntimeError::Transport(message) => RuntimeError::Transport(format!(
                        "Nushell host at {host_path} failed its handshake: {message}. Rebuild both binaries with `just build`"
                    )),
                    error @ (RuntimeError::RequestChannel(_)
                    | RuntimeError::ChannelTask(_)
                    | RuntimeError::HostChannel(_)
                    | RuntimeError::Startup(_)
                    | RuntimeError::Sandbox(_)) => error,
                };
                let output = self.execution_store.read_output(&execution_id).await?;
                completion_from_runtime_error(error, output, output_persistence_error)
            }
        };
        let record = self
            .execution_store
            .finish(&execution_id, completion)
            .await
            .with_context(|| format!("Failed to finish execution {execution_id}"))?;
        let output = self.execution_store.read_output(&execution_id).await?;
        Ok(CompletedScriptExecution { record, output })
    }
}

const TAIL_INTERVAL: Duration = Duration::from_millis(100);

struct TailSink {
    events: RuntimeEventSender,
    session_id: SessionId,
    call_id: String,
}

fn output_stream(stream: OutputStream) -> ScriptOutputStream {
    match stream {
        OutputStream::Stdout => ScriptOutputStream::Stdout,
        OutputStream::Stderr => ScriptOutputStream::Stderr,
    }
}

fn live_output_channel() -> (LiveOutput, watch::Receiver<OutputTail>) {
    let (tx, rx) = watch::channel(OutputTail::default());
    let live_output = Box::new(move |stream, bytes: &[u8]| {
        for chunk in bytes.chunks(64 * 1024) {
            tx.send_modify(|tail| tail.push(output_stream(stream), chunk));
        }
    });
    (live_output, rx)
}

impl TailSink {
    async fn forward(self, mut tail: watch::Receiver<OutputTail>) {
        while tail.changed().await.is_ok() {
            let lines = tail.borrow_and_update().lines();
            self.events.send(crate::Event::ScriptOutputTail {
                session_id: self.session_id.clone(),
                call_id: self.call_id.clone(),
                lines,
            });
            tokio::time::sleep(TAIL_INTERVAL).await;
        }
    }
}

async fn persist_output_events(
    store: Arc<dyn kraai_persistence::ScriptExecutionStore>,
    execution_id: ScriptExecutionId,
    mut events: UnboundedReceiver<OutputEvent>,
) -> std::result::Result<(), String> {
    let chunk = |event: OutputEvent| (output_stream(event.stream), event.bytes);
    let mut first_error = None;
    while let Some(event) = events.recv().await {
        let mut batch = vec![chunk(event)];
        while let Ok(event) = events.try_recv() {
            batch.push(chunk(event));
        }
        if let Err(error) = store.append_output(&execution_id, batch).await
            && first_error.is_none()
        {
            first_error = Some(error.to_string());
        }
    }
    first_error.map_or(Ok(()), Err)
}

async fn saved_output_file(path: PathBuf, bytes: &[u8], total: u64) -> Option<PathBuf> {
    if !channel_needs_output_file(bytes, total) {
        return None;
    }
    tokio::fs::try_exists(&path)
        .await
        .unwrap_or(false)
        .then_some(path)
}

fn completion_from_output(
    result: kraai_nushell_runtime::ScriptExecutionResult,
    output_persistence_error: Option<String>,
) -> ScriptExecutionCompletion {
    let output = result.output;
    let status = if output_persistence_error.is_some() {
        ScriptExecutionStatus::RuntimeError
    } else {
        match output.termination {
            Termination::Exited { .. } => ScriptExecutionStatus::Completed,
            Termination::TimedOut => ScriptExecutionStatus::TimedOut,
            Termination::Cancelled => ScriptExecutionStatus::Cancelled,
        }
    };
    let exit_code = match output.termination {
        Termination::Exited { code } => code,
        Termination::TimedOut | Termination::Cancelled => None,
    };
    ScriptExecutionCompletion {
        status,
        exit_code,
        sandbox_denied: output.sandbox_denied,
        sandbox_hint: result.sandbox_hint,
        error: output_persistence_error
            .map(|error| format!("Failed to persist live script output: {error}")),
        stdout: output.stdout,
        stderr: output.stderr,
        output_bytes: result.output_bytes,
    }
}

fn completion_from_runtime_error(
    error: RuntimeError,
    output: PersistedScriptOutput,
    output_persistence_error: Option<String>,
) -> ScriptExecutionCompletion {
    let status = match &error {
        RuntimeError::Sandbox(SandboxError::SandboxUnavailable(_)) => {
            ScriptExecutionStatus::SandboxUnavailable
        }
        RuntimeError::Transport(_) | RuntimeError::Sandbox(SandboxError::Spawn { .. }) => {
            ScriptExecutionStatus::HostUnavailable
        }
        RuntimeError::Startup(_)
        | RuntimeError::Sandbox(
            SandboxError::ExecutableMustBeAbsolute
            | SandboxError::ExecutableNotVisible(_)
            | SandboxError::InvalidTimeout
            | SandboxError::WorkspaceReadRequired
            | SandboxError::MissingWorkspace(_)
            | SandboxError::InvalidRuntimeRoot(_)
            | SandboxError::PrivateTemp(_),
        ) => ScriptExecutionStatus::FailedToStart,
        RuntimeError::RequestChannel(_)
        | RuntimeError::ChannelTask(_)
        | RuntimeError::HostChannel(_)
        | RuntimeError::Sandbox(SandboxError::Wait(_)) => ScriptExecutionStatus::RuntimeError,
    };
    let mut diagnostic = error.to_string();
    if let Some(output_error) = output_persistence_error {
        diagnostic.push_str("; failed to persist live output: ");
        diagnostic.push_str(&output_error);
    }
    ScriptExecutionCompletion {
        status,
        exit_code: None,
        sandbox_denied: false,
        sandbox_hint: None,
        error: Some(diagnostic),
        stdout: output.stdout,
        stderr: output.stderr,
        output_bytes: Default::default(),
    }
}

#[cfg(test)]
mod tests;
