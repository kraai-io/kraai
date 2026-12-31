use std::collections::HashMap;
use std::fs::TryLockError;
use std::path::PathBuf;
use std::time::Duration;

use color_eyre::eyre::{Context, Result, bail, ensure, eyre};
use futures::{StreamExt, future::BoxFuture, stream, stream::FuturesUnordered};
use kraai_io::lock::open_private_lock_file;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::task::AbortOnDropHandle;

use super::{
    CONNECT_TIMEOUT, ClientOptions, Configuration, Hello, Incoming, Outgoing, SubscriptionUpdate,
    auth, directory,
    platform::{self, Stream},
    read_frame, write_frame,
};
use crate::handle::{Call, Command, Request, RuntimeEventSender};
use crate::{Event, RuntimeError, RuntimeStartupState};

type ServerExit = oneshot::Receiver<std::io::Result<std::process::ExitStatus>>;

const MAX_PENDING: usize = 256;
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) async fn run(
    options: ClientOptions,
    commands: mpsc::Receiver<Command>,
    events: RuntimeEventSender,
    mut shutdown: watch::Receiver<bool>,
    disconnect: oneshot::Receiver<oneshot::Sender<()>>,
    startup: watch::Sender<RuntimeStartupState>,
) {
    let result = tokio::select! {
        _ = shutdown.changed() => return,
        result = async {
            let (stream, exit) = timeout(CONNECT_TIMEOUT, connect(options))
                .await
                .context("Timed out connecting to Kraai")??;
            session(stream, commands, &events, disconnect, &startup, exit).await
        } => result,
    };
    if let Err(error) = result {
        let message = if matches!(*startup.borrow(), RuntimeStartupState::Ready { .. }) {
            format!(
                "Shared runtime disconnected: {error:#}. Interrupted requests were not retried."
            )
        } else {
            format!("Shared runtime: {error:#}")
        };
        startup.send_replace(RuntimeStartupState::Failed(message.clone()));
        events.send(Event::ServiceError {
            error: RuntimeError::unavailable(message),
        });
    }
}

struct Requests<'a> {
    data: Vec<u8>,
    events: &'a RuntimeEventSender,
    global: bool,
    config: bool,
    changed: watch::Receiver<()>,
    dropped: FuturesUnordered<BoxFuture<'static, ()>>,
}

impl Drop for Requests<'_> {
    fn drop(&mut self) {
        self.events.unwatch_interest(&self.changed);
    }
}

impl<'a> Requests<'a> {
    fn new(events: &'a RuntimeEventSender) -> (Self, SubscriptionUpdate) {
        let mut changed = events.watch_interest();
        let (initial, dropped) = events.take_interest(&mut changed);
        let requests = Self {
            data: Vec::new(),
            events,
            global: initial.global,
            config: initial.config,
            changed,
            dropped,
        };
        (requests, initial)
    }

    async fn send(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin + Send),
        frame: Incoming,
    ) -> Result<()> {
        super::append_frame(&mut self.data, &frame)?;
        drop(frame);
        timeout(WRITE_TIMEOUT, super::flush_frames(writer, &mut self.data))
            .await
            .context("Timed out writing to Kraai")?
    }

    async fn refresh(&mut self, writer: &mut (impl AsyncWrite + Unpin + Send)) -> Result<()> {
        let (update, dropped) = self.events.take_interest(&mut self.changed);
        self.dropped = dropped;
        if update.global != self.global
            || update.config != self.config
            || !update.session_changes.is_empty()
        {
            self.global = update.global;
            self.config = update.config;
            self.send(writer, Incoming::Subscribe(update)).await?;
        }
        Ok(())
    }

    async fn send_request(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin + Send),
        id: u64,
        request: Request,
    ) -> Result<()> {
        if self.changed.has_changed()? {
            self.refresh(writer).await?;
        }
        self.send(writer, Incoming::Request(id, request)).await
    }
}

