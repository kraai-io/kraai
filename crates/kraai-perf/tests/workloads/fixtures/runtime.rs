use std::path::{Path, PathBuf};

use color_eyre::eyre::{Result, ensure, eyre};
use kraai_runtime::{CreateSessionRequest, Event, RuntimeHandle, RuntimeStartupState, TurnOutcome};
use kraai_test_support::hang_guard;
use kraai_types::{Message, MessageId, SessionId};
use tokio::sync::broadcast::error::RecvError;

use super::model;

pub(crate) const PROGRAM: &str = env!("CARGO_BIN_EXE_kraai-perf");

pub(crate) fn prepare(directory: &Path, model_url: &str) -> Result<()> {
    std::fs::create_dir_all(workspace(directory))?;
    std::fs::create_dir_all(kraai_perf::storage(directory))?;
    std::fs::write(
        kraai_perf::provider_config(directory),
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

pub(crate) async fn start(directory: &Path) -> Result<RuntimeHandle> {
    let handle = kraai_perf::runtime(directory)
        .await?
        .nushell_host_path(PROGRAM.into())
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
            profile_id: Some(kraai_perf::PROFILE.into()),
        })
        .await?)
}

pub(crate) async fn run_turn(handle: &RuntimeHandle, session: &SessionId) -> Result<()> {
    hang_guard(complete_turn(handle, session)).await?
}

async fn complete_turn(handle: &RuntimeHandle, session: &SessionId) -> Result<()> {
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
            Err(RecvError::Closed) => return Err(eyre!("Runtime closed the event stream")),
            Err(RecvError::Lagged(_)) => {
                let snapshot = handle.get_session_snapshot(session.clone()).await?;
                ensure!(
                    snapshot.pending_script.is_none() && snapshot.retry_wait_millis.is_none(),
                    "Turn stalled during event recovery"
                );
                match snapshot.turn_outcome {
                    Some(TurnOutcome::Completed) => return Ok(()),
                    Some(outcome) => return Err(eyre!("Turn did not complete: {outcome:?}")),
                    None => continue,
                }
            }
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

pub(crate) fn workspace(directory: &Path) -> PathBuf {
    directory.join("workspace")
}
