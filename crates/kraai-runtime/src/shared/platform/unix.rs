use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use nix::unistd::geteuid;
use tokio::net::UnixListener;

use super::Stream;

const SOCKET: &str = "runtime.sock";

pub(super) struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub(super) fn bind(directory: &Path) -> io::Result<Self> {
        let path = directory.join(SOCKET);
        remove_socket(&path)?;
        let address = Address::new(directory)?;
        let socket = UnixListener::bind(&address.path)?;
        let listener = Self { socket, path };
        fs::set_permissions(&listener.path, fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    pub(super) async fn accept(&mut self) -> io::Result<Stream> {
        loop {
            let (stream, _) = self.socket.accept().await?;
            if same_user(&stream)? {
                return Ok(stream);
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = remove_socket(&self.path);
    }
}

fn remove_socket(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.file_type().is_socket() && metadata.uid() == geteuid().as_raw() =>
        {
            fs::remove_file(path)
        }
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) async fn connect(directory: &Path) -> io::Result<Stream> {
    let address = Address::new(directory)?;
    let stream = Stream::connect(&address.path).await?;
    if !same_user(&stream)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(stream)
}

fn same_user(stream: &Stream) -> io::Result<bool> {
    Ok(stream.peer_cred()?.uid() == geteuid().as_raw())
}

struct Address {
    path: PathBuf,
    _alias: Option<tempfile::TempDir>,
}

impl Address {
    fn new(directory: &Path) -> io::Result<Self> {
        let path = directory.join(SOCKET);
        if SocketAddr::from_pathname(&path).is_ok() {
            return Ok(Self { path, _alias: None });
        }
        let alias = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let link = alias.path().join("runtime");
        symlink(directory, &link)?;
        Ok(Self {
            path: link.join(SOCKET),
            _alias: Some(alias),
        })
    }
}
