use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

use agent_client_protocol::{Result, v1::schema as acp};
use kraai_mcp::McpConfig;
use kraai_runtime::{RuntimeHandle, RuntimeStartupState};
use kraai_types::SessionId;
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::error;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub profile: Option<String>,
    pub options: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct Model {
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) options: kraai_types::ModelOptionValues,
}

impl Model {
    pub(crate) fn id(&self) -> String {
        format!("{}:{}:{}", self.provider.len(), self.provider, self.model)
    }
}

pub(crate) struct Session {
    pub(crate) ready: AtomicBool,
    /// Prompts share it, because one sent during a turn steers that turn.
    pub(crate) turn: Arc<RwLock<()>>,
    prompts: std::sync::Mutex<Prompts>,
    pub(crate) configuration: Arc<Mutex<crate::config_updates::PublishedConfig>>,
    pub(crate) config_generation: Arc<AtomicU64>,
    pub(crate) config_refresh: Arc<crate::config_updates::SessionRefresh>,
    pub(crate) follower: std::sync::Mutex<Option<crate::follow::Handle>>,
    mcp: Mutex<Option<SessionMcp>>,
}

struct SessionMcp {
    config: McpConfig,
    applied: Option<RuntimeHandle>,
}

impl Session {
    pub(crate) fn new(config_updated: Arc<crate::config_updates::ConfigUpdates>) -> Self {
        Self {
            ready: AtomicBool::new(false),
            turn: Arc::default(),
            prompts: Default::default(),
            configuration: Arc::default(),
            config_generation: Arc::default(),
            config_refresh: Arc::new(crate::config_updates::SessionRefresh::new(config_updated)),
            follower: Default::default(),
            mcp: Default::default(),
        }
    }

    pub(crate) fn follow(&self, start: crate::follow::Start) -> Result<()> {
        self.follower
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .ok_or_else(|| error::invalid("Session is not loaded"))?
            .start(start)
    }

    pub(crate) async fn pause_follower(&self) -> Option<tokio::sync::oneshot::Sender<()>> {
        let paused = self
            .follower
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()?
            .pause();
        paused.await.ok()
    }

    pub(crate) fn install_follower(&self, follower: crate::follow::Handle) {
        *self
            .follower
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(follower);
    }

    pub(crate) fn take_follower(&self) -> Option<crate::follow::Handle> {
        self.follower
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    pub(crate) async fn set_mcp(&self, config: McpConfig, applied: Option<&RuntimeHandle>) {
        *self.mcp.lock().await =
            (applied.is_none() || !config.servers.is_empty()).then(|| SessionMcp {
                config,
                applied: applied.cloned(),
            });
    }

    pub(crate) async fn apply_mcp(&self, runtime: &RuntimeHandle, id: &SessionId) -> Result<()> {
        let mut mcp = self.mcp.lock().await;
        let Some(servers) = &mut *mcp else {
            return Ok(());
        };
        if let Some(previous) = &servers.applied
            && !matches!(previous.startup_status(), RuntimeStartupState::Failed(_))
        {
            return Ok(());
        }
        runtime
            .set_session_mcp_servers(id.clone(), servers.config.clone())
            .await
            .map_err(error::runtime)?;
        servers.applied = Some(runtime.clone());
        drop(mcp);
        Ok(())
    }

    pub(crate) fn begin_turn(self: &Arc<Self>) -> Result<ActiveTurn> {
        let permit = self
            .turn
            .clone()
            .try_read_owned()
            .map_err(|_busy| error::invalid("The session is being opened or changed"))?;
        let mut prompts = self.prompts();
        if prompts.deletions > 0 {
            return Err(error::invalid("The session is being deleted"));
        }
        if prompts.token.is_cancelled() {
            return Err(error::invalid("The active prompt is being cancelled"));
        }
        prompts.active += 1;
        let token = prompts.token.clone();
        drop(prompts);
        Ok(ActiveTurn {
            session: self.clone(),
            token,
            _permit: permit,
        })
    }

    pub(crate) fn cancel(&self) {
        let prompts = self.prompts();
        if prompts.active > 0 {
            prompts.token.cancel();
        }
    }

    /// Cancels the active prompts and refuses new ones until the returned guard is dropped.
    pub(crate) fn begin_deletion(&self) -> Deletion<'_> {
        let mut prompts = self.prompts();
        prompts.deletions += 1;
        if prompts.active > 0 {
            prompts.token.cancel();
        }
        drop(prompts);
        Deletion(self)
    }

    fn prompts(&self) -> std::sync::MutexGuard<'_, Prompts> {
        self.prompts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

#[derive(Default)]
struct Prompts {
    active: usize,
    deletions: usize,
    token: CancellationToken,
}

pub(crate) struct Deletion<'a>(&'a Session);

