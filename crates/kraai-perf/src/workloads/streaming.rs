use color_eyre::eyre::{Result, ensure};
use kraai_runtime::RuntimeHandle;
use kraai_types::{MessageStatus, SessionId};

use crate::benchmark::{Benchmark, Context};
use crate::fixtures::model::{DELTA_BYTES, ModelServer, Reply};
use crate::fixtures::{runtime, text};

const REPLY_BYTES: usize = 256 * 1024;

pub(super) struct Case;

pub(super) struct Fixture {
    handle: RuntimeHandle,
    session: SessionId,
    _server: ModelServer,
}

fn reply() -> String {
    let mut text = text::markdown(REPLY_BYTES);
    text.truncate(REPLY_BYTES);
    text
}

impl Benchmark for Case {
    type Fixture = Fixture;
    type Output = ();

    const NAME: &str = "streaming-response";
    const OPERATIONS: u64 = (REPLY_BYTES / DELTA_BYTES) as u64;
    const DESCRIPTION: &str = "Run one turn through the runtime whose reply is 256 KiB of server-sent events with 128 bytes of text each";
    const FIXTURES: &[&[u8]] = runtime::SOURCES;

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let server = ModelServer::start(vec![Reply::Text(reply())]).await?;
        runtime::prepare(&context.directory, &server.url)?;
        let handle = runtime::start(&context.directory).await?;
        let session = runtime::create_session(&handle, &context.directory).await?;
        Ok(Fixture {
            handle,
            session,
            _server: server,
        })
    }

    async fn run(_context: &Context, fixture: &mut Self::Fixture) -> Result<Self::Output> {
        runtime::run_turn(&fixture.handle, &fixture.session).await
    }

    async fn verify(
        _context: &Context,
        fixture: Self::Fixture,
        _output: Self::Output,
    ) -> Result<()> {
        let messages = runtime::latest_messages(&fixture.handle, &fixture.session).await?;
        ensure!(
            messages
                .last()
                .is_some_and(|reply| reply.status == MessageStatus::Complete
                    && reply.content.display_text() == self::reply()),
            "The stored reply does not match the streamed text"
        );
        runtime::shutdown(fixture.handle).await
    }
}
