use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kraai_execution_types::SandboxCapabilities;
use tokio::sync::mpsc::Sender;

use crate::output::OutputEvent;

#[derive(Debug)]
pub struct LaunchPlan {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub workspace_root: PathBuf,
    pub environment: BTreeMap<OsString, OsString>,
    pub runtime_roots: Vec<PathBuf>,
    /// Hidden from sandboxed processes even where host or workspace access covers them.
    /// Grants that lie strictly inside a denied path stay visible.
    pub denied_paths: Vec<PathBuf>,
    pub capabilities: SandboxCapabilities,
    pub timeout: Duration,
    pub output_events: Option<Sender<OutputEvent>>,
    pub process_spawned: Option<tokio::sync::oneshot::Sender<tokio::time::Instant>>,
    pub execution_started: Option<tokio::sync::oneshot::Receiver<tokio::time::Instant>>,
    pub private_temp: PrivateTempConfig,
    /// Kills a macOS seatbelt run when this process dies without cleaning up.
    pub process_guard: Option<crate::ProcessGuard>,
    #[cfg(windows)]
    pub private_ipc_handles: Vec<std::os::windows::io::OwnedHandle>,
    #[cfg(unix)]
    pub private_ipc_connect_descriptors: Vec<std::os::fd::RawFd>,
    #[cfg(unix)]
    pub private_ipc_connect_paths: Vec<PathBuf>,
    /// The executable calls [`crate::restrict_host_ipc_after_startup`] once it holds its host
    /// connection, so a Linux network plan keeps it away from host Unix sockets. Without
    /// it, the plan can reach host sockets that its mounts expose.
    #[cfg(target_os = "linux")]
    pub restricts_host_ipc: bool,
}

impl LaunchPlan {
    pub fn new(
        executable: PathBuf,
        workspace_root: PathBuf,
        capabilities: SandboxCapabilities,
        timeout: Duration,
    ) -> Self {
        Self {
            executable,
            args: Vec::new(),
            workspace_root,
            environment: BTreeMap::new(),
            runtime_roots: Vec::new(),
            denied_paths: Vec::new(),
            capabilities,
            timeout,
            output_events: None,
            process_spawned: None,
            execution_started: None,
            private_temp: PrivateTempConfig::default(),
            process_guard: None,
            #[cfg(windows)]
            private_ipc_handles: Vec::new(),
            #[cfg(unix)]
            private_ipc_connect_descriptors: Vec::new(),
            #[cfg(unix)]
            private_ipc_connect_paths: Vec::new(),
            #[cfg(target_os = "linux")]
            restricts_host_ipc: false,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args(&mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> &mut Self {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
        self
    }
}

#[derive(Debug, Default)]
pub struct PrivateTempConfig {
    pub base_dir: Option<PathBuf>,
    pub(crate) reservation: Option<crate::temp_dir::PrivateTempDir>,
}

impl PrivateTempConfig {
    pub fn under(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: Some(base_dir.into()),
            reservation: None,
        }
    }

    pub fn reserve(mut self) -> Result<Self, crate::SandboxError> {
        if self.reservation.is_none() {
            self.reservation = Some(crate::temp_dir::PrivateTempDir::create(
                self.base_dir.as_deref(),
            )?);
        }
        Ok(self)
    }

    pub fn path(&self) -> Option<&Path> {
        self.reservation
            .as_ref()
            .map(crate::temp_dir::PrivateTempDir::path)
    }

    pub(crate) fn into_private_temp(
        self,
    ) -> Result<crate::temp_dir::PrivateTempDir, crate::SandboxError> {
        self.reservation.map_or_else(
            || crate::temp_dir::PrivateTempDir::create(self.base_dir.as_deref()),
            Ok,
        )
    }
}

#[derive(Debug)]
pub(crate) struct PreparedCommand {
    pub(crate) executable: PathBuf,
    pub(crate) args: Vec<OsString>,
    pub(crate) cwd: PathBuf,
    pub(crate) environment: BTreeMap<OsString, OsString>,
    pub(crate) sandboxed: bool,
    pub(crate) output_events: Option<Sender<OutputEvent>>,
    #[cfg(windows)]
    pub(crate) windows_sandbox: Option<crate::platform::windows::Sandbox>,
    pub(crate) private_temp: Option<crate::temp_dir::PrivateTempDir>,
    #[cfg(windows)]
    pub(crate) private_ipc_handles: Vec<std::os::windows::io::OwnedHandle>,
    #[cfg(target_os = "linux")]
    pub(crate) seccomp_filter: Option<std::fs::File>,
    #[cfg(target_os = "macos")]
    pub(crate) run_marker: Option<String>,
    #[cfg(target_os = "macos")]
    pub(crate) process_guard: Option<crate::ProcessGuard>,
}

impl PreparedCommand {
    pub(crate) fn unsandboxed(
        plan: LaunchPlan,
        private_temp: crate::temp_dir::PrivateTempDir,
    ) -> Self {
        let LaunchPlan {
            executable,
            args,
            workspace_root,
            mut environment,
            output_events,
            #[cfg(windows)]
            private_ipc_handles,
            ..
        } = plan;
        private_temp.apply_environment(&mut environment);
        Self {
            executable,
            args,
            cwd: workspace_root,
            environment,
            sandboxed: false,
            output_events,
            private_temp: Some(private_temp),
            #[cfg(windows)]
            windows_sandbox: None,
            #[cfg(windows)]
            private_ipc_handles,
            #[cfg(target_os = "linux")]
            seccomp_filter: None,
            #[cfg(target_os = "macos")]
            run_marker: None,
            #[cfg(target_os = "macos")]
            process_guard: None,
        }
    }
}

pub(crate) fn path_is_absolute(path: &Path) -> bool {
    path.is_absolute()
}

#[cfg(windows)]
impl PreparedCommand {
    pub(crate) async fn cleanup(&mut self) -> Result<(), crate::SandboxError> {
        let mut resources = (self.windows_sandbox.take(), self.private_temp.take());
        tokio::task::spawn_blocking(move || {
            let result = resources
                .0
                .as_mut()
                .map_or(Ok(()), |sandbox| sandbox.cleanup());
            drop(resources);
            result
        })
        .await
        .map_err(|error| {
            crate::SandboxError::Wait(format!("Windows sandbox cleanup failed: {error}"))
        })?
    }
}

#[cfg(windows)]
impl Drop for PreparedCommand {
    fn drop(&mut self) {
        let resources = (self.windows_sandbox.take(), self.private_temp.take());
        if resources.0.is_none() && resources.1.is_none() {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            drop(runtime.spawn_blocking(move || drop(resources)));
        } else {
            drop(resources);
        }
    }
}