impl Drop for Deletion<'_> {
    fn drop(&mut self) {
        self.0.prompts().deletions -= 1;
    }
}

pub(crate) struct ActiveTurn {
    pub(crate) session: Arc<Session>,
    pub(crate) token: CancellationToken,
    _permit: tokio::sync::OwnedRwLockReadGuard<()>,
}

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        let mut prompts = self.session.prompts();
        prompts.active -= 1;
        if prompts.active == 0 {
            prompts.token = CancellationToken::new();
        }
    }
}

pub(crate) fn runtime_id(id: &acp::SessionId) -> Result<SessionId> {
    SessionId::try_new(id.0.as_ref()).map_err(error::invalid)
}

async fn saved_model(runtime: &RuntimeHandle, id: &SessionId) -> Result<Model> {
    let selected = runtime
        .get_session_model(id.clone())
        .await
        .map_err(error::runtime)?
        .ok_or_else(|| error::internal("Session has no selected model"))?;
    Ok(Model {
        provider: selected.provider_id.to_string(),
        model: selected.model_id.to_string(),
        options: selected.options,
    })
}

pub(crate) async fn selected_model(runtime: &RuntimeHandle, id: &SessionId) -> Result<Model> {
    let models = runtime.list_models().await.map_err(error::runtime)?;
    selected_model_with_models(runtime, id, &models).await
}

pub(crate) async fn selected_model_with_models(
    runtime: &RuntimeHandle,
    id: &SessionId,
    models: &HashMap<String, Vec<kraai_runtime::Model>>,
) -> Result<Model> {
    let mut selected = saved_model(runtime, id).await?;
    selected.reconcile(models);
    Ok(selected)
}

impl Model {
    pub(crate) fn reconcile(&mut self, models: &HashMap<String, Vec<kraai_runtime::Model>>) {
        if let Some(model) = models
            .get(&self.provider)
            .and_then(|models| models.iter().find(|model| model.id == self.model))
        {
            kraai_types::reconcile_model_option_values(&model.options, &mut self.options);
            kraai_types::fill_starting_effort(&model.options, &mut self.options);
        }
    }

    pub(crate) fn selection(&self) -> Result<kraai_types::ModelSelection> {
        Ok(kraai_types::ModelSelection {
            provider_id: kraai_types::ProviderId::try_new(self.provider.clone())
                .map_err(error::invalid)?,
            model_id: kraai_types::ModelId::try_new(self.model.clone()).map_err(error::invalid)?,
            options: self.options.clone(),
        })
    }
}

fn starting_options(
    model: &kraai_runtime::Model,
    options: &Options,
    saved: kraai_types::ModelOptionValues,
) -> Result<kraai_types::ModelOptionValues> {
    let mut values =
        kraai_types::parse_model_option_assignments(&model.options, &options.options, saved)
            .map_err(error::invalid)?;
    kraai_types::fill_starting_effort(&model.options, &mut values);
    Ok(values)
}

pub(crate) async fn select_model(
    runtime: &RuntimeHandle,
    options: &Options,
    saved: Option<kraai_types::ModelSelection>,
) -> Result<Model> {
    let providers: BTreeMap<_, _> = runtime
        .list_models()
        .await
        .map_err(error::runtime)?
        .into_iter()
        .collect();
    if let Some(saved) = saved {
        let matches_overrides = options
            .provider
            .as_ref()
            .is_none_or(|id| id == saved.provider_id.as_str())
            && options
                .model
                .as_ref()
                .is_none_or(|id| id == saved.model_id.as_str());
        if matches_overrides {
            if let Some(model) = providers
                .get(saved.provider_id.as_str())
                .and_then(|models| {
                    models
                        .iter()
                        .find(|model| model.id == saved.model_id.as_str())
                })
            {
                let mut saved_options = saved.options;
                kraai_types::reconcile_model_option_values(&model.options, &mut saved_options);
                let values = starting_options(model, options, saved_options)?;
                return Ok(Model {
                    provider: saved.provider_id.to_string(),
                    model: saved.model_id.to_string(),
                    options: values,
                });
            }
            if options.provider.is_none() && options.model.is_none() {
                return Err(error::invalid(
                    "Saved model is no longer configured. Select an explicit --provider and --model to load this session.",
                ));
            }
        }
    }
    for (provider, mut models) in providers {
        if options
            .provider
            .as_ref()
            .is_some_and(|selected| selected != &provider)
        {
            continue;
        }
        models.sort_by(|a, b| a.id.cmp(&b.id));
        for model in models {
            if options
                .model
                .as_ref()
                .is_none_or(|selected| selected == &model.id)
            {
                let values = starting_options(&model, options, Default::default())?;
                return Ok(Model {
                    provider,
                    model: model.id,
                    options: values,
                });
            }
        }
    }
    Err(error::invalid(
        "No matching configured model. Configure Kraai providers and select --provider and --model.",
    ))
}
