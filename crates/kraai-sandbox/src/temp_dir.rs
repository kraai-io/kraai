use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::SandboxError;

const PREFIX: &str = "kraai-sandbox-";
const LOCK_EXTENSION: &str = "lock";

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
static SWEPT: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

#[derive(Debug)]
pub(crate) struct PrivateTempDir {
    path: PathBuf,
    _lock: File,
}

impl PrivateTempDir {
    pub(crate) fn create(base_dir: Option<&Path>) -> Result<Self, SandboxError> {
        let base_dir = base_dir.map_or_else(std::env::temp_dir, Path::to_path_buf);
        sweep_abandoned(&base_dir);
        for _ in 0..64 {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = base_dir.join(format!("{PREFIX}{}-{id}", std::process::id()));
            let lock_path = path.with_extension(LOCK_EXTENSION);
            let failed = |error: std::io::Error| {
                SandboxError::PrivateTemp(format!("unable to create '{}': {error}", path.display()))
            };
            let lock = match File::create_new(&lock_path) {
                Ok(lock) => lock,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(failed(error)),
            };
            match lock.try_lock() {
                Ok(()) if lock_path.exists() => {}
                Ok(()) | Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(error)) => {
                    drop(lock);
                    let _ = std::fs::remove_file(&lock_path);
                    return Err(failed(error));
                }
            }
            match create_private_dir(&path) {
                Ok(()) => return Ok(Self { path, _lock: lock }),
                Err(error) => {
                    drop(lock);
                    let _ = std::fs::remove_file(&lock_path);
                    if error.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(failed(error));
                    }
                }
            }
        }
        Err(SandboxError::PrivateTemp(String::from(
            "unable to allocate a unique directory",
        )))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn apply_environment(&self, environment: &mut BTreeMap<OsString, OsString>) {
        #[cfg(windows)]
        environment.retain(|name, _| {
            !["TMPDIR", "TMP", "TEMP"]
                .iter()
                .any(|reserved| name.to_string_lossy().eq_ignore_ascii_case(reserved))
        });
        let value = self.path.as_os_str().to_os_string();
        for name in ["TMPDIR", "TMP", "TEMP"] {
            environment.insert(OsString::from(name), value.clone());
        }
    }
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700).create(path)
}

#[cfg(windows)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    crate::platform::windows::private_temp::create(path)
}

#[cfg(not(any(unix, windows)))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)
}

fn sweep_abandoned(base_dir: &Path) {
    if !SWEPT
        .lock()
        .is_ok_and(|mut swept| swept.insert(base_dir.to_path_buf()))
    {
        return;
    }
    let Ok(entries) = std::fs::read_dir(base_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let lock_path = entry.path();
        let candidate = lock_path
            .extension()
            .is_some_and(|extension| extension == LOCK_EXTENSION)
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(PREFIX));
        if !candidate {
            continue;
        }
        let Ok(lock) = std::fs::OpenOptions::new().write(true).open(&lock_path) else {
            continue;
        };
        if lock.try_lock().is_err() {
            continue;
        }
        match std::fs::remove_dir_all(lock_path.with_extension("")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        let _ = std::fs::remove_file(&lock_path);
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        match std::fs::remove_dir_all(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return,
        }
        let _ = std::fs::remove_file(self.path.with_extension(LOCK_EXTENSION));
    }
}

#[cfg(test)]
mod tests;
