// Clippy only applies its allow-*-in-tests settings to helpers under a `cfg(test)` ancestor.
#![cfg(test)]

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kraai_execution_types::{
    NushellStartup, OpenedFilesOperation, SandboxCapabilities, SandboxCapability,
    StateEffectRequest,
};
use kraai_nushell_runtime::{RuntimeError, ScriptExecutionPlan, StateEffectHandler, execute};
use kraai_sandbox::Termination;
use kraai_test_support::{HANG_TIMEOUT, hang_guard};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

fn host_executable() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_kraai-nushell-host"))
}

struct TestWorkspace(PathBuf);

impl TestWorkspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("kraai-nu-host-{}", Ulid::generate()));
        std::fs::create_dir(&path)
            .unwrap_or_else(|error| panic!("unable to create test workspace: {error}"));
        Self(
            path.canonicalize()
                .unwrap_or_else(|error| panic!("unable to resolve test workspace: {error}")),
        )
    }
}

impl Drop for TestWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn plan(source: impl Into<Vec<u8>>, workspace: &TestWorkspace) -> ScriptExecutionPlan {
    let capabilities = SandboxCapabilities::new([SandboxCapability::NoSandbox]);
    let execution_id = kraai_execution_types::ScriptExecutionId::new(Ulid::generate());
    let output_files = kraai_nushell_runtime::OutputFiles::new(&workspace.0, &execution_id);
    let mut plan = ScriptExecutionPlan::new(
        execution_id,
        host_executable(),
        source.into(),
        workspace.0.clone(),
        capabilities,
        HANG_TIMEOUT * 2,
        output_files,
    );
    plan.startup_timeout = HANG_TIMEOUT * 2;
    plan.environment
        .insert(String::from("TERM"), String::from("dumb"));
    plan
}

#[cfg(target_os = "linux")]
fn inherited_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| String::from("/usr/bin:/bin"))
}

#[derive(Default)]
struct RecordingEffects {
    requests: Mutex<Vec<StateEffectRequest>>,
}

impl StateEffectHandler for RecordingEffects {
    fn apply<'a>(
        &'a self,
        request: &'a StateEffectRequest,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            self.requests
                .lock()
                .map_err(|error| format!("recording lock failed: {error}"))?
                .push(request.clone());
            Ok(())
        })
    }
}

struct StalledEffects {
    entered: CancellationToken,
    dropped: CancellationToken,
}

