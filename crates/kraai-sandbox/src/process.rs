#[cfg(not(windows))]
use std::process::Stdio;

#[cfg(unix)]
mod process_group;
use tokio::io::{AsyncRead, AsyncReadExt};
#[cfg(not(windows))]
use tokio::process::Command;
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

use crate::config::{LaunchPlan, PreparedCommand};
use crate::config_guard::ConfigGuard;
use crate::error::SandboxError;
use crate::output::{ExecutionOutput, OutputEvent, OutputStream, Termination};
use crate::output_capture::OutputCapture;
use crate::platform::prepare_command;

pub async fn run(
    mut plan: LaunchPlan,
    cancellation: CancellationToken,
) -> Result<ExecutionOutput, SandboxError> {
    let timeout = plan.timeout;
    let process_spawned = plan.process_spawned.take();
    let execution_started = plan.execution_started.take();
    let config_guard = ConfigGuard::applies_to(&plan.capabilities)
        .then(|| ConfigGuard::capture(&plan.workspace_root))
        .transpose()?;
    let mut command = prepare_command(plan).await?;
    let output = spawn_and_wait(
        &mut command,
        timeout,
        cancellation,
        process_spawned,
        execution_started,
    )
    .await;
    // Restore even when processes outlived termination, because the next run would otherwise
    // capture the change as the original.
    #[cfg(target_os = "macos")]
    let terminated = match command.run_marker.take() {
        Some(run_marker) => crate::platform::macos::members::terminate(run_marker).await,
        None => Ok(()),
    };
    #[cfg(windows)]
    let cleanup = command.cleanup().await;
    let undone = match config_guard {
        Some(config_guard) => tokio::task::spawn_blocking(move || config_guard.restore())
            .await
            .map_err(|error| {
                SandboxError::Wait(format!("configuration guard failed: {error}"))
            })??,
        None => false,
    };
    #[cfg(target_os = "macos")]
    terminated?;
    #[cfg(windows)]
    cleanup?;
    output.map(|mut output| {
        output.protected_entries_undone = undone;
        output
    })
}

