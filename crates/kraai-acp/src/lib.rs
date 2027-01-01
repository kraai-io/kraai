mod commands;
mod config;
mod config_updates;
mod content;
mod error;
mod follow;
mod history;
mod mcp;
mod open;
mod prompt;
mod render;
mod runtime;
mod session;
mod transport;
mod usage;

use std::collections::BTreeMap;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use agent_client_protocol::{Agent, Result, schema::ProtocolVersion, v1::schema as acp};
use config_updates::ConfigUpdates;
use kraai_runtime::RuntimeHandle;
use kraai_types::SessionId;
use runtime::Runtimes;
use tokio::sync::{Mutex, watch};

pub use session::Options;
pub use transport::Stdio;

struct Server {
    budget: transport::Budget,
    client: Arc<OnceLock<transport::ClientFeatures>>,
    runtimes: Arc<Runtimes>,
    options: Options,
    initialized: AtomicBool,
    sessions: Mutex<BTreeMap<SessionId, Arc<session::Session>>>,
    config_updated: Arc<ConfigUpdates>,
}

struct Request<'a> {
    server: &'a Server,
    runtime: RuntimeHandle,
    updates: watch::Receiver<RuntimeHandle>,
}

impl Server {
    fn request(&self) -> Request<'_> {
        let mut updates = self.runtimes.acquire();
        let runtime = updates.borrow_and_update().clone();
        Request {
            server: self,
            runtime,
            updates,
        }
    }

    fn connection(
        &self,
        inner: &agent_client_protocol::v1::ConnectionTo<agent_client_protocol::Client>,
    ) -> transport::Connection {
        let client = self.client.get().copied().unwrap_or_default();
        transport::Connection::new(inner.clone(), self.budget.clone(), client)
    }

    fn require_initialized(&self) -> Result<()> {
        if self.initialized.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err(error::invalid("Initialize the connection first"))
        }
    }

    async fn session(&self, id: &acp::SessionId) -> Result<Arc<session::Session>> {
        self.require_initialized()?;
        let id = session::runtime_id(id)?;
        self.sessions
            .lock()
            .await
            .get(&id)
            .filter(|session| session.ready.load(Ordering::Acquire))
            .cloned()
            .ok_or_else(|| error::invalid("Unknown session"))
    }
}

pub fn run_client(
    client: kraai_runtime::RuntimeClient,
    options: Options,
) -> color_eyre::Result<()> {
    let mut builder = if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    };
    let executor = builder
        .thread_keep_alive(std::time::Duration::from_millis(100))
        .enable_all()
        .build()?;
    executor.block_on(async {
        let runtimes = Runtimes::shared(client, std::env::current_exe()?);
        run(runtimes, options).await
    })
}

pub async fn run_stdio(runtime: RuntimeHandle, options: Options) -> color_eyre::Result<()> {
    run(runtime.into(), options).await
}