impl StateEffectHandler for StalledEffects {
    fn apply<'a>(
        &'a self,
        _request: &'a StateEffectRequest,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let _dropped = self.dropped.clone().drop_guard();
            self.entered.cancel();
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn dropping_execution_cancels_an_in_progress_state_effect() {
    let workspace = TestWorkspace::new();
    std::fs::write(workspace.0.join("fixture.txt"), "fixture").unwrap();
    let entered = CancellationToken::new();
    let dropped = CancellationToken::new();
    let mut plan = plan(b"kraai-open-files fixture.txt".to_vec(), &workspace);
    plan.active_commands.push(String::from("kraai-open-files"));
    plan.state_effect_handler = Arc::new(StalledEffects {
        entered: entered.clone(),
        dropped: dropped.clone(),
    });
    let mut execution = Box::pin(execute(plan, CancellationToken::new()));
    tokio::select! {
        result = &mut execution => {
            panic!("execution stopped before entering the state effect: {result:?}");
        }
        entered = hang_guard(entered.cancelled()) => entered.unwrap(),
    }

    drop(execution);
    hang_guard(dropped.cancelled()).await.unwrap();
}

fn kill_host(workspace: &TestWorkspace) {
    let pids: Vec<u32> =
        serde_json::from_str(&std::fs::read_to_string(workspace.0.join("host.pid")).unwrap())
            .unwrap();
    let [pid] = pids[..] else {
        panic!("expected one host process, found {pids:?}");
    };
    #[cfg(unix)]
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
}

async fn stalled_effect_after_host_death(cancel: bool) {
    let workspace = TestWorkspace::new();
    std::fs::write(workspace.0.join("fixture.txt"), "fixture").unwrap();
    let entered = CancellationToken::new();
    let dropped = CancellationToken::new();
    let mut plan = plan(
        "print 'before effect'; print --stderr 'effect pending'; \
         ps --long | where ppid == ($env.KRAAI_TEST_AGENT_PID | into int) \
         and ($it.cwd | default '' | path basename) == ($env.PWD | path basename) \
         | get pid | to json | save host.pid; kraai-open-files fixture.txt",
        &workspace,
    );
    plan.environment.insert(
        String::from("KRAAI_TEST_AGENT_PID"),
        std::process::id().to_string(),
    );
    let timeout_gate = (!cancel).then(|| {
        plan.timeout = Duration::from_secs(3);
        let (output_events, output) = tokio::sync::mpsc::unbounded_channel();
        let (start_timeout, execution_started) = tokio::sync::oneshot::channel();
        plan.output_events = Some(output_events);
        plan.execution_started = Some(execution_started);
        (output, start_timeout)
    });
    plan.active_commands.push(String::from("kraai-open-files"));
    plan.state_effect_handler = Arc::new(StalledEffects {
        entered: entered.clone(),
        dropped: dropped.clone(),
    });
    let cancellation = CancellationToken::new();
    let mut execution = Box::pin(execute(plan, cancellation.clone()));
    tokio::select! {
        result = &mut execution => {
            panic!("execution stopped before entering the state effect: {result:?}");
        }
        entered = hang_guard(entered.cancelled()) => entered.unwrap(),
    }
    kill_host(&workspace);
    match timeout_gate {
        None => cancellation.cancel(),
        Some((mut output, start_timeout)) => {
            let host_exited = async { while output.recv().await.is_some() {} };
            tokio::select! {
                result = &mut execution => {
                    panic!("execution stopped before its timeout started: {result:?}");
                }
                exited = hang_guard(host_exited) => exited.unwrap(),
            }
            start_timeout
                .send(tokio::time::Instant::now())
                .expect("execution stopped waiting for its timeout to start");
        }
    }
    let completed = hang_guard(&mut execution).await;
    drop(execution);
    hang_guard(dropped.cancelled()).await.unwrap();
    let result = completed
        .expect("execution ignored script timeout after host exit")
        .unwrap();
    assert_eq!(
        result.output.termination,
        if cancel {
            Termination::Cancelled
        } else {
            Termination::TimedOut
        }
    );
    assert_eq!(result.output.stdout, b"before effect\n");
    assert_eq!(result.output.stderr, b"effect pending\n");
}

#[tokio::test]
async fn script_timeout_still_bounds_effect_completion_after_host_death() {
    stalled_effect_after_host_death(false).await;
}

#[tokio::test]
async fn cancellation_drops_a_pending_state_effect() {
    stalled_effect_after_host_death(true).await
}

#[tokio::test]
async fn completed_state_effects_preserve_the_host_exit_status() {
    for exit_code in [0, 7] {
        let workspace = TestWorkspace::new();
        std::fs::write(workspace.0.join("fixture.txt"), "fixture").unwrap();
        let effects = Arc::new(RecordingEffects::default());
        let mut plan = plan(
            format!(
                "kraai-open-files fixture.txt | ignore; print 'after effect'; exit {exit_code}"
            )
            .into_bytes(),
            &workspace,
        );
        plan.active_commands.push(String::from("kraai-open-files"));
        plan.state_effect_handler = effects.clone();

        let result = execute(plan, CancellationToken::new()).await.unwrap();
        assert_eq!(
            result.output.termination,
            Termination::Exited {
                code: Some(exit_code)
            }
        );
        assert_eq!(result.output.stdout, b"after effect\n");
        assert!(result.output.stderr.is_empty());
        assert_eq!(effects.requests.lock().expect("recording lock").len(), 1);
    }
}

#[tokio::test]
async fn executes_structured_nushell_through_the_private_transport() {
    let workspace = TestWorkspace::new();
    let result = execute(
        plan(
            b"[1 2 3] | each {|number| $number * 2 } | to json --raw".to_vec(),
            &workspace,
        ),
        CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|error| panic!("host execution failed: {error}"));

    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(0) },
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&result.output.stdout),
        String::from_utf8_lossy(&result.output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&result.output.stdout), "[2,4,6]\n");
    assert!(result.output.stderr.is_empty());
}