async fn spawn_and_wait(
    command: &mut PreparedCommand,
    timeout: std::time::Duration,
    cancellation: CancellationToken,
    process_spawned: Option<tokio::sync::oneshot::Sender<tokio::time::Instant>>,
    execution_started: Option<tokio::sync::oneshot::Receiver<tokio::time::Instant>>,
) -> Result<ExecutionOutput, SandboxError> {
    let sandboxed = command.sandboxed;
    let output_events = command.output_events.take();
    let mut child = spawn(command)?;
    if let Some(process_spawned) = process_spawned {
        let _ = process_spawned.send(tokio::time::Instant::now());
    }
    let _private_temp = &command.private_temp;
    #[cfg(unix)]
    let mut process_group = process_group::ProcessGroup::new(child.id())?;
    #[cfg(target_os = "macos")]
    process_group.track_run(command.run_marker.clone());
    #[cfg(not(unix))]
    let mut process_group = ();
    let stdout = child.stdout.take().ok_or_else(|| {
        SandboxError::Wait(String::from(
            "spawned process did not provide a stdout pipe",
        ))
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        SandboxError::Wait(String::from(
            "spawned process did not provide a stderr pipe",
        ))
    })?;
    let stop_output = CancellationToken::new();
    let _output_guard = stop_output.clone().drop_guard();
    let mut stdout_task = tokio::spawn(read_output(
        stdout,
        OutputStream::Stdout,
        output_events.clone(),
        stop_output.clone(),
    ));
    let mut stderr_task = tokio::spawn(read_output(
        stderr,
        OutputStream::Stderr,
        output_events,
        stop_output.clone(),
    ));

    let timeout_start = tokio::time::Instant::now();
    let deadline = async move {
        let started = match execution_started {
            Some(started) => match started.await {
                Ok(started) => started,
                Err(_closed) => return std::future::pending::<()>().await,
            },
            None => timeout_start,
        };
        match started.checked_add(timeout) {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(deadline);
    let mut termination = tokio::select! {
        status = child.wait() => {
            let status = status.map_err(|error| SandboxError::Wait(error.to_string()))?;
            #[cfg(unix)]
            process_group.kill()?;
            #[cfg(target_os = "macos")]
            process_group.kill_detached().await?;
            Termination::Exited { code: status.code() }
        }
        () = &mut deadline => {
            terminate_process_tree(&mut child, &mut process_group).await?;
            Termination::TimedOut
        }
        () = cancellation.cancelled() => {
            terminate_process_tree(&mut child, &mut process_group).await?;
            Termination::Cancelled
        }
    };

    let outputs = join_outputs(&mut stdout_task, &mut stderr_task);
    tokio::pin!(outputs);
    let outputs = if matches!(termination, Termination::Exited { .. }) {
        tokio::select! {
            outputs = &mut outputs => outputs,
            () = &mut deadline => {
                terminate_process_tree(&mut child, &mut process_group).await?;
                termination = Termination::TimedOut;
                finish_outputs(&mut outputs, &stop_output).await
            }
            () = cancellation.cancelled() => {
                terminate_process_tree(&mut child, &mut process_group).await?;
                termination = Termination::Cancelled;
                finish_outputs(&mut outputs, &stop_output).await
            }
        }
    } else {
        finish_outputs(&mut outputs, &stop_output).await
    }?;
    let (stdout, stderr) = outputs;
    let exit_code = match termination {
        Termination::Exited { code } => code,
        Termination::TimedOut | Termination::Cancelled => None,
    };
    let sandbox_denied = sandboxed && is_likely_sandbox_denied(exit_code, &stdout, &stderr);

    Ok(ExecutionOutput {
        termination,
        stdout,
        stderr,
        sandbox_denied,
        protected_entries_undone: false,
    })
}

#[cfg(windows)]
use crate::platform::windows::process::spawn;

#[cfg(not(windows))]
fn spawn(command: &mut PreparedCommand) -> Result<tokio::process::Child, SandboxError> {
    let stdin = {
        #[cfg(target_os = "linux")]
        {
            command
                .seccomp_filter
                .take()
                .map_or_else(Stdio::null, Stdio::from)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Stdio::null()
        }
    };
    #[cfg(target_os = "macos")]
    let guarded_run = command
        .process_guard
        .as_ref()
        .zip(command.run_marker.as_deref());
    #[cfg(not(target_os = "macos"))]
    let guarded_run: Option<(&crate::ProcessGuard, &str)> = None;
    let mut process = match guarded_run {
        Some((guard, run_marker)) => guard.launch(
            command.executable.as_os_str(),
            &command.args,
            Some(run_marker),
        ),
        None => {
            let mut process = Command::new(&command.executable);
            process.args(&command.args);
            process
        }
    };
    // sandbox-exec drops loader variables, so the guard outside the sandbox must not see them.
    let environment = command.environment.iter().filter(|(name, _)| {
        guarded_run.is_none() || !name.as_encoded_bytes().starts_with(b"DYLD_")
    });
    process
        .current_dir(&command.cwd)
        .env_clear()
        .envs(environment)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_process_tree(&mut process)?;
    process.spawn().map_err(|error| SandboxError::Spawn {
        executable: command.executable.to_string_lossy().into_owned(),
        message: error.to_string(),
    })
}

#[cfg(windows)]
async fn terminate_process_tree(
    child: &mut crate::platform::windows::process::Child,
    _process_group: &mut (),
) -> Result<(), SandboxError> {
    child.terminate().await
}

async fn read_output(
    mut reader: impl AsyncRead + Unpin,
    stream: OutputStream,
    events: Option<Sender<OutputEvent>>,
    cancellation: CancellationToken,
) -> std::io::Result<Vec<u8>> {
    let mut captured = OutputCapture::new();
    let mut buffer = vec![0_u8; 16 * 1024];
    loop {
        let read = tokio::select! {
            biased;
            () = cancellation.cancelled() => break,
            read = reader.read(&mut buffer) => read?,
        };
        if read == 0 {
            break;
        }
        let bytes = buffer.get(..read).unwrap_or(&buffer);
        captured.push(bytes);
        if let Some(events) = &events {
            let event = OutputEvent {
                stream,
                bytes: bytes.to_vec(),
            };
            tokio::select! {
                biased;
                () = cancellation.cancelled() => break,
                _sent = events.send(event) => {}
            }
        }
    }
    Ok(captured.into_bytes())
}

async fn finish_outputs(
    outputs: impl Future<Output = Result<(Vec<u8>, Vec<u8>), SandboxError>>,
    stop_output: &CancellationToken,
) -> Result<(Vec<u8>, Vec<u8>), SandboxError> {
    tokio::pin!(outputs);
    tokio::select! {
        output = &mut outputs => output,
        () = tokio::time::sleep(std::time::Duration::from_millis(100)) => {
            stop_output.cancel();
            outputs.await
        }
    }
}

async fn join_outputs(
    stdout: &mut tokio::task::JoinHandle<std::io::Result<Vec<u8>>>,
    stderr: &mut tokio::task::JoinHandle<std::io::Result<Vec<u8>>>,
) -> Result<(Vec<u8>, Vec<u8>), SandboxError> {
    let stdout = (&mut *stdout)
        .await
        .map_err(|error| SandboxError::Wait(error.to_string()))?
        .map_err(|error| SandboxError::Wait(error.to_string()))?;
    let stderr = (&mut *stderr)
        .await
        .map_err(|error| SandboxError::Wait(error.to_string()))?
        .map_err(|error| SandboxError::Wait(error.to_string()))?;
    Ok((stdout, stderr))
}

#[cfg(unix)]
fn configure_process_tree(process: &mut Command) -> Result<(), SandboxError> {
    use std::os::unix::process::CommandExt;

    process.as_std_mut().process_group(0);
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn configure_process_tree(_process: &mut Command) -> Result<(), SandboxError> {
    Ok(())
}

#[cfg(unix)]
async fn terminate_process_tree(
    child: &mut tokio::process::Child,
    process_group: &mut process_group::ProcessGroup,
) -> Result<(), SandboxError> {
    if let Err(error) = process_group.kill() {
        // Darwin refuses to signal a group whose only member is the leader while it exits and
        // until it is reaped. Reaping it lets any remaining members be signalled.
        let _ = child.start_kill();
        match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
            Ok(Ok(_)) => process_group.kill()?,
            Ok(Err(error)) => return Err(SandboxError::Wait(error.to_string())),
            Err(_) => return Err(error),
        }
    }
    child
        .kill()
        .await
        .map_err(|error| SandboxError::Wait(error.to_string()))?;
    #[cfg(target_os = "macos")]
    process_group.kill_detached().await?;
    Ok(())
}

#[cfg(not(any(unix, windows)))]
async fn terminate_process_tree(
    child: &mut tokio::process::Child,
    _process_group: &mut (),
) -> Result<(), SandboxError> {
    child
        .kill()
        .await
        .map_err(|error| SandboxError::Wait(error.to_string()))?;
    child
        .wait()
        .await
        .map_err(|error| SandboxError::Wait(error.to_string()))?;
    Ok(())
}

pub(crate) fn is_likely_sandbox_denied(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> bool {
    if exit_code == Some(0) {
        return false;
    }

    const SANDBOX_DENIED_KEYWORDS: [&str; 5] = [
        "read-only file",
        "operation not permitted",
        "access is denied",
        "network unreachable",
        "network is unreachable",
    ];

    [stdout, stderr].into_iter().any(|section| {
        let lower = String::from_utf8_lossy(section).to_lowercase();
        SANDBOX_DENIED_KEYWORDS
            .iter()
            .any(|keyword| lower.contains(keyword))
    })
}
