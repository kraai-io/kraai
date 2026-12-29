use std::collections::{BTreeMap, HashMap};
use std::fs::TryLockError;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{Result, bail, ensure};
use futures::{StreamExt, stream};
use kraai_io::lock::{FileLock, open_private_lock_file};
use tokio::sync::{OnceCell, mpsc, oneshot};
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
use crate::handle::Request;
use crate::runtime::core::RuntimeCore;
use crate::{RuntimeBuilder, RuntimeError, RuntimeHandle, RuntimeResult, RuntimeStartupState};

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
            accepted = listener.accept() => {
                let stream = accepted?;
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
                        "The running Kraai server uses different provider, MCP or script settings. Use matching settings or close the other clients.",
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
            output,
            closed: closed.clone(),
        });
        let writer_loop = async {
            while let Some(message) = messages.recv().await {
                write_frame(&mut writer, &message).await?;
            }
            Ok::<_, color_eyre::Report>(())
        };
        tokio::pin!(writer_loop);
        let requests = host.requests(id, &workspace, Arc::new(environment), &mut reader, sink);
        let result = tokio::select! {
            result = requests => result,
            result = &mut writer_loop => return result,
            () = closed.cancelled() => bail!("Runtime client exceeded output capacity"),
        };
        host.core.event_tx.unregister(id);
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
    ) -> Result<()> {
        let mut cancels = HashMap::<u64, CancellationToken>::new();
        let mut pending = JoinSet::new();
        let frames = stream::try_unfold(reader, |mut reader| async {
            let message = read_frame::<Incoming>(&mut reader).await?;
            Ok::<_, color_eyre::Report>(Some((message, reader)))
        });
        tokio::pin!(frames);
        loop {
            tokio::select! {
                Some(done) = pending.join_next() => {
                    let (serial, reply) = done?;
                    cancels.remove(&serial);
                    sink.output.send(Outgoing::Response(serial, reply)).await?;
                }
                Some(frame) = frames.next() => match frame? {
                    Incoming::Disconnect => break,
                    Incoming::Subscribe(interest) => self.core.event_tx.register(id, interest, sink.clone()),
                    Incoming::Cancel(serial) => {
                        if let Some(token) = cancels.get(&serial) {
                            token.cancel();
                        }
                    }
                    Incoming::Request(serial, mut request) => {
                        ensure!(pending.len() < 256 && !cancels.contains_key(&serial), "Invalid runtime request");
                        let controller = match self.prepare(&mut request, id, workspace, &environment) {
                            Ok(controller) => controller,
                            Err(error) => {
                                sink.output.send(Outgoing::Response(serial, Err(error))).await?;
                                continue;
                            }
                        };
                        let cancel = CancellationToken::new();
                        let (command, reply) = request.into_command(cancel.clone());
                        cancels.insert(serial, cancel);
                        self.core.dispatch_as(command, controller);
                        pending.spawn(async move { (serial, reply.await) });
                    }
                }
            }
        }
        Ok(())
    }

    fn prepare(
        &self,
        request: &mut Request,
        client: u64,
        workspace: &str,
        environment: &Arc<BTreeMap<String, String>>,
    ) -> RuntimeResult<bool> {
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
        let request = &*request;
        let Some(session) = request.session_id() else {
            return Ok(false);
        };
        let mutating = matches!(
            request,
            Request::SendMessage { .. }
                | Request::SetSessionMcpServers { .. }
                | Request::ApproveScript { .. }
                | Request::DenyScript { .. }
                | Request::CancelStream { .. }
                | Request::CancelTurn { .. }
                | Request::UndoLastUserMessage { .. }
                | Request::DeleteSession { .. }
                | Request::SetWorkspaceDir { .. }
                | Request::SetSessionModel { .. }
                | Request::SetSessionProfile { .. }
        );
        let claim = matches!(request, Request::SendMessage { .. })
            || matches!(request, Request::SetSessionMcpServers {config, ..} if !config.servers.is_empty());
        let controls = self.core.event_tx.authorize(
            session,
            client,
            mutating,
            claim.then(|| environment.clone()),
        )?;
        if !controls
            && matches!(
                request,
                Request::ApproveScript { .. } | Request::DenyScript { .. }
            )
        {
            return Err(RuntimeError::conflict(
                "Only the frontend running this turn can respond to approvals",
            ));
        }
        Ok(controls)
    }

    async fn disconnect(&self, id: u64) {
        self.core.event_tx.unregister(id);
        let sessions = self.core.event_tx.controlled_sessions(id);
        stream::iter(sessions)
            .for_each_concurrent(8, |session| async move {
                self.core.disconnect_session(&session).await;
                self.core.event_tx.release_control(&session, id);
            })
            .await;
    }
}
