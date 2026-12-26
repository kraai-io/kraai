use baseline_perf::section_async;
use color_eyre::eyre::{self, OptionExt, Result, ensure};
use kraai_persistence::Persistence;

use crate::fixtures::model::ModelServer;
use crate::fixtures::{self, history, runtime};

const STORED: usize = 800;
const STORED_BYTES: usize = 2 * 1024;
const UNDONE: usize = 4;

#[tokio::test]
async fn long_session() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(Vec::new()).await?;
    runtime::prepare(directory, &server.url)?;
    let contents = (0..STORED)
        .map(|index| history::content(index, STORED_BYTES))
        .collect();
    let session = history::store(directory, contents, None).await?;
    let handle = runtime::start(directory).await?;

    section_async(async {
        for _ in 0..UNDONE {
            handle
                .undo_last_user_message(session.clone())
                .await?
                .ok_or_eyre("There was no message to undo")?;
        }
        eyre::Ok(())
    })
    .await?;

    runtime::shutdown(handle).await?;
    let snapshot = Persistence::open(&history::database(directory))
        .await?
        .messages()
        .read_conversation(&session, usize::MAX)
        .await?
        .ok_or_eyre("The session disappeared")?;
    ensure!(
        snapshot.history.len() == STORED - 2 * UNDONE,
        "Undo left {} messages",
        snapshot.history.len()
    );
    Ok(())
}
