use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::Ordering};

use agent_client_protocol::{Result, v1::schema as acp};
use kraai_runtime::{CreateSessionRequest, PendingScriptInfo, RuntimeEventReceiver};
use kraai_types::SessionId;
use tokio::sync::OwnedRwLockWriteGuard;

use crate::config_updates::{PreparedSession, Publication};
use crate::render::Renderer;
use crate::session::{self, Session};
use crate::transport::{ClientFeatures, Connection};
use crate::{Request, commands, config, config_updates, error, follow, history, mcp};

struct Opening {
    session: Arc<Session>,
    turn: OwnedRwLockWriteGuard<()>,
    publication: Publication,
    events: RuntimeEventReceiver,
    config: Vec<acp::SessionConfigOption>,
}

impl Opening {
    async fn finish<T>(
        self,
        request: &Request<'_>,
        render: Renderer,
        pending: Option<PendingScriptInfo>,
        response: impl FnOnce(Vec<acp::SessionConfigOption>) -> T,
    ) -> Result<PreparedSession<T>> {
        let Self {
            session,
            turn,
            mut publication,
            events,
            config,
        } = self;
        commands::advertise(&render.connection, render.id.clone()).await?;
        let (release, released) = tokio::sync::oneshot::channel();
        session.install_follower(
            follow::Follower::new(
                request.runtime.clone(),
                events,
                render,
                session.config_refresh.clone(),
                pending,
            )
            .spawn(released, request.updates.clone())?,
        );
        *publication.current = Some(config.clone());
        Ok(PreparedSession {
            response: response(config),
            session,
            release,
            _turn: turn,
            publication,
        })
    }
}

async fn workspace(cwd: &Path) -> Result<PathBuf> {
    if !cwd.is_absolute() {
        return Err(error::invalid("Session cwd must be absolute"));
    }
    tokio::fs::canonicalize(cwd)
        .await
        .map_err(|error| error::invalid(error.to_string()))
}

impl Request<'_> {
    pub(crate) async fn create(
        &self,
        request: acp::NewSessionRequest,
        connection: &Connection,
    ) -> Result<PreparedSession<acp::NewSessionResponse>> {
        self.server.require_initialized()?;
        let cwd = workspace(&request.cwd).await?;
        let mcp = mcp::config(request.mcp_servers, &cwd)?;
        let model = session::select_model(&self.runtime, &self.server.options, None).await?;
        let id = self
            .runtime
            .create_session_with(CreateSessionRequest {
                workspace_dir: Some(cwd.to_string_lossy().into_owned()),
                profile_id: self.server.options.profile.clone(),
            })
            .await
            .map_err(error::runtime)?;
        self.or_delete(&id, async {
            let opening = self.open_new(&id, model, mcp, connection.client).await?;
            let render = Renderer::new(id.clone(), connection.clone(), 0);
            opening
                .finish(self, render, None, |config| {
                    acp::NewSessionResponse::new(id.to_string()).config_options(config)
                })
                .await
        })
        .await
    }

    pub(crate) async fn fork(
        &self,
        request: acp::ForkSessionRequest,
        connection: &Connection,
    ) -> Result<PreparedSession<acp::ForkSessionResponse>> {
        self.server.require_initialized()?;
        let cwd = workspace(&request.cwd).await?;
        let mcp = mcp::config(request.mcp_servers, &cwd)?;
        let source = session::runtime_id(&request.session_id)?;
        let id = self
            .runtime
            .fork_session(source, cwd.to_string_lossy().into_owned())
            .await
            .map_err(error::runtime)?;
        self.or_delete(&id, async {
            let model = self.forked_model(&id).await?;
            let opening = self.open_new(&id, model, mcp, connection.client).await?;
            let mut snapshot = self
                .runtime
                .get_session_snapshot(id.clone())
                .await
                .map_err(error::runtime)?;
            let messages = history::read(&self.runtime, &mut snapshot, &Default::default()).await?;
            let mut render = Renderer::new(id.clone(), connection.clone(), snapshot.event_sequence);
            for message in &messages {
                render.absorb(message);
            }
            let usage = render.usage.restore(&mut snapshot);
            render.send_usage(usage)?;
            opening
                .finish(self, render, None, |config| {
                    acp::ForkSessionResponse::new(id.to_string()).config_options(config)
                })
                .await
        })
        .await
    }
}

