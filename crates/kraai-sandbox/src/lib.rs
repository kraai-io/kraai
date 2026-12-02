mod config;
mod config_guard;
mod error;
mod output;
mod output_capture;
#[cfg(unix)]
pub mod parent_watch;
mod platform;
mod process;
mod process_guard;
mod process_spawn;
mod temp_dir;

pub use config::{LaunchPlan, PrivateTempConfig};
pub use config_guard::protected_entry_names;
pub use error::SandboxError;
pub use output::{ExecutionOutput, OutputEvent, OutputStream, Termination};
pub use output_capture::{MAX_CAPTURE_BYTES, OutputCapture};
pub use platform::availability_warning;
pub use process::run;
#[cfg(unix)]
pub use process_guard::run_process_guard;
pub use process_guard::{PROCESS_GUARD_ARGUMENT, ProcessGuard, process_tree};
pub use process_spawn::{spawn_command, spawn_tokio_command, spawn_with};

#[cfg(target_os = "linux")]
pub use platform::linux::{restrict_host_ipc_after_startup, restrict_network_after_startup};

#[cfg(all(test, target_os = "linux"))]
use platform::linux::{
    BWRAP_SECCOMP_STDIN_FD, SeccompInstruction, build_bwrap_args, build_bwrap_probe_args,
    bwrap_probe_failure_message, ensure_host_ipc_isolation_available, find_bwrap,
    restrict_only_moves, restricted_network_seccomp_program, run_bwrap_sandbox_probe,
};
#[cfg(all(test, unix))]
use process::is_likely_sandbox_denied;

#[cfg(test)]
#[cfg(unix)]
mod tests;
