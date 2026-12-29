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
async fn bulk_append() -> Result<()> {
    const BATCH: usize = 800;
    let directory = fixtures::directory()?;
    let persistence = Persistence::open(directory.path()).await?;
    let session = history::create_session(&persistence, directory.path()).await?;
    let messages = history::new_messages(contents(BATCH, STORED_BYTES), None);
    let appended = section_async(
        persistence
            .conversations()
            .append_messages(&session, None, messages, None, None),
    )
    .await?;
    let tip = appended
        .messages
        .last()
        .ok_or_eyre("Missing batch tip")?
        .id
        .clone();
    drop(appended);
    drop(persistence);
    let reopened = Persistence::open(directory.path()).await?;
    let snapshot = reopened
        .messages()
        .read_conversation(&session, BATCH)
        .await?
        .ok_or_eyre("Missing session after bulk append")?;
    ensure!(
        snapshot.session.tip_id == Some(tip.clone()),
        "Incorrect batch tip"
    );
    let mut next = Some(tip);
    for index in (0..BATCH).rev() {
        let id = next.ok_or_eyre("Short batch history")?;
        let message = snapshot
            .history
            .get(&id)
            .ok_or_eyre("Missing batch message")?;
        ensure!(
            message.content == history::content(index, STORED_BYTES),
            "Changed batch content"
        );
        next = message.parent_id.clone();
    }
    ensure!(next.is_none(), "Unexpected history before batch");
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

#[tokio::test]
async fn concurrent_agent_writes() -> Result<()> {
    use kraai_persistence::SessionStore;
    use kraai_types::SessionId;
    use tokio::task::JoinSet;

    const AGENTS: usize = 16;
    const ROUNDS: usize = 12;

    let directory = fixtures::directory()?;
    let mut agents = Vec::new();
    let mut sessions = Vec::new();
    for index in 0..AGENTS {
        let client = Persistence::open(directory.path()).await?;
        let id = SessionId::new(format!("agent-{index}"));
        let session = kraai_persistence::SessionMeta {
            revision: 0,
            id: id.clone(),
            tip_id: None,
            workspace_dir: directory.path().to_owned(),
            created_at: 1,
            updated_at: 1,
            title: None,
            selected_profile_id: None,
            selected_model: None,
        };
        client.sessions().save(&session).await?;
        client.sessions().claim_turn(&id).await?;
        sessions.push(id.clone());
        agents.push((client, id));
    }
    let agents = section_async(async {
        let mut writers = JoinSet::new();
        for (client, id) in agents {
            writers.spawn(async move {
                for index in 0..ROUNDS {
                    history::append(&client, &id, vec![history::content(index, 2048)]).await?;
                    client.sessions().renew_turn(&id).await?;
                }
                eyre::Ok(client)
            });
        }
        let mut clients = Vec::new();
        while let Some(result) = writers.join_next().await {
            clients.push(result??);
        }
        eyre::Ok(clients)
    })
    .await?;
    let observer = agents.first().ok_or_eyre("Missing clients")?;
    for session in sessions {
        let snapshot = observer
            .messages()
            .read_conversation(&session, ROUNDS + 1)
            .await?
            .ok_or_eyre("Missing session")?;
        ensure!(snapshot.history.len() == ROUNDS, "Agent lost messages");
    }
    Ok(())
}