#[tokio::test]
async fn timeout_after_a_successful_handshake_remains_a_script_timeout() {
    let workspace = TestWorkspace::new();
    let mut execution = plan(b"sleep 1hr".to_vec(), &workspace);
    execution.timeout = Duration::from_secs(1);
    let result = execute(execution, CancellationToken::new())
        .await
        .expect("a running script timing out is not a host failure");
    assert_eq!(result.output.termination, Termination::TimedOut);
}

#[cfg(unix)]
#[tokio::test]
async fn sandboxed_host_accepts_a_workspace_symlink_alias() {
    let workspace = TestWorkspace::new();
    let aliases = TestWorkspace::new();
    let alias = aliases.0.join("workspace");
    std::os::unix::fs::symlink(&workspace.0, &alias).expect("create workspace alias");
    for capability in [
        SandboxCapability::WorkspaceRead,
        SandboxCapability::WorkspaceWrite,
    ] {
        let mut execution = plan(b"$env.PWD".to_vec(), &workspace);
        execution.workspace_root = alias.clone();
        execution.capabilities = SandboxCapabilities::new([capability]);
        execution.runtime_roots = sandbox_runtime_roots(host_executable());
        let result = execute(execution, CancellationToken::new())
            .await
            .expect("launch aliased workspace");
        assert_eq!(
            result.output.termination,
            Termination::Exited { code: Some(0) },
            "{}",
            String::from_utf8_lossy(&result.output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&result.output.stdout).trim(),
            workspace.0.to_string_lossy()
        );
    }
}

