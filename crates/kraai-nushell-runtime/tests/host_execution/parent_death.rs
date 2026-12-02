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
    let mut execution = ScriptExecutionPlan::new(
        kraai_execution_types::ScriptExecutionId::new(Ulid::generate()),
        host_executable(),
        source.into_bytes(),
        workspace.clone(),
        SandboxCapabilities::new([capability]),
        HANG_TIMEOUT * 4,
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
