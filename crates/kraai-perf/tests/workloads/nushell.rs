use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use baseline_perf::section_async;
use color_eyre::eyre::{Result, ensure};
use futures::future::try_join_all;
use kraai_execution_types::{SandboxCapabilities, SandboxCapability, ScriptExecutionId};
use kraai_nushell_runtime::{OutputFiles, ScriptExecutionPlan, ScriptExecutionResult, execute};
use kraai_sandbox::{OutputStream, Termination};
use tokio_util::sync::CancellationToken;

use crate::fixtures;

fn plan(directory: &Path, id: &str, script: &[u8]) -> ScriptExecutionPlan {
    let execution_id = ScriptExecutionId::new(id);
    let output_files = OutputFiles::new(directory, &execution_id);
    let host = PathBuf::from(fixtures::runtime::PROGRAM);
    let mut plan = ScriptExecutionPlan::new(
        execution_id,
        host.clone(),
        script.to_vec(),
        directory.to_path_buf(),
        SandboxCapabilities::new([SandboxCapability::WorkspaceRead]),
        Duration::from_secs(60),
        output_files,
    );
    plan.runtime_roots = kraai_perf::script_runtime_roots();
    plan.runtime_roots.push(host);
    plan.environment.insert("TERM".into(), "dumb".into());

    plan
}

#[tokio::test]
async fn script() -> Result<()> {
    let directory = fixtures::directory()?;
    let plan = plan(
        directory.path(),
        "performance-script",
        b"1..4096 | each {|number| $number * 2 } | math sum | to json --raw",
    );
    let result = section_async(execute(plan, CancellationToken::new())).await?;

    ensure!(
        result.output.termination == Termination::Exited { code: Some(0) },
        "Nushell failed: {:?}, {}",
        result.output.termination,
        String::from_utf8_lossy(&result.output.stderr)
    );
    ensure!(
        result.output.stdout == b"16781312\n",
        "Nushell produced an incorrect sum"
    );
    ensure!(
        result.output.stderr.is_empty(),
        "Nushell wrote unexpected stderr"
    );
    Ok(())
}

#[tokio::test]
async fn large_output() -> Result<()> {
    let directory = fixtures::directory()?;
    let text = "Compiling crate: finished local build with no warnings.\n".repeat(65_536);
    let plan = output_plan(directory.path(), "performance-script", &text)?;
    let path = plan.output_files.stdout.clone();
    let result = section_async(execute(plan, CancellationToken::new())).await?;
    check_output(&result, &path, &text)
}

#[tokio::test]
async fn concurrent_agent_scripts() -> Result<()> {
    let root = fixtures::directory()?;
    let mut executions = Vec::new();
    let mut expected = Vec::new();
    for suite in ["parser", "runtime", "persistence", "ui"] {
        let directory = root.path().join(suite);
        std::fs::create_dir(&directory)?;
        let mut text = String::new();
        for case in 0..32_768 {
            writeln!(text, "test {suite}::case_{case} ... ok")?;
        }
        let mut plan = output_plan(&directory, suite, &text)?;
        let live = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&live);
        plan.live_output = Some(Box::new(move |stream, bytes| {
            if stream == OutputStream::Stdout {
                count.fetch_add(bytes.len(), Ordering::Relaxed);
            }
        }));
        expected.push((plan.output_files.stdout.clone(), text, live));
        executions.push(execute(plan, CancellationToken::new()));
    }

    let results = section_async(try_join_all(executions)).await?;

    for (result, (path, text, live)) in results.iter().zip(expected) {
        check_output(result, &path, &text)?;
        ensure!(
            live.load(Ordering::Relaxed) == text.len(),
            "Incomplete live output for {}",
            result.execution_id
        );
    }
    Ok(())
}

fn output_plan(directory: &Path, id: &str, text: &str) -> Result<ScriptExecutionPlan> {
    std::fs::write(directory.join("output.txt"), text)?;
    Ok(plan(directory, id, b"print -n (open --raw output.txt)"))
}

fn check_output(result: &ScriptExecutionResult, path: &Path, text: &str) -> Result<()> {
    ensure!(
        result.output.termination == Termination::Exited { code: Some(0) }
            && result.output.stderr.is_empty()
            && result.output_bytes.stdout == text.len() as u64
            && result.output.stdout.len() < text.len()
            && std::fs::read(path)? == text.as_bytes(),
        "Large script output was not captured correctly for {}",
        result.execution_id
    );
    Ok(())
}
