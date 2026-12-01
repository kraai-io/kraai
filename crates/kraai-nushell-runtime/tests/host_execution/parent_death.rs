use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use super::*;

const AGENT: &str = "KRAAI_TEST_PARENT_DEATH_AGENT";
const DESCENDANT: &str = "KRAAI_TEST_PARENT_DEATH_DESCENDANT";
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
        format!("^$env.{EXECUTABLE} --exact parent_death::parent_death_descendant --nocapture");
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
        .insert(String::from(DESCENDANT), workspace.display().to_string());
    execution.environment.insert(
        String::from(EXECUTABLE),
        test_executable.display().to_string(),
    );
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

async fn assert_script_stops_with_its_agent(capability: &str) {
    let workspace = TestWorkspace::new();
    let mut agent = Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", "parent_death::parent_death_agent", "--nocapture"])
        .env(AGENT, &workspace.0)
        .env(CAPABILITY, capability)
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn agent");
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
    .unwrap_or_else(|_| panic!("{capability}: the script outlived its agent"));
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
                panic!("agent exited before the script started: {status}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("script started")
}

#[tokio::test]
async fn an_unsandboxed_script_stops_when_its_agent_is_killed() {
    assert_script_stops_with_its_agent("no-sandbox").await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_sandboxed_script_stops_when_its_agent_is_killed() {
    assert_script_stops_with_its_agent("workspace-write").await;
}