impl crate::Server {
    pub(crate) async fn load(
        &self,
        request: acp::LoadSessionRequest,
        connection: &Connection,
    ) -> Result<PreparedSession<acp::LoadSessionResponse>> {
        self.require_initialized()?;
        let cwd = workspace(&request.cwd).await?;
        let mcp = mcp::config(request.mcp_servers, &cwd)?;
        let id = session::runtime_id(&request.session_id)?;
        let existing = self.sessions.lock().await.get(&id).cloned();
        let new = existing.is_none();
        let session =
            existing.unwrap_or_else(|| Arc::new(Session::new(self.config_updated.clone())));
        let turn = session
            .turn
            .clone()
            .try_write_owned()
            .map_err(|_busy| error::invalid("Session has an active prompt"))?;
        let _resume_on_failure = session.pause_follower().await;
        let context = self.request();
        let runtime = &context.runtime;
        let existing = runtime
            .get_workspace_state(id.clone())
            .await
            .map_err(error::runtime)?
            .ok_or_else(|| error::invalid("Unknown session"))?;
        if Path::new(&existing.workspace_dir) != cwd {
            return Err(error::invalid(
                "cwd does not match the stored session workspace",
            ));
        }
        if new {
            let mut sessions = self.sessions.lock().await;
            let std::collections::btree_map::Entry::Vacant(entry) = sessions.entry(id.clone())
            else {
                return Err(error::invalid("Session is already being opened"));
            };
            entry.insert(session.clone());
        }
        let publication = config_updates::lock(&session).await;
        let events = runtime.subscribe_session(&id);
        runtime
            .load_session(id.clone())
            .await
            .map_err(error::runtime)?;
        let mut snapshot = runtime
            .get_session_snapshot(id.clone())
            .await
            .map_err(error::runtime)?;
        let messages = history::read(runtime, &mut snapshot, &Default::default()).await?;
        if !snapshot.read_only
            && !snapshot.session.is_running
            && !session.ready.load(Ordering::Acquire)
        {
            let model = context.saved_model(&id).await?;
            runtime
                .set_session_model(id.clone(), model.selection()?)
                .await
                .map_err(error::runtime)?;
        }
        let config = config::options(runtime, &id, connection.client).await?;
        let mut render = Renderer::new(id.clone(), connection.clone(), snapshot.event_sequence);
        history::replay(runtime, messages, &mut render).await?;
        let usage = render.usage.restore(&mut snapshot);
        render.send_usage(usage)?;
        if snapshot.read_only || snapshot.session.is_running {
            session.set_mcp(mcp, None).await;
        } else {
            runtime
                .set_session_mcp_servers(id, mcp.clone())
                .await
                .map_err(error::runtime)?;
            session.set_mcp(mcp, Some(runtime)).await;
        }
        Opening {
            session,
            turn,
            publication,
            events,
            config,
        }
        .finish(&context, render, snapshot.pending_script, |config| {
            acp::LoadSessionResponse::new().config_options(config)
        })
        .await
    }
}

