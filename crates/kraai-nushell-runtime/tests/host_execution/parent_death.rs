use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use super::*;

const AGENT: &str = "KRAAI_TEST_PARENT_DEATH_AGENT";
const DESCENDANT: &str = "KRAAI_TEST_PARENT_DEATH_DESCENDANT";
const CAPABILITY: &str = "KRAAI_TEST_PARENT_DEATH_CAPABILITY";
const EXECUTABLE: &str = "KRAAI_TEST_PARENT_DEATH_EXECUTABLE";
const LAUNCH: &str = "KRAAI_TEST_PARENT_DEATH_LAUNCH";
const DESCENDANT_COMMAND: &str = "^$env.KRAAI_TEST_PARENT_DEATH_EXECUTABLE --exact parent_death::parent_death_descendant --nocapture";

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
    let source = match std::env::var(LAUNCH).as_deref() {
        Ok("job") => format!("job spawn {{ {DESCENDANT_COMMAND} }}; sleep 1min"),
        _ => String::from(DESCENDANT_COMMAND),
    };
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
    std::fs::write(workspace.join("ready"), "").expect("record descendant start");
    let deadline = Instant::now() + HANG_TIMEOUT * 2;
    while !workspace.join("released").exists() {
        if Instant::now() > deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    std::fs::write(workspace.join("survived"), "").expect("record survival");
}

async fn assert_script_stops_with_its_agent(capability: &str, launch: &str) {
    let workspace = TestWorkspace::new();
    let mut agent = Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", "parent_death::parent_death_agent", "--nocapture"])
        .env(AGENT, &workspace.0)
        .env(CAPABILITY, capability)
        .env(LAUNCH, launch)
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn agent");
    let started = wait_for(&workspace.0, &mut agent).await;
    if !started {
        return;
    }
    agent.kill().expect("kill agent");
    agent.wait().expect("reap agent");
    tokio::time::sleep(Duration::from_secs(1)).await;
    std::fs::write(workspace.0.join("released"), "").expect("release descendant");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        !workspace.0.join("survived").exists(),
        "{capability} {launch}: the script outlived its agent"
    );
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
    assert_script_stops_with_its_agent("no-sandbox", "foreground").await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_sandboxed_script_stops_when_its_agent_is_killed() {
    assert_script_stops_with_its_agent("workspace-write", "foreground").await;
}

#[tokio::test]
async fn a_background_job_stops_when_its_agent_is_killed() {
    assert_script_stops_with_its_agent("no-sandbox", "job").await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_sandboxed_background_job_stops_when_its_agent_is_killed() {
    assert_script_stops_with_its_agent("workspace-write", "job").await;
}

#[tokio::test]
async fn a_background_job_stops_when_its_script_finishes() {
    let workspace = TestWorkspace::new();
    let mut execution = plan(
        format!(
            "job spawn {{ {DESCENDANT_COMMAND} }}\n\
             while not ($env.{DESCENDANT} | path join ready | path exists) {{ sleep 20ms }}"
        ),
        &workspace,
    );
    execution
        .environment
        .insert(String::from(DESCENDANT), workspace.0.display().to_string());
    execution.environment.insert(
        String::from(EXECUTABLE),
        std::env::current_exe()
            .expect("test executable")
            .display()
            .to_string(),
    );
    let result = execute(execution, CancellationToken::new())
        .await
        .expect("script ran");
    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(0) },
        "{result:?}"
    );
    std::fs::write(workspace.0.join("released"), "").expect("release descendant");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        !workspace.0.join("survived").exists(),
        "the background job outlived its script"
    );
}