async fn run(runtimes: Runtimes, options: Options) -> color_eyre::Result<()> {
    use color_eyre::eyre::eyre;
    use kraai_runtime::RuntimeStartupState;

    let runtimes = Arc::new(runtimes);
    let result = async {
        if let RuntimeStartupState::Failed(error) = runtimes.current().wait_for_startup().await? {
            return Err(eyre!(error));
        }
        tokio::select! {
            result = serve_with(runtimes.clone(), options, Stdio::new()) => result.map_err(|error| eyre!(error)),
            result = tokio::signal::ctrl_c() => result.map_err(Into::into),
        }
    }.await;
    let shutdown = runtimes.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

pub async fn serve(runtime: RuntimeHandle, options: Options, transport: Stdio) -> Result<()> {
    serve_with(Arc::new(runtime.into()), options, transport).await
}

async fn serve_with(runtimes: Arc<Runtimes>, options: Options, transport: Stdio) -> Result<()> {
    let server = Arc::new(Server {
        budget: transport.budget.clone(),
        client: transport.client.clone(),
        runtimes,
        options,
        initialized: AtomicBool::new(false),
        sessions: Mutex::new(BTreeMap::new()),
        config_updated: Arc::default(),
    });
    let initialize = server.clone();
    let create = server.clone();
    let prompt = server.clone();
    let load = server.clone();
    let fork = server.clone();
    let list = server.clone();
    let delete = server.clone();
    let configure = server.clone();
    let close = server.clone();
    let cancel = server.clone();
    Agent
        .v1()
        .name("kraai")
        .on_close(async move |_cx| {
            for session in close.sessions.lock().await.values() {
                session.cancel();
            }
            close.runtimes.shutdown().await.map_err(error::runtime)
        })
        .on_receive_request(
            async move |_: acp::InitializeRequest, responder, cx| {
                if initialize.initialized.swap(true, Ordering::AcqRel) {
                    return responder
                        .respond_with_error(error::invalid("Connection is already initialized"));
                }
                let server = initialize.clone();
                let connection = server.connection(&cx);
                let mut updates = server.runtimes.subscribe();
                let events = updates.borrow_and_update().subscribe_config();
                cx.spawn(async move {
                    tokio::select! {
                        biased;
                        () = connection.incoming_closed() => Ok(()),
                        result = config_updates::run(&server, &connection, updates, events) => result,
                    }
                })?;
                responder.respond(
                    acp::InitializeResponse::new(ProtocolVersion::V1)
                        .agent_info(acp::Implementation::new("kraai", kraai_runtime::VERSION))
                        .agent_capabilities(
                            acp::AgentCapabilities::new()
                                .load_session(true)
                                .session_capabilities(
                                    acp::SessionCapabilities::new()
                                        .list(acp::SessionListCapabilities::new())
                                        .delete(acp::SessionDeleteCapabilities::new())
                                        .fork(acp::SessionForkCapabilities::new()),
                                )
                                .mcp_capabilities(acp::McpCapabilities::new().http(true))
                                .prompt_capabilities(acp::PromptCapabilities::new().image(true)),
                        ),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::NewSessionRequest, responder, cx| {
                let server = create.clone();
                let connection = server.connection(&cx);
                cx.spawn(async move {
                    match server.request().create(request, &connection).await {
                        Ok(prepared) => prepared.respond(|response| responder.respond(response)),
                        Err(error) => responder.respond_with_error(error),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::LoadSessionRequest, responder, cx| {
                let server = load.clone();
                let connection = server.connection(&cx);
                cx.spawn(async move {
                    match server.load(request, &connection).await {
                        Ok(prepared) => prepared.respond(|response| responder.respond(response)),
                        Err(error) => responder.respond_with_error(error),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::ForkSessionRequest, responder, cx| {
                let server = fork.clone();
                let connection = server.connection(&cx);
                cx.spawn(async move {
                    match server.request().fork(request, &connection).await {
                        Ok(prepared) => prepared.respond(|response| responder.respond(response)),
                        Err(error) => responder.respond_with_error(error),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::ListSessionsRequest, responder, cx| {
                let server = list.clone();
                cx.spawn(async move { responder.respond_with_result(server.request().list(request).await) })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::DeleteSessionRequest, responder, cx| {
                let server = delete.clone();
                cx.spawn(async move { responder.respond_with_result(server.request().delete(request).await) })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::SetSessionConfigOptionRequest, responder, cx| {
                let server = configure.clone();
                let runtime = server.request().runtime;
                let connection = server.connection(&cx);
                cx.spawn(async move {
                    let session = match server.session(&request.session_id).await {
                        Ok(session) => session,
                        Err(error) => return responder.respond_with_error(error),
                    };
                    let _turn = match session.turn.try_write() {
                        Ok(turn) => turn,
                        Err(_busy) => {
                            return responder.respond_with_error(error::invalid(
                                "Cannot change settings during a prompt",
                            ));
                        }
                    };
                    let mut publication = config_updates::lock(&session).await;
                    let result = async {
                        let config = config::set(
                            &runtime,
                            &session::runtime_id(&request.session_id)?,
                            request.config_id.0.as_ref(),
                            request.value,
                            connection.client,
                        )
                        .await?;
                        config::notify(&connection, request.session_id, config.clone())?;
                        *publication.current = Some(config.clone());
                        Ok(acp::SetSessionConfigOptionResponse::new(config))
                    }
                    .await;
                    responder.respond_with_result(result)
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::PromptRequest, responder, cx| {
                let server = prompt.clone();
                let turn = match server
                    .session(&request.session_id)
                    .await
                    .and_then(|session| session.begin_turn())
                {
                    Ok(turn) => turn,
                    Err(error) => return responder.respond_with_error(error),
                };
                let connection = server.connection(&cx);
                let runtime = server.request().runtime;
                cx.spawn(async move {
                    let result = prompt::run(&runtime, turn, request, connection).await;
                    responder.respond_with_result(result)
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |request: acp::CancelNotification, _cx| {
                if let Ok(session) = cancel.session(&request.session_id).await {
                    session.cancel();
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_to(transport)
        .await
}