impl Request<'_> {
    pub(crate) async fn list(
        &self,
        request: acp::ListSessionsRequest,
    ) -> Result<acp::ListSessionsResponse> {
        self.server.require_initialized()?;
        if request.cursor.is_some() {
            return Err(error::invalid("Unknown cursor"));
        }
        let cwd = match request.cwd {
            Some(cwd) if !cwd.is_absolute() => {
                return Err(error::invalid("Session cwd must be absolute"));
            }
            Some(cwd) => Some(tokio::fs::canonicalize(&cwd).await.unwrap_or(cwd)),
            None => None,
        };
        let sessions = self.runtime.list_sessions().await.map_err(error::runtime)?;
        Ok(acp::ListSessionsResponse::new(
            sessions
                .into_iter()
                .filter(|session| {
                    cwd.as_ref()
                        .is_none_or(|cwd| Path::new(&session.workspace_dir) == cwd)
                })
                .map(|session| {
                    let updated_at = i64::try_from(session.updated_at)
                        .ok()
                        .and_then(|seconds| jiff::Timestamp::from_second(seconds).ok());
                    acp::SessionInfo::new(session.id.to_string(), session.workspace_dir)
                        .title(session.title)
                        .updated_at(updated_at.map(|updated_at| updated_at.to_string()))
                })
                .collect::<Vec<_>>(),
        ))
    }

    pub(crate) async fn delete(
        &self,
        request: acp::DeleteSessionRequest,
    ) -> Result<acp::DeleteSessionResponse> {
        self.server.require_initialized()?;
        let id = session::runtime_id(&request.session_id)?;
        let session = self.server.sessions.lock().await.get(&id).cloned();
        let _deletion = session.as_ref().map(|session| session.begin_deletion());
        let _turn = match &session {
            Some(session) => Some(session.turn.write().await),
            None => None,
        };
        self.runtime
            .delete_session(id.clone())
            .await
            .map_err(error::runtime)?;
        self.server.sessions.lock().await.remove(&id);
        if let Some(follower) = session.as_ref().and_then(|session| session.take_follower()) {
            follower.stop().await;
        }
        Ok(acp::DeleteSessionResponse::new())
    }

    async fn saved_model(&self, id: &SessionId) -> Result<session::Model> {
        let saved = self
            .runtime
            .get_session_model(id.clone())
            .await
            .map_err(error::runtime)?;
        session::select_model(&self.runtime, &self.server.options, saved).await
    }

    /// The model of the source, whatever this server was started with, so that the fork repeats
    /// the next request of its source.
    async fn forked_model(&self, id: &SessionId) -> Result<session::Model> {
        let saved = self
            .runtime
            .get_session_model(id.clone())
            .await
            .map_err(error::runtime)?;
        let models = self.runtime.list_models().await.map_err(error::runtime)?;
        let configured = saved.as_ref().is_some_and(|saved| {
            models
                .get(saved.provider_id.as_str())
                .is_some_and(|models| {
                    models
                        .iter()
                        .any(|model| model.id == saved.model_id.as_str())
                })
        });
        let unchanged = session::Options::default();
        let options = if configured {
            &unchanged
        } else {
            &self.server.options
        };
        session::select_model(&self.runtime, options, saved).await
    }

    async fn open_new(
        &self,
        id: &SessionId,
        model: session::Model,
        mcp: kraai_mcp::McpConfig,
        client: ClientFeatures,
    ) -> Result<Opening> {
        self.runtime
            .set_session_model(id.clone(), model.selection()?)
            .await
            .map_err(error::runtime)?;
        if !mcp.servers.is_empty() {
            self.runtime
                .set_session_mcp_servers(id.clone(), mcp.clone())
                .await
                .map_err(error::runtime)?;
        }
        let session = Arc::new(Session::new(self.server.config_updated.clone()));
        session.set_mcp(mcp, Some(&self.runtime)).await;
        let turn = session.turn.clone().write_owned().await;
        let publication = config_updates::lock_new(&session).await;
        let events = self.runtime.subscribe_session(id);
        let config = config::options(&self.runtime, id, client).await?;
        self.server
            .sessions
            .lock()
            .await
            .insert(id.clone(), session.clone());
        Ok(Opening {
            session,
            turn,
            publication,
            events,
            config,
        })
    }

    async fn or_delete<T>(
        &self,
        id: &SessionId,
        opened: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let opened = opened.await;
        if opened.is_err() {
            self.server.sessions.lock().await.remove(id);
            self.runtime
                .delete_session(id.clone())
                .await
                .map_err(error::runtime)?;
        }
        opened
    }
}
