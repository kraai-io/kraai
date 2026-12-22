use std::path::{Path, PathBuf};
use std::sync::Arc;

use color_eyre::eyre::{Result, bail, ensure, eyre};
use kraai_runtime::{
    CreateSessionRequest, Event, ModelCatalog, RuntimeBuilder, RuntimeHandle, RuntimeStartupState,
};
use kraai_types::{Message, MessageId, SessionId};
use tokio::sync::broadcast::error::RecvError;

use super::model;

pub(crate) const SOURCES: &[&[u8]] = &[
    include_bytes!("runtime.rs"),
    model::SOURCE,
    super::text::SOURCE,
];
pub(crate) const PROFILE: &str = "coding";

pub(crate) fn prepare(directory: &Path, model_url: &str) -> Result<()> {
    std::fs::create_dir_all(workspace(directory))?;
    std::fs::create_dir_all(storage(directory))?;
    std::fs::write(
        provider_config(directory),
        format!(
            r#"[[provider]]
id = "{provider}"
type = "openai-chat-completions"
base_url = "{model_url}"
api_key = "performance"
only_listed_models = true

[[model]]
id = "{model}"
provider_id = "{provider}"
"#,
            provider = model::PROVIDER,
            model = model::MODEL,
        ),
    )?;
    Ok(())
}

pub(crate) async fn builder(directory: &Path) -> Result<RuntimeBuilder> {
    let catalog = ModelCatalog::from_snapshot(br#"{"openai":{"models":{}}}"#.to_vec()).await?;
    Ok(RuntimeBuilder::new(kraai_providers::DefaultProviders)
        .model_catalog(Arc::new(catalog))
        .storage_root(storage(directory))
        .provider_config_path(provider_config(directory))
        .mcp_config_path(directory.join("mcp.toml"))
        .script_runtime_roots(script_runtime_roots())
        .use_current_executable_as_nushell_host())
}

pub(crate) async fn start(directory: &Path) -> Result<RuntimeHandle> {
    let handle = builder(directory)
        .await?
        .build_on(&tokio::runtime::Handle::current());
    let startup = handle.wait_for_startup().await?;
    ensure!(
        startup == RuntimeStartupState::ready(),
        "Runtime did not become ready: {startup:?}"
    );
    Ok(handle)
}

pub(crate) async fn create_session(handle: &RuntimeHandle, directory: &Path) -> Result<SessionId> {
    Ok(handle
        .create_session_with(CreateSessionRequest {
            workspace_dir: Some(workspace(directory).display().to_string()),
            profile_id: Some(PROFILE.into()),
        })
        .await?)
}

pub(crate) async fn run_turn(handle: &RuntimeHandle, session: &SessionId) -> Result<()> {
    let mut events = handle.subscribe_session(session);
    handle
        .send_message(
            session.clone(),
            "Run the fixed performance turn".into(),
            model::MODEL.into(),
            model::PROVIDER.into(),
            Default::default(),
        )
        .await?;
    loop {
        let event = match events.recv().await {
            Ok(event) => event.event,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => bail!("Runtime event stream closed during the turn"),
        };
        if matches!(event, Event::TurnCompleted { .. }) {
            return Ok(());
        }
        ensure!(
            !matches!(
                event,
                Event::StreamError { .. }
                    | Event::ContinuationFailed { .. }
                    | Event::SessionError { .. }
                    | Event::ServiceError { .. }
                    | Event::ProviderRetryScheduled { .. }
                    | Event::ScriptApprovalRequested { .. }
            ),
            "Turn did not run cleanly: {event:?}"
        );
    }
}

pub(crate) async fn latest_messages(
    handle: &RuntimeHandle,
    session: &SessionId,
) -> Result<Vec<Message>> {
    let mut history = handle.get_session_snapshot(session.clone()).await?.history;
    let mut next = handle.get_tip(session.clone()).await?.map(MessageId::new);
    let mut messages = Vec::new();
    while let Some(message) = next.and_then(|id| history.remove(&id)) {
        next = message.parent_id.clone();
        messages.push(message);
    }
    messages.reverse();
    Ok(messages)
}

pub(crate) async fn shutdown(handle: RuntimeHandle) -> Result<()> {
    handle.shutdown().await.map_err(|error| eyre!(error))
}

pub(crate) fn script_runtime_roots() -> Vec<PathBuf> {
    let nix_store = PathBuf::from("/nix/store");
    nix_store
        .is_dir()
        .then_some(nix_store)
        .into_iter()
        .collect()
}

pub(crate) fn workspace(directory: &Path) -> PathBuf {
    directory.join("workspace")
}

pub(crate) fn storage(directory: &Path) -> PathBuf {
    directory.join("home/.kraai")
}

fn provider_config(directory: &Path) -> PathBuf {
    directory.join("providers.toml")
}
