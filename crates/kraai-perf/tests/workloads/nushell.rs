use std::path::PathBuf;
use std::time::Duration;

use baseline_perf::section_async;
use color_eyre::eyre::{Result, ensure};
use kraai_execution_types::{SandboxCapabilities, SandboxCapability, ScriptExecutionId};
use kraai_nushell_runtime::{OutputFiles, ScriptExecutionPlan, execute};
use kraai_sandbox::Termination;
use tokio_util::sync::CancellationToken;

use crate::fixtures;

#[tokio::test]
async fn script() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let execution_id = ScriptExecutionId::new("performance-script");
    let output_files = OutputFiles::new(directory, &execution_id);
    let host = PathBuf::from(fixtures::runtime::PROGRAM);
    let mut plan = ScriptExecutionPlan::new(
        execution_id,
        host.clone(),
        b"1..4096 | each {|number| $number * 2 } | math sum | to json --raw".to_vec(),
        directory.to_path_buf(),
        SandboxCapabilities::new([SandboxCapability::WorkspaceRead]),
        Duration::from_secs(60),
        output_files,
    );
    plan.runtime_roots = kraai_perf::script_runtime_roots();
    plan.runtime_roots.push(host);
    plan.environment.insert("TERM".into(), "dumb".into());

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
