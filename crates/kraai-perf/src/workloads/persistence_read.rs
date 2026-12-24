use std::hint::black_box;

use color_eyre::eyre::{OptionExt, Result, ensure};
use kraai_agent::SNAPSHOT_HISTORY_LIMIT;
use kraai_persistence::{ConversationSnapshot, Persistence};
use kraai_types::SessionId;

use crate::benchmark::{Benchmark, Context};
use crate::fixtures::history;

const READS: usize = 16;
const MESSAGES: usize = 400;
const MESSAGE_BYTES: usize = 2 * 1024;

pub(super) struct Case;

pub(super) struct Fixture {
    persistence: Persistence,
    session: SessionId,
}

impl Benchmark for Case {
    type Fixture = Fixture;
    type Output = ConversationSnapshot;

    const NAME: &str = "persistence-read";
    const OPERATIONS: u64 = READS as u64;
    const DESCRIPTION: &str =
        "Read a stored conversation of 400 messages of 2 KiB as opening its chat does, 16 times";
    const FIXTURES: &[&[u8]] = &[history::SOURCE];

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let persistence = Persistence::open(&context.directory).await?;
        let session = history::create_session(&persistence, &context.directory).await?;
        let contents = (0..MESSAGES)
            .map(|index| history::content(index, MESSAGE_BYTES))
            .collect();
        history::append(&persistence, &session, contents).await?;
        drop(persistence);
        Ok(Fixture {
            persistence: Persistence::open(&context.directory).await?,
            session,
        })
    }

    async fn run(_context: &Context, fixture: &mut Self::Fixture) -> Result<Self::Output> {
        let mut last = None;
        for _ in 0..READS {
            last = black_box(
                fixture
                    .persistence
                    .messages()
                    .read_conversation(&fixture.session, SNAPSHOT_HISTORY_LIMIT)
                    .await?,
            );
        }
        last.ok_or_eyre("The stored conversation disappeared")
    }

    async fn verify(
        _context: &Context,
        _fixture: Self::Fixture,
        snapshot: Self::Output,
    ) -> Result<()> {
        ensure!(
            snapshot.history.len() == SNAPSHOT_HISTORY_LIMIT
                && snapshot.older.len() == MESSAGES - SNAPSHOT_HISTORY_LIMIT,
            "The stored conversation lost messages"
        );
        ensure!(
            snapshot
                .history
                .values()
                .all(|message| message.content.display_text().len() == MESSAGE_BYTES),
            "A stored message changed"
        );
        Ok(())
    }
}
