use std::collections::{BTreeMap, HashMap};
use std::fs::TryLockError;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{Result, bail, ensure};
use futures::{StreamExt, stream, stream::FuturesUnordered};
use kraai_io::lock::{FileLock, open_private_lock_file};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{OnceCell, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{
    CONNECT_TIMEOUT, Configuration, Hello, Incoming, Outgoing,
    auth::Key,
    directory,
    events::Sink,
    platform::{Listener, Stream},
    read_frame, write_frame,
};
use crate::handle::{Request, Reservation};
use crate::runtime::core::RuntimeCore;
use crate::{RuntimeBuilder, RuntimeError, RuntimeHandle, RuntimeStartupState};

struct Server {
    root: PathBuf,
    key: Key,
    host: OnceCell<Host>,
    catalog: Option<&'static [u8]>,
}

struct Host {
    configuration: Configuration,
    runtime: RuntimeHandle,
    core: RuntimeCore,
}

pub(super) async fn serve(root: PathBuf, catalog: Option<&'static [u8]>) -> Result<()> {
    let dir = directory(&root);
    let lock = match FileLock::try_acquire(open_private_lock_file(&dir.join("server.lock"))?) {
        Ok(lock) => lock,
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(error)) => return Err(error.into()),
    };
    let key = Key::create(&root)?;
    kraai_io::fs::atomic_replace_private_unsynced(
        &dir.join("pid"),
        std::process::id().to_string().as_bytes(),
    )?;
    let mut listener = Listener::bind(&root).await?;
    let server = Arc::new(Server {
        root,
        key,
        host: OnceCell::new(),
        catalog,
    });
    let mut clients = JoinSet::new();
    let mut serial = 0_u64;
    let last = loop {
        tokio::select! {
            stream = accept_client(async || listener.accept().await) => {
                let shared = server.clone();
                serial += 1;
                let id = serial;
                clients.spawn(async move {
                    let mut stream = stream;
                    let result = shared.client(&mut stream, id).await;
                    if let Some(host) = shared.host.get() {
                        host.disconnect(id).await;
                    }
                    match result {
                        Ok(()) => Some(stream),
                        Err(error) => {
                            tracing::debug!(%error, "Runtime client disconnected");
                            None
                        }
                    }
                });
            }
            Some(result) = clients.join_next(), if !clients.is_empty() => {
                let client = result?;
                if clients.is_empty() {
                    break client;
                }
                if let Some(mut stream) = client {
                    acknowledge(&mut stream).await;
                }
            }
            () = tokio::time::sleep(CONNECT_TIMEOUT), if serial == 0 => break None,
        }
    };
    drop(listener);
    if let Some(host) = server.host.get() {
        host.runtime.shutdown().await?;
    }
    drop(server);
    let _ = std::fs::remove_file(dir.join("pid"));
    let _ = std::fs::remove_file(dir.join("key"));
    drop(lock);
    if let Some(mut stream) = last {
        acknowledge(&mut stream).await;
    }
    Ok(())
}

