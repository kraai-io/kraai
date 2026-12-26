use std::hint::black_box;

use baseline_perf::section_async;
use color_eyre::eyre::{self, OptionExt, Result, ensure};
use kraai_agent::SNAPSHOT_HISTORY_LIMIT;
use kraai_persistence::{Persistence, next_id};
use kraai_types::{MessageId, ModelId, ProviderId, RequestUsage, SessionId, TokenUsage};

use crate::fixtures::{self, history, model};

const MESSAGES: usize = 60;
const MESSAGE_BYTES: usize = 2 * 1024;
const OTHER_CHATS: usize = 100;
const REFRESHES: usize = 16;
const REQUESTS: usize = 30;

#[tokio::test]
async fn one_of_many_chats() -> Result<()> {
    let directory = fixtures::directory()?;
    let persistence = Persistence::open(directory.path()).await?;
    let session = history::create_session(&persistence, directory.path()).await?;
    let contents = (0..MESSAGES)
        .map(|index| history::content(index, MESSAGE_BYTES))
        .collect();
    history::append(&persistence, &session, contents).await?;
    save_requests(&persistence, &session).await?;
    for chat in 0..OTHER_CHATS {
        save_requests(&persistence, &SessionId::new(format!("other-{chat}"))).await?;
    }

    let last = section_async(async {
        let mut last = None;
        for _ in 0..REFRESHES {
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

    let snapshot = last.ok_or_eyre("The chat disappeared")?;
    ensure!(
        snapshot.history.len() == MESSAGES && snapshot.requests.len() == REQUESTS,
        "The chat has {} messages and {} requests",
        snapshot.history.len(),
        snapshot.requests.len()
    );
    Ok(())
}

async fn save_requests(persistence: &Persistence, session: &SessionId) -> Result<()> {
    for _ in 0..REQUESTS {
        let request = RequestUsage {
            message_id: MessageId::new(next_id()),
            provider_id: ProviderId::new(model::PROVIDER),
            model_id: ModelId::new(model::MODEL),
            started_at: 1,
            subscription: false,
            unpriced_attempts: 0,
            usage: Some(TokenUsage {
                total_tokens: 90_600,
                input_tokens: 2_000,
                output_tokens: 600,
                cache_read_tokens: 88_000,
                ..TokenUsage::default()
            }),
        };
        persistence.usage().save(session, &request).await?;
    }
    Ok(())
}
