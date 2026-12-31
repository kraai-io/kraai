use std::io;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use kraai_sandbox::LaunchPlan;
use tokio::net::UnixListener;

const SOCKET: &str = "host.sock";
const TRANSPORT_DESCRIPTOR: RawFd = 20;

pub(crate) type Stream = tokio::net::UnixStream;

pub(crate) struct Listener {
    listener: UnixListener,
    path: PathBuf,
    #[cfg(not(target_os = "linux"))]
    alias: Option<tempfile::TempDir>,
}

impl Listener {
    pub(crate) fn bind(directory: &Path) -> io::Result<Self> {
        let path = directory.join(SOCKET);
        #[cfg(not(target_os = "linux"))]
        let (path, alias) = if SocketAddr::from_pathname(&path).is_ok() {
            (path, None)
        } else {
            use std::os::unix::fs::{PermissionsExt, symlink};

            let alias = tempfile::Builder::new()
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")?;
            let link = alias.path().join("transport");
            symlink(std::path::absolute(directory)?, &link)?;
            (link.join(SOCKET), Some(alias))
        };
        Ok(Self {
            listener: with_socket_path(&path, |path| UnixListener::bind(path))?,
            path,
            #[cfg(not(target_os = "linux"))]
            alias,
        })
    }

    pub(crate) fn configure_launch(&mut self, launch: &mut LaunchPlan) {
        #[cfg(not(target_os = "linux"))]
        if let Some(alias) = &self.alias {
            launch.runtime_roots.push(alias.path().to_path_buf());
        }
        launch.arg("--transport").arg(&self.path);
        launch.private_ipc_connect_paths.push(self.path.clone());
        launch
            .private_ipc_connect_descriptors
            .push(TRANSPORT_DESCRIPTOR);
    }

    pub(crate) async fn accept(self) -> io::Result<Stream> {
        self.listener
            .accept()
            .await
            .map(|(stream, _address)| stream)
    }
}

pub(crate) fn connect(path: &Path) -> io::Result<std::fs::File> {
    let socket = transport_socket()?;
    let transport = claim_transport_descriptor(socket, TRANSPORT_DESCRIPTOR)?;
    with_socket_path(path, |path| {
        let address = rustix::net::SocketAddrUnix::new(path)?;
        rustix::net::connect(&transport, &address)?;
        Ok(())
    })?;
    Ok(std::fs::File::from(transport))
}

fn with_socket_path<T>(
    path: &Path,
    operation: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    #[cfg(target_os = "linux")]
    if SocketAddr::from_pathname(path).is_err()
        && let (Some(parent), Some(name)) = (path.parent(), path.file_name())
    {
        let directory = std::fs::File::open(parent)?;
        let alias = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        return operation(&alias.join(name));
    }
    operation(path)
}

fn transport_socket() -> rustix::io::Result<OwnedFd> {
    #[cfg(not(target_vendor = "apple"))]
    {
        rustix::net::socket_with(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        )
    }
    #[cfg(target_vendor = "apple")]
    {
        let socket = rustix::net::socket(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            None,
        )?;
        rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::CLOEXEC)?;
        Ok(socket)
    }
}

fn claim_transport_descriptor(socket: OwnedFd, descriptor: RawFd) -> io::Result<OwnedFd> {
    if socket.as_raw_fd() == descriptor {
        return Ok(socket);
    }

    // Host startup is single-threaded. Claim the seccomp-authorized descriptor
    // before constructing the Nushell engine so inherited descriptors cannot
    // force the transport onto a different number.
    match nix::unistd::close(ReservedDescriptor(descriptor)) {
        Ok(()) | Err(nix::errno::Errno::EBADF) => {}
        Err(error) => return Err(error.into()),
    }

    let transport = rustix::io::fcntl_dupfd_cloexec(&socket, descriptor)?;
    if transport.as_raw_fd() != descriptor {
        return Err(io::Error::other(format!(
            "descriptor {descriptor} was claimed concurrently"
        )));
    }
    Ok(transport)
}

struct ReservedDescriptor(RawFd);

impl IntoRawFd for ReservedDescriptor {
    fn into_raw_fd(self) -> RawFd {
        self.0
    }
}

#[cfg(test)]
mod tests;