async fn accept_client<T>(mut accept: impl AsyncFnMut() -> std::io::Result<T>) -> T {
    loop {
        match accept().await {
            Ok(client) => return client,
            Err(error) => {
                tracing::warn!(%error, "Could not accept a runtime client");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

fn response_charge(message: &Outgoing) -> usize {
    const BASE_ALLOWANCE: usize = 4096;
    message.size_hint().saturating_sub(BASE_ALLOWANCE)
}

async fn send_output(
    writer: &mut (impl AsyncWrite + Unpin),
    messages: &mut mpsc::Receiver<Outgoing>,
    budget: &Semaphore,
) -> Result<()> {
    const MAX_BATCH: usize = 64 * 1024;
    let mut data = Vec::new();
    while let Some(first) = messages.recv().await {
        data.clear();
        let mut charge = 0;
        let mut next = Some(first);
        while let Some(message) = next {
            super::append_frame(&mut data, &message)?;
            charge += response_charge(&message);
            if data.len() >= MAX_BATCH {
                break;
            }
            next = messages.try_recv().ok();
        }
        writer.write_all(&data).await?;
        writer.flush().await?;
        if charge > 0 {
            budget.add_permits(charge);
        }
        if data.capacity() > MAX_BATCH * 2 {
            data = Vec::new();
        }
    }
    Ok(())
}

async fn acknowledge(stream: &mut Stream) {
    let _ = timeout(
        Duration::from_secs(2),
        write_frame(stream, &Outgoing::Disconnected),
    )
    .await;
}

impl Server {
    async fn client(&self, stream: &mut Stream, id: u64) -> Result<()> {
        let Hello {
            open_sessions_only,
            configuration,
            workspace,
            environment,
        } = timeout(Duration::from_secs(5), async {
            self.key.authenticate(stream).await?;
            read_frame::<Hello>(stream).await
        })
        .await??;
        let ready = self
            .host
            .get_or_try_init(|| Host::start(&self.root, &configuration, self.catalog))
            .await;
        let host = match ready {
            Ok(host) if host.configuration == configuration => host,
            result => {
                let error = match result {
                    Ok(_) => String::from(
                        "The running Kraai server uses different provider, profile, MCP or script settings. Use matching settings or close the other clients.",
                    ),
                    Err(error) => format!("{error:#}"),
                };
                write_frame(
                    stream,
                    &Outgoing::Started(RuntimeStartupState::Failed(error)),
                )
                .await?;
                bail!("Rejected runtime connection");
            }
        };
        write_frame(stream, &Outgoing::Started(RuntimeStartupState::ready())).await?;
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (output, mut messages) = mpsc::channel(1024);
        let closed = CancellationToken::new();
        let sink = Arc::new(Sink {
            open_sessions_only,
            output,
            closed: closed.clone(),
        });
        let budget = Arc::new(Semaphore::new(super::MAX_FRAME));
        let writer_loop = send_output(&mut writer, &mut messages, &budget);
        tokio::pin!(writer_loop);
        let result = {
            let requests = host.requests(
                id,
                &workspace,
                Arc::new(environment),
                &mut reader,
                sink,
                &budget,
            );
            tokio::pin!(requests);
            tokio::select! {
                result = &mut requests => result,
                result = &mut writer_loop => {
                    closed.cancel();
                    let _ = requests.await;
                    return result;
                }
            }
        };
        result?;
        timeout(Duration::from_secs(5), writer_loop).await??;
        Ok(())
    }
}

impl Host {
    async fn start(
        root: &std::path::Path,
        configuration: &Configuration,
        catalog: Option<&[u8]>,
    ) -> Result<Self> {
        ensure!(
            std::env::var_os("KRAAI_AGENT_PROFILES").map(PathBuf::from)
                == configuration.agent_profiles,
            "The running Kraai server uses different agent profiles"
        );
        let (expose, core) = oneshot::channel();
        let builder = RuntimeBuilder::new(kraai_providers::DefaultProviders)
            .storage_root(root.to_owned())
            .provider_config_path(configuration.provider_config.clone())
            .mcp_config_path(configuration.mcp_config.clone())
            .script_runtime_roots(configuration.script_roots.clone());
        let builder = match &configuration.nushell_host {
            Some(path) => builder.nushell_host_path(path.clone()),
            None => builder.use_current_executable_as_nushell_host(),
        };
        let builder = match catalog {
            Some(data) => builder.model_catalog(Arc::new(
                crate::ModelCatalog::from_snapshot(data.to_vec()).await?,
            )),
            None => builder,
        };
        let runtime = builder.build_host(
            &tokio::runtime::Handle::current(),
            Some(expose),
            catalog.is_none(),
        );
        if let RuntimeStartupState::Failed(error) = runtime.wait_for_startup().await? {
            let _ = runtime.shutdown().await;
            bail!("{error}");
        }
        Ok(Self {
            configuration: configuration.clone(),
            core: core.await?,
            runtime,
        })
    }

    async fn requests(
        &self,
        id: u64,
        workspace: &str,
        environment: Arc<BTreeMap<String, String>>,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
        sink: Arc<Sink>,
        budget: &Arc<Semaphore>,
    ) -> Result<()> {
        let mut cancels = HashMap::<u64, CancellationToken>::new();
        let work = CancellationToken::new();
        let mut pending = FuturesUnordered::new();
        let frames = stream::try_unfold(reader, |mut reader| async {
            let message = read_frame::<Incoming>(&mut reader).await?;
            Ok::<_, color_eyre::Report>(Some((message, reader)))
        });
        tokio::pin!(frames);
        let respond = |message: Outgoing| -> Result<()> {
            budget
                .try_acquire_many(u32::try_from(response_charge(&message))?)?
                .forget();
            sink.output
                .try_send(message)
                .map_err(|_full| color_eyre::eyre::eyre!("Runtime output queue full"))?;
            Ok(())
        };
        let mut result = async {
            loop {
                tokio::select! {
                    () = sink.closed.cancelled() => bail!("Runtime output closed"),
                    Some((serial, reply)) = pending.next(), if !pending.is_empty() => {
                        cancels.remove(&serial);
                        respond(Outgoing::Response(serial, reply))?;
                    }
                    Some(frame) = frames.next() => match frame? {
                        Incoming::Disconnect => return Ok(()),
                        Incoming::Subscribe(interest) => self.core.event_tx.register(id, interest, sink.clone()),
                        Incoming::Cancel(serial) => {
                            if let Some(token) = cancels.get(&serial) {
                                token.cancel();
                            }
                        }
                        Incoming::Request(serial, mut request) => {
                            ensure!(pending.len() < 256 && !cancels.contains_key(&serial), "Invalid runtime request");
                            let bytes = if let Request::ReadImage { image } = &request {
                                image.byte_length.saturating_mul(4)
                            } else if let Request::ImportImage { bytes } = &request {
                                u64::try_from(bytes.len())?
                            } else {
                                0
                            };
                            let Ok(permit) = budget.try_acquire_many(u32::try_from(bytes)?) else {
                                respond(Outgoing::Response(serial, Err(RuntimeError::unavailable("Too many image requests"))))?;
                                continue;
                            };
                            Self::resolve_paths(&mut request, workspace);
                            let reservation = match self.core.event_tx.reserve(&request, id, &environment) {
                                Ok(reservation) => reservation,
                                Err(error) => {
                                    respond(Outgoing::Response(serial, Err(error)))?;
                                    continue;
                                }
                            };
                            let refresh = request.session_id().filter(|_| matches!(
                                request, Request::SetSessionModel { .. }
                                    | Request::SetSessionProfile { .. }
                                    | Request::SetWorkspaceDir { .. }
                                    | Request::DeleteSession { .. }
                            )).cloned();
                            let read_only = matches!(request,
                                Request::LoadModelList { .. } | Request::ListModels { .. }
                                | Request::GetProviderAuthStatuses { .. } | Request::GetMcpAuthStatuses { .. }
                                | Request::GetSessionSnapshot { .. } | Request::GetHistoryPage { .. }
                                | Request::GetAgentProfileCatalog { .. } | Request::ListAgentProfiles { .. }
                                | Request::GetSessionContextUsage { .. } | Request::GetSessionModel { .. }
                                | Request::GetSettings { .. } | Request::ReadImage { .. }
                                | Request::GetWorkspaceState { .. } | Request::GetTip { .. }
                                | Request::ListSessions { .. } | Request::ListUserInputHistory { .. }
                                | Request::GetPendingScript { .. } | Request::ListProviderDefinitions { .. });
                            let cancel = work.child_token();
                            let (command, reply) = request.into_command(cancel.clone());
                            cancels.insert(serial, cancel.clone());
                            self.core.dispatch_as(command, Some(id));
                            pending.push(async move {
                                let reply = if read_only {
                                    tokio::select! {
                                        biased;
                                        result = reply => result,
                                        () = cancel.cancelled() => Err(RuntimeError::unavailable("Runtime client disconnected")),
                                    }
                                } else {
                                    reply.await
                                };
                                self.settle(reservation, reply.is_ok()).await;
                                if reply.is_ok() && let Some(session) = refresh {
                                    self.core.event_tx.notify_observers(session, id);
                                }
                                drop(permit);
                                (serial, reply)
                            });
                        }
                    }
                }
            }
        }.await;
        self.core.event_tx.unregister(id);
        work.cancel();
        while let Some((serial, reply)) = pending.next().await {
            if result.is_ok() {
                result = respond(Outgoing::Response(serial, reply));
            }
        }
        result
    }

    async fn settle(&self, reservation: Option<Reservation>, accepted: bool) {
        if let Some(reservation) = reservation
            && let Some(session) = self.core.event_tx.settle(reservation, accepted)
        {
            self.core.release_closed_session(&session).await;
        }
    }

    fn resolve_paths(request: &mut Request, workspace: &str) {
        let resolve = |path: &str| {
            std::path::Path::new(workspace)
                .join(path)
                .to_string_lossy()
                .into_owned()
        };
        if let Request::CreateSession { request } = request {
            request.workspace_dir = Some(resolve(request.workspace_dir.as_deref().unwrap_or(".")));
        }
        if let Request::GetAgentProfileCatalog { workspace_dir } = request {
            *workspace_dir = Some(resolve(workspace_dir.as_deref().unwrap_or(".")));
        }
        if let Request::SetWorkspaceDir { workspace_dir, .. } = request {
            *workspace_dir = resolve(workspace_dir);
        }
    }

    async fn disconnect(&self, id: u64) {
        let sessions = self.core.event_tx.begin_disconnect(id);
        stream::iter(sessions)
            .for_each_concurrent(8, |session| async move {
                self.core.disconnect_session(&session).await;
                self.core.event_tx.release_control(&session, id);
            })
            .await;
    }
}

#[cfg(test)]
mod tests;