#[tokio::test]
async fn a_host_that_exits_without_connecting_fails_without_waiting_forever() {
    let workspace = TestWorkspace::new();
    let mut execution = plan(b"'unreachable'".to_vec(), &workspace);
    execution
        .host_arguments
        .push("--invalid-host-argument".into());

    let result = hang_guard(execute(execution, CancellationToken::new()))
        .await
        .expect("execution should not hang");
    assert!(
        matches!(&result, Err(RuntimeError::Transport(_))),
        "unexpected execution result: {result:?}"
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn transport_descriptor_is_closed_before_external_commands_can_run() {
    let workspace = TestWorkspace::new();
    let mut execution = plan(
        br#"^sh -c 'test ! -e /dev/fd/20 && printf "closed\n"'"#.to_vec(),
        &workspace,
    );
    execution
        .environment
        .insert(String::from("PATH"), inherited_path());
    let result = execute(execution, CancellationToken::new())
        .await
        .unwrap_or_else(|error| panic!("host execution failed: {error}"));

    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(0) }
    );
    assert_eq!(String::from_utf8_lossy(&result.output.stdout), "closed\n");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sandbox_runtime_roots(host: PathBuf) -> Vec<PathBuf> {
    let mut roots = vec![host];
    let nix_store = PathBuf::from("/nix/store");
    if nix_store.exists() {
        roots.push(nix_store);
    }
    roots
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn private_transport_crosses_the_sandbox_boundary() {
    let workspace = TestWorkspace::new();
    let mut execution = plan(
        b"{transport: private, engine: embedded} | to json --raw".to_vec(),
        &workspace,
    );
    execution.capabilities = SandboxCapabilities::new([SandboxCapability::WorkspaceRead]);
    execution.runtime_roots = sandbox_runtime_roots(host_executable());

    let result = match execute(execution, CancellationToken::new()).await {
        Ok(result) => result,
        #[cfg(target_os = "linux")]
        Err(RuntimeError::Sandbox(kraai_sandbox::SandboxError::SandboxUnavailable(_))) => return,
        Err(error) => panic!("sandboxed host execution failed: {error}"),
    };
    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(0) },
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&result.output.stdout),
        String::from_utf8_lossy(&result.output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&result.output.stdout),
        "{\"transport\":\"private\",\"engine\":\"embedded\"}\n"
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn network_scripts_cannot_reach_host_unix_sockets() {
    use std::io::{Read, Write};

    let workspace = TestWorkspace::new();
    let socket_dir = TestWorkspace::new();
    let socket = socket_dir.0.join("host.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("host socket");
    let server = std::thread::spawn(move || {
        let mut served = 0;
        while let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0; 1024];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nreached",
            );
            served += 1;
            if served == 1 {
                break;
            }
        }
        served
    });
    let script = format!(
        "try {{ http get --unix-socket '{}' http://localhost/ }} catch {{ 'blocked' }}",
        socket.display()
    );

    let mut sandboxed = plan(script.clone().into_bytes(), &workspace);
    sandboxed.capabilities = SandboxCapabilities::new([
        SandboxCapability::WorkspaceRead,
        SandboxCapability::HostRead,
        SandboxCapability::Network,
    ]);
    sandboxed.runtime_roots = sandbox_runtime_roots(host_executable());
    let result = match execute(sandboxed, CancellationToken::new()).await {
        Ok(result) => result,
        Err(RuntimeError::Sandbox(kraai_sandbox::SandboxError::SandboxUnavailable(_))) => return,
        Err(error) => panic!("sandboxed host execution failed: {error}"),
    };
    assert_eq!(
        String::from_utf8_lossy(&result.output.stdout),
        "blocked\n",
        "stderr: {}",
        String::from_utf8_lossy(&result.output.stderr)
    );

    let result = execute(
        plan(script.into_bytes(), &workspace),
        CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|error| panic!("unsandboxed host execution failed: {error}"));
    assert_eq!(String::from_utf8_lossy(&result.output.stdout), "reached\n");
    assert_eq!(server.join().expect("socket server"), 1);
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn native_commands_remain_registered_when_the_sandbox_denies_the_operation() {
    let workspace = TestWorkspace::new();
    let mut execution = plan(
        b"kraai-edit-file denied.txt --create --contents 'denied'".to_vec(),
        &workspace,
    );
    execution.capabilities = SandboxCapabilities::new([SandboxCapability::WorkspaceRead]);
    execution.active_commands = vec![String::from("kraai-edit-file")];
    execution.runtime_roots = sandbox_runtime_roots(host_executable());

    let result = match execute(execution, CancellationToken::new()).await {
        Ok(result) => result,
        #[cfg(target_os = "linux")]
        Err(RuntimeError::Sandbox(kraai_sandbox::SandboxError::SandboxUnavailable(_))) => return,
        Err(error) => panic!("sandboxed host execution failed: {error}"),
    };
    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(1) },
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&result.output.stdout),
        String::from_utf8_lossy(&result.output.stderr)
    );
    let stderr = String::from_utf8_lossy(&result.output.stderr);
    assert!(stderr.contains("Unable to create file"), "stderr: {stderr}");
    assert!(!stderr.contains("invalid active command set"));
    assert!(!workspace.0.join("denied.txt").exists());
}

#[tokio::test]
async fn native_open_files_waits_for_an_authenticated_state_effect_ack() {
    let workspace = TestWorkspace::new();
    std::fs::write(workspace.0.join("notes.txt"), "fresh context")
        .unwrap_or_else(|error| panic!("unable to write fixture: {error}"));
    let effects = Arc::new(RecordingEffects::default());
    let mut execution = plan(
        b"kraai-open-files notes.txt | to json --raw".to_vec(),
        &workspace,
    );
    execution.active_commands = vec![String::from("kraai-open-files")];
    execution.state_effect_handler = effects.clone();

    let result = execute(execution, CancellationToken::new())
        .await
        .unwrap_or_else(|error| panic!("host execution failed: {error}"));
    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(0) }
    );
    let output: serde_json::Value = serde_json::from_slice(&result.output.stdout)
        .unwrap_or_else(|error| panic!("invalid command output: {error}"));
    assert_eq!(output["success"], true);
    assert_eq!(
        output["paths"][0],
        workspace.0.join("notes.txt").display().to_string()
    );

    let requests = effects
        .requests
        .lock()
        .unwrap_or_else(|error| panic!("recording lock failed: {error}"));
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].command_id, "kraai-open-files");
    assert_eq!(requests[0].deltas.len(), 1);
    assert_eq!(requests[0].deltas[0].namespace, "opened_files");
    assert_eq!(requests[0].deltas[0].operation, "open");
    drop(requests);
}

