use color_eyre::eyre::{OptionExt, Result, ensure};
use kraai_persistence::Persistence;
use kraai_types::{ConversationItem, MessageId, SessionId};

use crate::benchmark::{Benchmark, Context};
use crate::fixtures::history;

const MESSAGES: usize = 128;
const MESSAGE_BYTES: usize = 8 * 1024;

pub(super) struct Case;

pub(super) struct Fixture {
    persistence: Persistence,
    session: SessionId,
    contents: Vec<ConversationItem>,
}

impl Benchmark for Case {
    type Fixture = Fixture;
    type Output = Vec<MessageId>;

    const NAME: &str = "persistence-append";
    const OPERATIONS: u64 = MESSAGES as u64;
    const DESCRIPTION: &str = "Append 128 messages of 8 KiB to one session in an open database";
    const FIXTURES: &[&[u8]] = &[history::SOURCE];

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let persistence = Persistence::open(&context.directory).await?;
        let session = history::create_session(&persistence, &context.directory).await?;
        Ok(Fixture {
            persistence,
            session,
            contents: contents(),
        })
    }

    async fn run(_context: &Context, fixture: &mut Self::Fixture) -> Result<Self::Output> {
        history::append(
            &fixture.persistence,
            &fixture.session,
            std::mem::take(&mut fixture.contents),
        )
        .await
    }

    async fn verify(context: &Context, fixture: Self::Fixture, ids: Self::Output) -> Result<()> {
        let Fixture {
            persistence,
            session,
            ..
        } = fixture;
        drop(persistence);
        let snapshot = Persistence::open(&context.directory)
            .await?
            .messages()
            .read_conversation(&session, usize::MAX)
            .await?
            .ok_or_eyre("Appended conversation disappeared after reopening")?;
        ensure!(
            ids.len() == MESSAGES && snapshot.history.len() == MESSAGES,
            "Appended history lost messages"
        );
        ensure!(
            snapshot.session.tip_id.as_ref() == ids.last(),
            "Appended history has the wrong tip"
        );
        let mut parent = None;
        for (id, content) in ids.into_iter().zip(contents()) {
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
}

fn contents() -> Vec<ConversationItem> {
    (0..MESSAGES)
        .map(|index| history::content(index, MESSAGE_BYTES))
        .collect()
}
