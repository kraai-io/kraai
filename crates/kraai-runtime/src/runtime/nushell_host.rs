use std::path::{Path, PathBuf};

use color_eyre::eyre::{Context, Result, eyre};

#[cfg(target_os = "linux")]
const RUNNING_EXE: &str = "/proc/self/exe";

pub(super) struct NushellHost {
    pub(super) executable: PathBuf,
    pub(super) arguments: Vec<std::ffi::OsString>,
    #[cfg(target_os = "linux")]
    _snapshot: Option<tempfile::TempPath>,
}

pub(super) fn resolve_nushell_host(
    explicit_path: Option<&Path>,
    use_current_executable: bool,
) -> Result<NushellHost> {
    if let Some(path) = explicit_path {
        return external_host(path);
    }
    #[cfg(target_os = "linux")]
    if use_current_executable {
        return resolve_nushell_host_from(RUNNING_EXE.into(), true);
    }
    let path = std::env::current_exe().context("Failed to locate the running Kraai executable")?;
    let current_executable = path.canonicalize().with_context(|| {
        format!(
            "Failed to canonicalize the running Kraai executable at {}",
            path.display()
        )
    })?;
    resolve_nushell_host_from(current_executable, use_current_executable)
}

fn resolve_nushell_host_from(
    current_executable: PathBuf,
    use_current_executable: bool,
) -> Result<NushellHost> {
    if use_current_executable {
        return Ok(NushellHost {
            executable: current_executable,
            arguments: vec![kraai_nushell_runtime::INTERNAL_HOST_ARGUMENT.into()],
            #[cfg(target_os = "linux")]
            _snapshot: None,
        });
    }
    let directory = current_executable.parent().ok_or_else(|| {
        eyre!(
            "Kraai executable has no parent directory: {}",
            current_executable.display()
        )
    })?;
    let host = directory.join(format!(
        "kraai-nushell-host{}",
        std::env::consts::EXE_SUFFIX
    ));
    external_host(&host).context("Unable to locate the packaged Nushell host beside Kraai")
}

fn external_host(path: &Path) -> Result<NushellHost> {
    let executable = path
        .canonicalize()
        .with_context(|| format!("Failed to resolve Nushell host at {}", path.display()))?;
    if !executable.is_file() {
        return Err(eyre!(
            "Nushell host is not a file: {}",
            executable.display()
        ));
    }
    Ok(NushellHost {
        executable,
        arguments: Vec::new(),
        #[cfg(target_os = "linux")]
        _snapshot: None,
    })
}

#[cfg(target_os = "linux")]
impl NushellHost {
    pub(super) async fn for_sandbox(mut self) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;

        if self.executable != Path::new(RUNNING_EXE) {
            return Ok(self);
        }
        let running = self
            .executable
            .metadata()
            .with_context(|| format!("Failed to inspect {RUNNING_EXE}"))?;
        let path =
            std::env::current_exe().context("Failed to locate the running Kraai executable")?;
        match path.metadata() {
            Ok(file) if (file.dev(), file.ino()) == (running.dev(), running.ino()) => {
                self.executable = path;
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("Failed to inspect {}", path.display()));
            }
            _ => {
                let snapshot = tokio::task::spawn_blocking(snapshot_running_executable)
                    .await?
                    .with_context(|| {
                        format!("Failed to stage {RUNNING_EXE} for {}", path.display())
                    })?;
                self.executable = snapshot.to_path_buf();
                self._snapshot = Some(snapshot);
            }
        }
        Ok(self)
    }
}

#[cfg(target_os = "linux")]
fn snapshot_running_executable() -> std::io::Result<tempfile::TempPath> {
    use std::os::unix::fs::PermissionsExt;

    let mut running = std::fs::File::open(RUNNING_EXE)?;
    let mut snapshot = tempfile::NamedTempFile::new()?;
    std::io::copy(&mut running, snapshot.as_file_mut())?;
    snapshot
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o500))?;
    Ok(snapshot.into_temp_path())
}

#[cfg(test)]
mod tests;
