use baseline_perf::{section, section_async};
use color_eyre::eyre::{self, Result, ensure};

use crate::fixtures::model::{self, ModelServer};
use crate::fixtures::terminal::Terminal;
use crate::fixtures::{self, history, runtime};

#[tokio::test]
async fn runtime_first_session() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(Vec::new()).await?;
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
    let server = ModelServer::start(Vec::new()).await?;
    runtime::prepare(directory, &server.url)?;

    let handle = runtime::start(directory).await?;
    runtime::shutdown(handle).await?;

    let mut terminal = section(|| {
        let mut terminal = Terminal::spawn(directory, None)?;
        terminal.wait_until_open()?;
        terminal.type_and_wait('é')?;
        eyre::Ok(terminal)
    })?;

    terminal.terminate()?;
    ensure!(
        history::database(directory).is_dir(),
        "The TUI ran without the prepared storage"
    );
    Ok(())
}