async fn wait_for_server_exit(
    reader: &mut (impl AsyncRead + Unpin),
    exit: Option<ServerExit>,
) -> Result<()> {
    match reader.read(&mut [0]).await {
        Ok(0) => {}
        Ok(_) => bail!("Unexpected data after Kraai shutdown"),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(exit) = exit {
        let status = exit
            .await
            .context("Lost the Kraai server exit status")?
            .context("Could not wait for the Kraai server")?;
        ensure!(status.success(), "Kraai server exited with {status}");
    }
    Ok(())
}

async fn finish_rejection(
    reader: &mut (impl AsyncRead + Unpin),
    exit: Option<ServerExit>,
) -> Result<()> {
    let Outgoing::Disconnected { last } = read_frame(reader).await? else {
        bail!("Missing disconnect after rejected startup");
    };
    if last {
        wait_for_server_exit(reader, exit).await?;
    }
    Ok(())
}

async fn session(
    mut stream: impl AsyncRead + AsyncWrite + Unpin + Send,
    mut commands: mpsc::Receiver<Command>,
    events: &RuntimeEventSender,
    mut disconnect: oneshot::Receiver<oneshot::Sender<()>>,
    startup: &watch::Sender<RuntimeStartupState>,
    exit: Option<ServerExit>,
) -> Result<()> {
    let (mut requests, initial) = Requests::new(events);
    requests
        .send(&mut stream, Incoming::Subscribe(initial))
        .await?;
    let (reader, mut writer) = tokio::io::split(stream);
    let reader = tokio::io::BufReader::new(reader);
    let frames = stream::try_unfold((reader, exit), |(mut reader, mut exit)| async {
        let message = super::read_buffered::<Outgoing>(&mut reader).await?;
        if matches!(message, Outgoing::Disconnected { last: true }) {
            wait_for_server_exit(&mut reader, exit.take()).await?;
        }
        Ok::<_, color_eyre::Report>(Some((message, (reader, exit))))
    });
    tokio::pin!(frames);
    let mut pending = HashMap::new();
    let mut serial = 0_u64;
    let (cancel, mut cancelled) = mpsc::channel(100);
    let mut closing = None;
    let mut deadline = std::pin::pin!(sleep(DISCONNECT_TIMEOUT));
    startup.send_replace(RuntimeStartupState::ready());
    loop {
        tokio::select! {
            biased;
            response = &mut disconnect, if closing.is_none() => {
                let Ok(response) = response else { return Ok(()) };
                commands.close();
                requests.send(&mut writer, Incoming::Disconnect).await?;
                closing = Some(response);
                deadline.as_mut().reset(Instant::now() + DISCONNECT_TIMEOUT);
            }
            () = &mut deadline, if closing.is_some() => bail!("Timed out disconnecting from Kraai"),
            result = requests.changed.changed(), if closing.is_none() => {
                result?;
                requests.refresh(&mut writer).await?;
            }
            Some(()) = requests.dropped.next(), if closing.is_none() => {
                requests.refresh(&mut writer).await?;
            }
            Some(id) = cancelled.recv(), if closing.is_none() => {
                if pending.contains_key(&id) {
                    requests.send(&mut writer, Incoming::Cancel(id)).await?;
                }
            }
            command = commands.recv(), if closing.is_none() && pending.len() < MAX_PENDING => {
                let Some(command) = command else { return Ok(()) };
                let Some(Call {request, complete, cancel: token}) = command.into_call() else {
                    bail!("Unsupported runtime command");
                };
                if token.as_ref().is_some_and(tokio_util::sync::CancellationToken::is_cancelled) {
                    complete(Err(RuntimeError::conflict("Message was cancelled before its turn started")));
                    continue;
                }
                serial += 1;
                let id = serial;
                let cancellation = token.map(|token| {
                    let cancel = cancel.clone();
                    AbortOnDropHandle::new(tokio::spawn(async move {
                        token.cancelled().await;
                        let _ = cancel.send(id).await;
                    }))
                });
                pending.insert(id, (complete, cancellation));
                requests.send_request(&mut writer, id, request).await?;
            }
            Some(frame) = frames.next() => match frame? {
                Outgoing::Event(event) => events.forward(event),
                Outgoing::Response(id, result) => {
                    let (complete, _) = pending.remove(&id).ok_or_else(|| eyre!("Unknown runtime response"))?;
                    complete(result);
                }
                Outgoing::Disconnected { .. } => {
                    let done = closing.ok_or_else(|| eyre!("Unexpected runtime disconnect"))?;
                    let _ = done.send(());
                    return Ok(());
                }
                Outgoing::Started(_) => bail!("Unexpected runtime startup"),
            },
        }
    }
}

fn prepare(options: ClientOptions) -> Result<(PathBuf, Hello)> {
    let root = match options.storage_root {
        Some(root) => root,
        None => kraai_persistence::agent_state_root()?,
    };
    kraai_io::fs::create_dir_all(&root)?;
    let root = root.canonicalize()?;
    kraai_io::fs::create_private_dir_all_in(&root, &directory(&root))?;
    let provider_config = options
        .provider_config
        .unwrap_or_else(|| root.join("providers.toml"));
    let mcp_config = options
        .mcp_config
        .or_else(|| std::env::var_os("KRAAI_MCP_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| root.join("mcp.toml"));
    let configuration = Configuration {
        agent_profiles: std::env::var_os("KRAAI_AGENT_PROFILES")
            .map(std::path::absolute)
            .transpose()?,
        provider_config: std::path::absolute(provider_config)?,
        mcp_config: std::path::absolute(mcp_config)?,
        nushell_host: options.nushell_host.map(std::path::absolute).transpose()?,
        script_roots: options
            .script_roots
            .unwrap_or_else(crate::runtime::script_environment::configured_runtime_roots),
    };
    let workspace = std::env::current_dir()?
        .canonicalize()?
        .to_string_lossy()
        .into_owned();
    let environment = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    Ok((
        root,
        Hello {
            open_sessions_only: options.open_sessions_only,
            configuration,
            workspace,
            environment,
        },
    ))
}

async fn connect(options: ClientOptions) -> Result<(Stream, Option<ServerExit>)> {
    let program = if options.program.components().count() > 1 {
        std::path::absolute(&options.program)?
    } else {
        options.program.clone()
    };
    let (root, hello) = tokio::task::spawn_blocking(move || prepare(options)).await??;
    let mut delay = Duration::from_millis(2);
    let launch = open_private_lock_file(&directory(&root).join("launch.lock"))?;
    let mut launcher = None;
    let mut child = None;
    loop {
        match platform::connect(&root).await {
            Ok(mut stream) => {
                let attempt = async {
                    auth::authenticate(&root, &mut stream).await?;
                    write_frame(&mut stream, &hello).await?;
                    read_frame::<Outgoing>(&mut stream).await
                }
                .await;
                match attempt {
                    Ok(Outgoing::Started(RuntimeStartupState::Ready { .. })) => {
                        return Ok((stream, child));
                    }
                    Ok(Outgoing::Started(RuntimeStartupState::Failed(error))) => {
                        finish_rejection(&mut stream, child)
                            .await
                            .context(error.clone())?;
                        bail!("{error}");
                    }
                    Ok(_) => bail!("Invalid runtime handshake"),
                    Err(error)
                        if error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(retryable) => {}
                    Err(error) => return Err(error),
                }
            }
            Err(error) if retryable(&error) => {}
            Err(error) => return Err(error.into()),
        }
        if launcher.is_none() {
            match launch.try_lock() {
                Ok(()) => launcher = Some(platform::Launcher::prepare().await),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        if let Some(launcher) = &mut launcher
            && child.is_none()
        {
            let lock = open_private_lock_file(&directory(&root).join("server.lock"))?;
            match lock.try_lock() {
                Ok(()) => {
                    drop(lock);
                    let mut process = launcher
                        .spawn(&program, &root)
                        .context("Could not start Kraai server")?;
                    let (send, recv) = tokio::sync::oneshot::channel();
                    std::thread::spawn(move || {
                        let _ = send.send(process.wait());
                    });
                    child = Some(recv);
                }
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        if let Some(exit) = &mut child
            && let Ok(status) = exit.try_recv()
        {
            let status = status?;
            ensure!(
                status.success()
                    || launcher
                        .as_mut()
                        .is_some_and(|launcher| launcher.retry_direct(status)),
                "Kraai server exited during startup: {status}"
            );
            child = None;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_millis(50));
    }
}

fn retryable(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        error.kind(),
        ErrorKind::NotFound
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof
            | ErrorKind::WouldBlock
    )
}

#[cfg(test)]
mod tests;
