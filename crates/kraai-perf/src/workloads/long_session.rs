use color_eyre::eyre::{Result, ensure};
use kraai_persistence::Persistence;
use kraai_runtime::{RuntimeHandle, SessionSnapshot};
use kraai_types::SessionId;

use crate::benchmark::{Benchmark, Context};
use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::{history, runtime};

const MESSAGES: usize = 400;
const MESSAGE_BYTES: usize = 2 * 1024;
const REPLY: &str = "Done.";

pub(super) struct Case;

pub(super) struct Fixture {
    handle: RuntimeHandle,
    session: SessionId,
    _server: ModelServer,
}

impl Benchmark for Case {
    type Fixture = Fixture;
    type Output = SessionSnapshot;

    const NAME: &str = "long-session-turn";
    const OPERATIONS: u64 = 1;
    const DESCRIPTION: &str = "Run one short turn in a session that already holds 400 messages of 2 KiB, then load the session snapshot";
    const FIXTURES: &[&[u8]] = &[
        include_bytes!("../fixtures/runtime.rs"),
        crate::fixtures::model::SOURCE,
        history::SOURCE,
    ];

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let server = ModelServer::start(vec![Reply::Text(REPLY.into())]).await?;
        runtime::prepare(&context.directory, &server.url)?;
        let persistence =
            Persistence::open(&runtime::storage(&context.directory).join("data")).await?;
        let session =
            history::create_session(&persistence, &runtime::workspace(&context.directory)).await?;
        let contents = (0..MESSAGES)
            .map(|index| history::content(index, MESSAGE_BYTES))
            .collect();
        history::append(&persistence, &session, contents).await?;
        drop(persistence);
        let handle = runtime::start(&context.directory).await?;
        Ok(Fixture {
            handle,
            session,
            _server: server,
        })
    }

    async fn run(_context: &Context, fixture: &mut Self::Fixture) -> Result<Self::Output> {
        runtime::run_turn(&fixture.handle, &fixture.session).await?;
        Ok(fixture
            .handle
            .get_session_snapshot(fixture.session.clone())
            .await?)
    }

    async fn verify(
        _context: &Context,
        fixture: Self::Fixture,
        snapshot: Self::Output,
    ) -> Result<()> {
        ensure!(
            snapshot.older_history.is_some(),
            "The session did not keep its long history"
        );
        let messages = runtime::latest_messages(&fixture.handle, &fixture.session).await?;
        ensure!(
            messages
                .last()
                .is_some_and(|reply| reply.content.display_text() == REPLY),
            "The turn did not store its reply"
        );
        runtime::shutdown(fixture.handle).await
    }
}
