use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Duration;

use kraai_io::fs::{
    FinalSymlinkPolicy, create_private_file, open_regular_file, remove_file_if_exists,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{
    ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, ERROR_SUCCESS, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::SECURITY_ANONYMOUS;

use super::Stream;

const ENDPOINT: &str = "pipe";

pub(super) struct Listener {
    _endpoint: Endpoint,
    name: String,
    next: NamedPipeServer,
}

impl Listener {
    pub(super) fn bind(directory: &Path) -> io::Result<Self> {
        let path = directory.join(ENDPOINT);
        let pending = directory.join("pipe.pending");
        remove_file_if_exists(&pending)?;
        let mut file = create_private_file(&pending)?;
        let mut endpoint = Endpoint(pending);
        let id = rand::random::<u128>();
        let name = pipe_name(id);
        let next = first_instance(&name, &file)?;
        file.write_all(&id.to_le_bytes())?;
        drop(file);
        fs::rename(&endpoint.0, &path)?;
        endpoint.0 = path;
        Ok(Self {
            _endpoint: endpoint,
            name,
            next,
        })
    }

    pub(super) async fn accept(&mut self) -> io::Result<Stream> {
        loop {
            let connected = self.next.connect().await;
            let next = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.name)?;
            let server = std::mem::replace(&mut self.next, next);
            match connected {
                Ok(()) => return Ok(Box::new(server)),
                Err(error)
                    if matches!(
                        error.raw_os_error().map(|code| code as u32),
                        Some(ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

struct Endpoint(PathBuf);

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn pipe_name(id: u128) -> String {
    format!(r"\\.\pipe\kraai-runtime-{id:032x}")
}

#[expect(
    unsafe_code,
    reason = "Tokio requires a raw security descriptor to create a pipe with the endpoint file's private DACL"
)]
fn first_instance(name: &str, file: &File) -> io::Result<NamedPipeServer> {
    let mut descriptor = ptr::null_mut();
    let mut dacl = ptr::null_mut();
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let result = if dacl.is_null() {
        Err(io::ErrorKind::PermissionDenied.into())
    } else {
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        unsafe {
            ServerOptions::new()
                .reject_remote_clients(true)
                .first_pipe_instance(true)
                .create_with_security_attributes_raw(name, ptr::from_mut(&mut attributes).cast())
        }
    };
    unsafe { LocalFree(descriptor) };
    result
}

pub(super) async fn connect(directory: &Path) -> io::Result<Stream> {
    let mut id = [0; 16];
    open_regular_file(&directory.join(ENDPOINT), FinalSymlinkPolicy::Reject)?
        .read_exact(&mut id)?;
    let name = pipe_name(u128::from_le_bytes(id));
    let mut options = ClientOptions::new();
    options.security_qos_flags(SECURITY_ANONYMOUS);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        match options.open(&name) {
            Ok(client) => return Ok(Box::new(client)),
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => return Err(error),
        }
    }
}
