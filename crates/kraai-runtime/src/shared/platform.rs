use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as os;
#[cfg(windows)]
use windows as os;

#[cfg(unix)]
pub(super) type Stream = tokio::net::UnixStream;

#[cfg(windows)]
pub(super) trait Pipe: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}

#[cfg(windows)]
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> Pipe for T {}

#[cfg(windows)]
pub(super) type Stream = Box<dyn Pipe>;

pub(super) struct Listener(os::Listener);

impl Listener {
    pub(super) async fn bind(root: &Path) -> io::Result<Self> {
        os::Listener::bind(&checked_directory(root).await?).map(Self)
    }

    pub(super) async fn accept(&mut self) -> io::Result<Stream> {
        self.0.accept().await
    }
}

pub(super) async fn connect(root: &Path) -> io::Result<Stream> {
    os::connect(&checked_directory(root).await?).await
}

async fn checked_directory(root: &Path) -> io::Result<PathBuf> {
    let path = super::directory(root);
    let metadata = tokio::fs::symlink_metadata(&path).await?;
    if !metadata.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if metadata.uid() != nix::unistd::geteuid().as_raw() || metadata.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared runtime directory must be private",
            ));
        }
    }
    Ok(path)
}

pub(super) fn spawn(program: &Path, argument: &str, root: &Path) -> io::Result<Child> {
    let mut command = Command::new(program);
    if let Some(path) = std::env::var_os("KRAAI_AGENT_PROFILES") {
        command.env("KRAAI_AGENT_PROFILES", std::path::absolute(path)?);
    }
    command
        .current_dir(root)
        .arg(argument)
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    command.spawn()
}

#[cfg(test)]
mod tests;
