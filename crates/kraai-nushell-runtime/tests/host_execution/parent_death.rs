use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use kraai_mcp::{McpConfig, McpManager, ServerConfig, TransportConfig};
use kraai_sandbox::ProcessGuard;

use super::*;

const AGENT: &str = "KRAAI_TEST_PARENT_DEATH_AGENT";
const MCP_AGENT: &str = "KRAAI_TEST_PARENT_DEATH_MCP_AGENT";
const INTERMEDIATE: &str = "KRAAI_TEST_PARENT_DEATH_INTERMEDIATE";
const DESCENDANT: &str = "KRAAI_TEST_PARENT_DEATH_DESCENDANT";
const DETACHED: &str = "KRAAI_TEST_PARENT_DEATH_DETACHED";
const CAPABILITY: &str = "KRAAI_TEST_PARENT_DEATH_CAPABILITY";
const EXECUTABLE: &str = "KRAAI_TEST_PARENT_DEATH_EXECUTABLE";

#[tokio::test]
async fn parent_death_agent() {
    let Some(workspace) = std::env::var_os(AGENT).map(PathBuf::from) else {
        return;
    };
    let capability = match std::env::var(CAPABILITY).as_deref() {
        Ok("workspace-write") => SandboxCapability::WorkspaceWrite,
        _ => SandboxCapability::NoSandbox,
    };
    let test_executable = std::env::current_exe().expect("test executable");
    let source =
        format!("^$env.{EXECUTABLE} --exact parent_death::parent_death_intermediate --nocapture");
    let execution_id = kraai_execution_types::ScriptExecutionId::new(Ulid::generate());
    let output_files = kraai_nushell_runtime::OutputFiles::new(&workspace, &execution_id);
    let mut execution = ScriptExecutionPlan::new(
        execution_id,
        host_executable(),
        source.into_bytes(),
        workspace.clone(),
        SandboxCapabilities::new([capability]),
        HANG_TIMEOUT * 4,
        output_files,
    );
    execution.startup_timeout = HANG_TIMEOUT * 2;
    execution
        .environment
        .insert(String::from(INTERMEDIATE), workspace.display().to_string());
    execution.environment.insert(
        String::from(EXECUTABLE),
        test_executable.display().to_string(),
    );
    if let Ok(detached) = std::env::var(DETACHED) {
        execution
            .environment
            .insert(String::from(DETACHED), detached);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if capability != SandboxCapability::NoSandbox {
        execution.runtime_roots = sandbox_runtime_roots(host_executable());
        execution.runtime_roots.push(
            test_executable
                .parent()
                .expect("test executable directory")
                .to_path_buf(),
        );
    }
    let result = execute(execution, CancellationToken::new()).await;
    #[cfg(target_os = "linux")]
    if let Err(RuntimeError::Sandbox(kraai_sandbox::SandboxError::SandboxUnavailable(_))) = result {
        std::fs::write(workspace.join("sandbox-unavailable"), "").expect("record unavailable");
        return;
    }
    panic!("the script finished while its agent should have been killed: {result:?}");
}

#[tokio::test]
async fn parent_death_mcp_agent() {
    let Some(workspace) = std::env::var_os(MCP_AGENT).map(PathBuf::from) else {
        return;
    };
    let test_executable = std::env::current_exe().expect("test executable");
    let server = ServerConfig {
        startup_timeout_secs: (HANG_TIMEOUT * 4).as_secs(),
        ..ServerConfig::new(TransportConfig::Stdio {
            command: test_executable.display().to_string(),
            args: [
                "--exact",
                "parent_death::parent_death_intermediate",
                "--nocapture",
            ]
            .map(String::from)
            .into(),
            env: [(String::from(INTERMEDIATE), workspace.display().to_string())].into(),
            cwd: Some(workspace.clone()),
        })
    };
    let config = McpConfig {
        servers: [(String::from("server"), server)].into(),
        ..McpConfig::default()
    };
    let storage = workspace.join("storage");
    let manager = McpManager::with_auth_storage(
        config,
        storage.clone(),
        storage.join("mcp-auth"),
        Some(ProcessGuard::new(host_executable(), Vec::new())),
    )
    .expect("MCP manager");
    let warnings = manager.prompt().await.warnings;
    panic!("the MCP server started while its agent should have been killed: {warnings:?}");
}

#[test]
fn parent_death_intermediate() {
    let Some(workspace) = std::env::var_os(INTERMEDIATE) else {
        return;
    };
    #[cfg(unix)]
    if std::env::var_os(DETACHED).is_some() {
        nix::unistd::setsid().expect("leave the process group");
    }
    Command::new(std::env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "parent_death::parent_death_descendant",
            "--nocapture",
        ])
        .env(DESCENDANT, workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run descendant");
}

#[test]
fn parent_death_descendant() {
    let Some(workspace) = std::env::var_os(DESCENDANT).map(PathBuf::from) else {
        return;
    };
    let alive = std::fs::File::create(workspace.join("alive")).expect("create liveness lock");
    alive.lock().expect("hold liveness lock");
    std::fs::write(workspace.join("ready"), "").expect("record descendant start");
    let deadline = Instant::now() + HANG_TIMEOUT * 3;
    while Instant::now() < deadline && workspace.exists() {
        std::thread::sleep(Duration::from_millis(20));
    }
}

async fn assert_descendant_stops_with_its_agent(
    agent_test: &str,
    workspace_setting: &str,
    settings: &[(&str, &str)],
) {
    let workspace = TestWorkspace::new();
    let mut agent = Command::new(std::env::current_exe().expect("test executable"));
    agent
        .args(["--exact", agent_test, "--nocapture"])
        .env(workspace_setting, &workspace.0)
        .envs(settings.iter().copied())
        .stdout(Stdio::null());
    let mut agent = agent.spawn().expect("spawn agent");
    let started = wait_for(&workspace.0, &mut agent).await;
    if !started {
        return;
    }
    agent.kill().expect("kill agent");
    agent.wait().expect("reap agent");
    let alive = std::fs::File::open(workspace.0.join("alive")).expect("open liveness lock");
    hang_guard(async {
        while alive.try_lock().is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{agent_test} {settings:?}: a descendant outlived its agent"));
}

async fn assert_script_stops_with_its_agent(capability: &str, detached: bool) {
    let mut settings = vec![(CAPABILITY, capability)];
    if detached {
        settings.push((DETACHED, "1"));
    }
    assert_descendant_stops_with_its_agent("parent_death::parent_death_agent", AGENT, &settings)
        .await;
}

async fn wait_for(workspace: &Path, agent: &mut std::process::Child) -> bool {
    hang_guard(async {
        loop {
            if workspace.join("ready").exists() {
                return true;
            }
            if workspace.join("sandbox-unavailable").exists() {
                return false;
            }
            if let Some(status) = agent.try_wait().expect("poll agent") {
                panic!("agent exited before its descendant started: {status}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("descendant started")
}

#[tokio::test]
async fn an_unsandboxed_script_stops_when_its_agent_is_killed() {
    assert_script_stops_with_its_agent("no-sandbox", false).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_sandboxed_script_stops_when_its_agent_is_killed() {
    assert_script_stops_with_its_agent("workspace-write", false).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_sandboxed_script_that_leaves_its_process_group_stops_when_its_agent_is_killed() {
    assert_script_stops_with_its_agent("workspace-write", true).await;
}

#[tokio::test]
async fn an_mcp_server_stops_when_its_agent_is_killed() {
    assert_descendant_stops_with_its_agent("parent_death::parent_death_mcp_agent", MCP_AGENT, &[])
        .await;
}

#[cfg(unix)]
fn guarded_mcp_server(workspace: &Path, script: &str) -> McpManager {
    let server = ServerConfig {
        startup_timeout_secs: (HANG_TIMEOUT * 4).as_secs(),
        ..ServerConfig::new(TransportConfig::Stdio {
            command: String::from("sh"),
            args: vec![String::from("-c"), String::from(script)],
            env: [
                (String::from(DESCENDANT), workspace.display().to_string()),
                (
                    String::from(EXECUTABLE),
                    std::env::current_exe()
                        .expect("test executable")
                        .display()
                        .to_string(),
                ),
            ]
            .into(),
            cwd: Some(workspace.to_path_buf()),
        })
    };
    let config = McpConfig {
        servers: [(String::from("server"), server)].into(),
        ..McpConfig::default()
    };
    let storage = workspace.join("storage");
    McpManager::with_auth_storage(
        config,
        storage.clone(),
        storage.join("mcp-auth"),
        Some(ProcessGuard::new(host_executable(), Vec::new())),
    )
    .expect("MCP manager")
}

#[cfg(unix)]
const MCP_SERVER: &str = r#"
trap '' TERM
"$KRAAI_TEST_PARENT_DEATH_EXECUTABLE" --exact parent_death::parent_death_descendant --nocapture </dev/null >/dev/null 2>&1 &
while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    case "$line" in
        *server/discover*) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"legacy"}}\n' "$id" ;;
        *initialize\"*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1.0.0"}}}\n' "$id" ;;
        *tools/list*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id" ;;
    esac
done
wait
"#;

#[cfg(unix)]
async fn start_mcp_server(workspace: &Path) -> (McpManager, std::fs::File) {
    let manager = guarded_mcp_server(workspace, MCP_SERVER);
    let warnings = manager.prompt().await.warnings;
    assert!(warnings.is_empty(), "{warnings:?}");
    hang_guard(async {
        while !workspace.join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("descendant started");
    let alive = std::fs::File::open(workspace.join("alive")).expect("open liveness lock");
    (manager, alive)
}

#[cfg(unix)]
async fn assert_unlocked(alive: &std::fs::File) {
    hang_guard(async {
        while alive.try_lock().is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a descendant outlived its MCP server");
}

#[cfg(unix)]
#[tokio::test]
async fn an_mcp_server_that_ignores_sigterm_stops_when_it_is_shut_down() {
    let workspace = TestWorkspace::new();
    let (manager, alive) = start_mcp_server(&workspace.0).await;
    manager.shutdown().await;
    assert_unlocked(&alive).await;
}

#[cfg(unix)]
#[test]
fn an_mcp_server_stops_when_its_runtime_shuts_down() {
    let workspace = TestWorkspace::new();
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let (manager, alive) = runtime.block_on(start_mcp_server(&workspace.0));
    drop(runtime);
    drop(manager);
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(assert_unlocked(&alive));
}

#[cfg(unix)]
#[tokio::test]
async fn an_mcp_server_that_closes_its_output_disconnects() {
    let workspace = TestWorkspace::new();
    let manager = guarded_mcp_server(&workspace.0, ": > started; exec >&-; exec sleep 600");
    let warnings = hang_guard(manager.prompt())
        .await
        .expect("the closed output was noticed")
        .warnings;
    assert!(workspace.0.join("started").exists());
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("connection closed")),
        "{warnings:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_worker_stops_when_its_mcp_server_exits() {
    const SERVER: &str = r#"
"$KRAAI_TEST_PARENT_DEATH_EXECUTABLE" --exact parent_death::parent_death_descendant --nocapture </dev/null 2>/dev/null &
while [ ! -e ready ]; do sleep 0.05; done
"#;
    let workspace = TestWorkspace::new();
    let manager = guarded_mcp_server(&workspace.0, SERVER);
    let prompt = tokio::spawn(async move { manager.prompt().await.warnings });
    hang_guard(async {
        while !workspace.0.join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("descendant started");
    let alive = std::fs::File::open(workspace.0.join("alive")).expect("open liveness lock");
    assert_unlocked(&alive).await;
    let warnings = hang_guard(prompt)
        .await
        .expect("the server's exit was noticed")
        .expect("prompt task");
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("connection closed")),
        "{warnings:?}"
    );
}
