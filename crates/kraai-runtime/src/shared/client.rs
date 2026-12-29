use std::collections::HashMap;
use std::fs::TryLockError;
use std::path::PathBuf;
use std::time::Duration;

use color_eyre::eyre::{Context, Result, bail, ensure, eyre};
use futures::{StreamExt, stream};
use kraai_io::lock::open_private_lock_file;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;

use super::{
    CONNECT_TIMEOUT, ClientOptions, Configuration, Hello, Incoming, Outgoing, auth, directory,
    platform::{self, Stream},
    read_frame, write_frame,
};
use crate::handle::{Call, Command, RuntimeEventSender};
use crate::{Event, RuntimeError, RuntimeStartupState};

pub(crate) async fn run(
    options: ClientOptions,
    commands: mpsc::Receiver<Command>,
    events: RuntimeEventSender,
    mut shutdown: watch::Receiver<bool>,
    startup: watch::Sender<RuntimeStartupState>,
) {
    let result = tokio::select! {
        _ = shutdown.changed() => return,
        result = session(options, commands, &events, &startup) => result,
    };
    if let Err(error) = result {
        let message = format!("Shared runtime: {error:#}");
        startup.send_replace(RuntimeStartupState::Failed(message.clone()));
        events.send(Event::ServiceError {
            error: RuntimeError::unavailable(message),
        });
    }
}

async fn session(
    options: ClientOptions,
    mut commands: mpsc::Receiver<Command>,
    events: &RuntimeEventSender,
    startup: &watch::Sender<RuntimeStartupState>,
) -> Result<()> {
    let changed = events.watch_interest();
    let mut stream = timeout(CONNECT_TIMEOUT, connect(options))
        .await
        .context("Timed out connecting to Kraai")??;
    let mut interest = events.interest();
    write_frame(&mut stream, &Incoming::Subscribe(interest.clone())).await?;
    let (reader, mut writer) = tokio::io::split(stream);
    let frames = stream::try_unfold(reader, |mut reader| async {
        let message = read_frame::<Outgoing>(&mut reader).await?;
        Ok::<_, color_eyre::Report>(Some((message, reader)))
    });
    tokio::pin!(frames);
    let mut pending = HashMap::new();
    let mut serial = 0_u64;
    let (cancel, mut cancelled) = mpsc::channel(100);
    let mut closing = None;
    startup.send_replace(RuntimeStartupState::ready());
    loop {
        tokio::select! {
            biased;
            () = changed.notified(), if closing.is_none() => {
                let next = events.interest();
                if next != interest {
                    write_frame(&mut writer, &Incoming::Subscribe(next.clone())).await?;
                    interest = next;
                }
            }
            Some(id) = cancelled.recv(), if closing.is_none() => {
                if pending.contains_key(&id) {
                    write_frame(&mut writer, &Incoming::Cancel(id)).await?;
                }
            }
            command = commands.recv(), if closing.is_none() && pending.len() < 256 => {
                match command {
                    Some(Command::Shutdown {response}) => {
                        closing = Some(response);
                        write_frame(&mut writer, &Incoming::Disconnect).await?;
                    }
                    None => return Ok(()),
                    Some(command) => {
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
                        write_frame(&mut writer, &Incoming::Request(id, request)).await?;
                    }
                }
            }
            Some(frame) = frames.next() => match frame? {
                Outgoing::Event(event) => events.forward(*event),
                Outgoing::Response(id, result) => {
                    let (complete, _) = pending.remove(&id).ok_or_else(|| eyre!("Unknown runtime response"))?;
                    complete(result);
                }
                Outgoing::Disconnected => {
                    if let Some(Some(done)) = closing {
                        let _ = done.send(Ok(()));
                    }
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
        provider_config: std::path::absolute(provider_config)?,
        mcp_config: std::path::absolute(mcp_config)?,
        nushell_host: options.nushell_host,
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
            configuration,
            workspace,
            environment,
        },
    ))
}

async fn connect(options: ClientOptions) -> Result<Stream> {
    let program = options.program.clone();
    let (root, hello) = tokio::task::spawn_blocking(move || prepare(options)).await??;
    let mut delay = Duration::from_millis(2);
    let launch = open_private_lock_file(&directory(&root).join("launch.lock"))?;
    let mut launching = false;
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
                    Ok(Outgoing::Started(RuntimeStartupState::Ready { .. })) => return Ok(stream),
                    Ok(Outgoing::Started(RuntimeStartupState::Failed(error))) => bail!("{error}"),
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
        if !launching {
            match launch.try_lock() {
                Ok(()) => launching = true,
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        if launching && child.is_none() {
            let lock = open_private_lock_file(&directory(&root).join("server.lock"))?;
            match lock.try_lock() {
                Ok(()) => {
                    drop(lock);
                    let mut process = platform::spawn(&program, super::ARGUMENT, &root)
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
                status.success(),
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
