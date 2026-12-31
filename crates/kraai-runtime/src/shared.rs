use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{OptionExt, Result, ensure};
use kraai_types::SessionId;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::handle::Request;
use crate::{RuntimeEvent, RuntimeResult, RuntimeStartupState};

mod auth;
pub(crate) mod client;
pub(crate) mod events;
mod platform;
mod server;

pub(crate) const ARGUMENT: &str = "--internal-kraai-server";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_FRAME: usize = 256 * 1024 * 1024;
const PROTOCOL: u32 = 6;

pub(crate) struct ClientOptions {
    pub(crate) open_sessions_only: bool,
    pub(crate) program: PathBuf,
    pub(crate) storage_root: Option<PathBuf>,
    pub(crate) provider_config: Option<PathBuf>,
    pub(crate) mcp_config: Option<PathBuf>,
    pub(crate) script_roots: Option<Vec<PathBuf>>,
    pub(crate) nushell_host: Option<PathBuf>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Configuration {
    agent_profiles: Option<PathBuf>,
    provider_config: PathBuf,
    mcp_config: PathBuf,
    script_roots: Vec<PathBuf>,
    nushell_host: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    open_sessions_only: bool,
    configuration: Configuration,
    workspace: String,
    environment: BTreeMap<String, String>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SubscriptionUpdate {
    pub(crate) global: bool,
    pub(crate) config: bool,
    pub(crate) session_changes: BTreeMap<SessionId, bool>,
}

#[derive(Serialize, Deserialize)]
enum Incoming {
    Subscribe(SubscriptionUpdate),
    Request(u64, Request),
    Cancel(u64),
    Disconnect,
}

pub(crate) type WireResponse = RuntimeResult<Box<RawValue>>;

#[derive(Serialize, Deserialize)]
pub(crate) enum Outgoing {
    Started(RuntimeStartupState),
    Response(u64, WireResponse),
    Event(Arc<RuntimeEvent>),
    Disconnected { last: bool },
}

impl Outgoing {
    pub(crate) fn size_hint(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Response(_, Ok(value)) => value.get().len(),
                Self::Response(_, Err(error)) => {
                    error.message.capacity()
                        + error.violations.capacity() * size_of::<crate::FieldViolation>()
                        + error
                            .violations
                            .iter()
                            .map(|v| v.field.capacity() + v.message.capacity())
                            .sum::<usize>()
                }
                Self::Started(_) | Self::Event(_) | Self::Disconnected { .. } => 0,
            }
    }
}

fn append_frame(data: &mut Vec<u8>, frame: &impl Serialize) -> Result<()> {
    let start = data.len();
    data.extend_from_slice(&[0; 4]);
    serde_json::to_writer(&mut *data, frame)?;
    let length = data.len() - start - 4;
    ensure!(length <= MAX_FRAME, "Runtime frame too large");
    data.get_mut(start..start + 4)
        .ok_or_eyre("Missing frame header")?
        .copy_from_slice(&u32::try_from(length)?.to_be_bytes());
    Ok(())
}

async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), frame: &impl Serialize) -> Result<()> {
    let mut data = Vec::with_capacity(256);
    append_frame(&mut data, frame)?;
    flush_frames(writer, &mut data).await
}

async fn flush_frames(writer: &mut (impl AsyncWrite + Unpin), data: &mut Vec<u8>) -> Result<()> {
    writer.write_all(data).await?;
    writer.flush().await?;
    if data.capacity() > 16 * 1024 {
        *data = Vec::new();
    } else {
        data.clear();
    }
    Ok(())
}

async fn frame_length(reader: &mut (impl AsyncRead + Unpin)) -> Result<usize> {
    let length = usize::try_from(reader.read_u32().await?)?;
    ensure!(
        (1..=MAX_FRAME).contains(&length),
        "Invalid runtime frame length"
    );
    Ok(length)
}

async fn read_frame<T: DeserializeOwned>(reader: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let length = frame_length(reader).await?;
    read_payload(reader, length).await
}

async fn read_buffered<T: DeserializeOwned>(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> Result<T> {
    use tokio::io::AsyncBufReadExt;
    let length = frame_length(reader).await?;
    if let Some(data) = reader.fill_buf().await?.get(..length) {
        let message = serde_json::from_slice(data)?;
        reader.consume(length);
        return Ok(message);
    }
    read_payload(reader, length).await
}

async fn read_payload<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
    length: usize,
) -> Result<T> {
    let mut data = Vec::with_capacity(length.min(64 * 1024));
    let mut limited = reader.take(u64::try_from(length)?);
    limited.read_to_end(&mut data).await?;
    ensure!(data.len() == length, "Incomplete runtime frame");
    Ok(serde_json::from_slice(&data)?)
}

fn directory(root: &Path) -> PathBuf {
    root.join("shared-runtime")
}

pub(crate) fn invoked() -> bool {
    std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(ARGUMENT))
}

pub(crate) fn run(catalog: Option<&'static [u8]>) -> i32 {
    let result = || -> Result<()> {
        let root = std::env::args_os()
            .nth(2)
            .map(PathBuf::from)
            .ok_or_eyre("Missing runtime directory")?;
        ensure!(root.is_absolute(), "Runtime directory must be absolute");
        #[cfg(unix)]
        nix::unistd::setsid()?;
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
            let workers = std::thread::available_parallelism().map_or(1, usize::from);
            builder.worker_threads(workers.min(8));
        }
        let executor = builder.enable_all().build()?;
        let last_client = executor.block_on(server::serve(root, catalog))?;
        drop(executor);
        drop(last_client);
        Ok(())
    };
    match result() {
        Ok(()) => 0,
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "Shared runtime failed");
            // systemd-run returns 1 when scope creation fails before exec.
            70
        }
    }
}