#[tokio::test]
async fn stateful_commands_ack_each_completed_effect_in_script_order() {
    let workspace = TestWorkspace::new();
    std::fs::write(workspace.0.join("notes.txt"), "fresh context")
        .unwrap_or_else(|error| panic!("unable to write fixture: {error}"));
    let effects = Arc::new(RecordingEffects::default());
    let mut execution = plan(
        b"kraai-open-files notes.txt; kraai-close-files notes.txt".to_vec(),
        &workspace,
    );
    execution.active_commands = vec![
        String::from("kraai-open-files"),
        String::from("kraai-close-files"),
    ];
    execution.state_effect_handler = effects.clone();

    let result = execute(execution, CancellationToken::new())
        .await
        .unwrap_or_else(|error| panic!("host execution failed: {error}"));
    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(0) }
    );
    let requests = effects
        .requests
        .lock()
        .unwrap_or_else(|error| panic!("recording lock failed: {error}"));
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].deltas[0].operation, "open");
    assert_eq!(requests[1].deltas[0].operation, "close");
    drop(requests);
}

#[cfg(windows)]
#[tokio::test]
async fn inherited_pipe_delivers_authenticated_effects_without_network_access() {
    let workspace = TestWorkspace::new();
    std::fs::write(workspace.0.join("notes.txt"), "sandboxed context")
        .unwrap_or_else(|error| panic!("unable to write fixture: {error}"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap_or_else(|error| panic!("unable to bind network fixture: {error}"));
    listener
        .set_nonblocking(true)
        .unwrap_or_else(|error| panic!("unable to configure network fixture: {error}"));
    let address = listener
        .local_addr()
        .unwrap_or_else(|error| panic!("unable to get network fixture address: {error}"));
    let effects = Arc::new(RecordingEffects::default());
    let mut execution = plan(
        format!(
            "kraai-open-files notes.txt | ignore; \
             try {{ http get --max-time 1sec http://{address}{} | ignore }} catch {{ ignore }}; \
             'effect-acknowledged'",
            kraai_test_support::http::PATH
        )
        .into_bytes(),
        &workspace,
    );
    execution.capabilities = SandboxCapabilities::new([SandboxCapability::WorkspaceRead]);
    let runtime = TestWorkspace::new();
    let host = runtime.0.join("kraai-nushell-host.exe");
    std::fs::copy(host_executable(), &host).expect("copy host without Cargo's hard links");
    execution.host_executable = host.clone();
    execution.runtime_roots.push(host);
    execution.active_commands = vec![String::from("kraai-open-files")];
    execution.state_effect_handler = effects.clone();

    let result = execute(execution, CancellationToken::new())
        .await
        .unwrap_or_else(|error| panic!("sandboxed host execution failed: {error}"));
    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(0) },
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&result.output.stdout),
        String::from_utf8_lossy(&result.output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&result.output.stdout),
        "effect-acknowledged\n"
    );
    assert!(
        !kraai_test_support::http::received(&listener, kraai_test_support::http::PATH)
            .expect("read network fixture")
    );
    let requests = effects
        .requests
        .lock()
        .unwrap_or_else(|error| panic!("recording lock failed: {error}"));
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].command_id, "kraai-open-files");
    drop(requests);
}

mod web_search;
mod written_files;

mod mcp;

mod images;

mod standard_nushell;
mod startup;

mod http;

mod output;

mod edit_examples;

#[cfg(unix)]
mod exit_status;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod sandbox_hints;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod transport;

mod parent_death;
