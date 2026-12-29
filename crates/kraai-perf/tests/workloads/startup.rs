use baseline_perf::{section, section_async};
use color_eyre::eyre::{self, Result, ensure};

use crate::fixtures::model::{self, ModelServer};
use crate::fixtures::terminal::Terminal;
use crate::fixtures::{self, history, runtime};

#[tokio::test]
async fn runtime_first_session() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(Vec::new())?;
    runtime::prepare(directory, &server.url)?;

    let handle = runtime::start(directory).await?;
    runtime::create_session(&handle, directory).await?;
    runtime::shutdown(handle).await?;

    let (handle, session) = section_async(async {
        let handle = runtime::start(directory).await?;
        let session = runtime::create_session(&handle, directory).await?;
        eyre::Ok((handle, session))
    })
    .await?;

    let models = handle.list_models().await?;
    ensure!(
        models
            .get(model::PROVIDER)
            .is_some_and(|models| models.iter().any(|known| known.id == model::MODEL)),
        "Offline model was not listed"
    );
    let snapshot = handle.get_session_snapshot(session.clone()).await?;
    ensure!(
        snapshot.session.id == session && snapshot.history.is_empty(),
        "Launching did not create an empty session"
    );
    runtime::shutdown(handle).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn tui() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(Vec::new())?;
    runtime::prepare(directory, &server.url)?;

    let handle = runtime::start(directory).await?;
    runtime::shutdown(handle).await?;

    let mut terminal = section(|| {
        let mut terminal = Terminal::spawn(directory, None)?;
        terminal.wait_until_open()?;
        terminal.type_and_wait('é')?;
        eyre::Ok(terminal)
    })?;

    if !String::from_utf8_lossy(terminal.drawn_since(0)).contains(model::MODEL) {
        terminal.wait_for(model::MODEL)?;
    }
    terminal.terminate()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn tui_first_reply_with_many_sessions() -> Result<()> {
    use kraai_persistence::{Persistence, SessionMeta, SessionStore, next_id};
    use kraai_types::{ConversationItem, SessionId};

    const SESSIONS: u64 = 1_000;
    const MESSAGE: &str = "Check the startup workload";
    const REPLY: &str = "∎";

    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(vec![model::Reply::Text(REPLY.into())])?;
    runtime::prepare(directory, &server.url)?;

    let persistence = Persistence::open(&history::database(directory)).await?;
    for index in 1..=SESSIONS {
        let session = SessionId::new(next_id());
        let title = format!("Review changes to module {index}");
        persistence
            .sessions()
            .save(&SessionMeta {
                revision: 0,
                id: session.clone(),
                tip_id: None,
                workspace_dir: runtime::workspace(directory),
                created_at: index,
                updated_at: index,
                title: Some(title.clone()),
                selected_profile_id: Some(kraai_perf::PROFILE.into()),
                selected_model: None,
                forked_from: Vec::new(),
            })
            .await?;
        let user = ConversationItem::User {
            content: title.into(),
        };
        history::append(&persistence, &session, vec![user, history::content(1, 512)]).await?;
    }
    drop(persistence);

    let mut terminal = section(|| {
        let mut terminal = Terminal::spawn(directory, Some(MESSAGE))?;
        terminal.wait_for(REPLY)?;
        eyre::Ok(terminal)
    })?;

    terminal.terminate()?;
    let prompts = server.prompts().await;
    ensure!(
        matches!(prompts.as_slice(), [prompt] if prompt.contains(MESSAGE)),
        "Expected the TUI to submit the startup message once"
    );
    Ok(())
}
