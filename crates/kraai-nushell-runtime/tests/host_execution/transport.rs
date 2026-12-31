use std::os::unix::net::SocketAddr;

use kraai_execution_types::{SandboxCapabilities, SandboxCapability};
use kraai_nushell_runtime::execute;
use kraai_sandbox::{PrivateTempConfig, Termination};
use tokio_util::sync::CancellationToken;

use super::{TestWorkspace, host_executable, plan, sandbox_runtime_roots};

async fn long_socket_handshake(capability: SandboxCapability) {
    let workspace = TestWorkspace::new();
    let temp = TestWorkspace::new();
    let base = temp.0.join("t".repeat(128));
    std::fs::create_dir(&base).unwrap();
    let private_temp = PrivateTempConfig::under(base).reserve().unwrap();
    let directory = private_temp.path().unwrap().to_path_buf();
    assert!(SocketAddr::from_pathname(directory.join("host.sock")).is_err());

    let mut execution = plan("$env.TMPDIR | path join host.sock | path type", &workspace);
    execution.private_temp = private_temp;
    execution.capabilities = SandboxCapabilities::new([capability]);
    let sandboxed = !execution.capabilities.is_unsandboxed();
    if sandboxed {
        execution.runtime_roots = sandbox_runtime_roots(host_executable());
    }

    let result =
        match execute(execution, CancellationToken::new()).await {
            Ok(result) => result,
            #[cfg(target_os = "linux")]
            Err(super::RuntimeError::Sandbox(kraai_sandbox::SandboxError::SandboxUnavailable(
                _,
            ))) if sandboxed => return,
            Err(error) => panic!("host execution failed: {error}"),
        };
    assert_eq!(
        result.output.termination,
        Termination::Exited { code: Some(0) },
        "{}",
        String::from_utf8_lossy(&result.output.stderr)
    );
    assert_eq!(result.output.stdout, b"socket\n");
    assert!(!directory.exists());
}

#[tokio::test]
async fn standalone_host_connects_through_a_long_private_temp_path() {
    long_socket_handshake(SandboxCapability::NoSandbox).await;
}

#[tokio::test]
async fn sandboxed_host_connects_through_a_long_private_temp_path() {
    long_socket_handshake(SandboxCapability::WorkspaceRead).await;
}
