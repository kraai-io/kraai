use std::hint::black_box;

use baseline_perf::section_async;
use color_eyre::eyre::{self, OptionExt, Result, ensure};
use kraai_agent::SNAPSHOT_HISTORY_LIMIT;
use kraai_persistence::Persistence;
use kraai_types::ConversationItem;

use crate::fixtures::{self, history};

const APPENDED: usize = 128;
const APPENDED_BYTES: usize = 8 * 1024;
const READS: usize = 16;
const STORED: usize = 400;
const STORED_BYTES: usize = 2 * 1024;

fn contents(messages: usize, bytes: usize) -> Vec<ConversationItem> {
    (0..messages)
        .map(|index| history::content(index, bytes))
        .collect()
}

#[tokio::test]
async fn append() -> Result<()> {
    let directory = fixtures::directory()?;
    let persistence = Persistence::open(directory.path()).await?;
    let session = history::create_session(&persistence, directory.path()).await?;

    let messages = contents(APPENDED, APPENDED_BYTES);

    let ids = section_async(history::append(&persistence, &session, messages)).await?;

    drop(persistence);
    let snapshot = Persistence::open(directory.path())
        .await?
        .messages()
        .read_conversation(&session, usize::MAX)
        .await?
        .ok_or_eyre("Appended conversation disappeared after reopening")?;
    ensure!(
        ids.len() == APPENDED && snapshot.history.len() == APPENDED,
        "Appended history lost messages"
    );
    ensure!(
        snapshot.session.tip_id.as_ref() == ids.last(),
        "Appended history has the wrong tip"
    );
    let mut parent = None;
    for (id, content) in ids.into_iter().zip(contents(APPENDED, APPENDED_BYTES)) {
        ensure!(
            snapshot
                .history
                .get(&id)
                .is_some_and(|stored| stored.parent_id == parent && stored.content == content),
            "An appended message changed"
        );
        parent = Some(id);
    }
    Ok(())
}

#[tokio::test]
async fn read() -> Result<()> {
    let directory = fixtures::directory()?;
    let session = history::store(directory.path(), contents(STORED, STORED_BYTES), None).await?;
    let persistence = Persistence::open(&history::database(directory.path())).await?;

    let last = section_async(async {
        let mut last = None;
        for _ in 0..READS {
            last = black_box(
                persistence
                    .messages()
                    .read_conversation(&session, SNAPSHOT_HISTORY_LIMIT)
                    .await?,
            );
        }
        eyre::Ok(last)
    })
    .await?;

    let snapshot = last.ok_or_eyre("The stored conversation disappeared")?;
    let tip = snapshot
        .session
        .tip_id
        .ok_or_eyre("The stored conversation is empty")?;
    let stored = persistence
        .messages()
        .read_history(&tip, usize::MAX)
        .await?;
    ensure!(
        snapshot.history.len() == SNAPSHOT_HISTORY_LIMIT && stored.len() == STORED,
        "The stored conversation lost messages"
    );
    ensure!(
        snapshot
            .history
            .values()
            .all(|message| message.content.display_text().len() == STORED_BYTES),
        "A stored message changed"
    );
    Ok(())
}
