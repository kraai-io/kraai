use color_eyre::eyre::{Result, ensure};
use kraai_execution_types::ScriptExecutionStatus;
use kraai_runtime::RuntimeHandle;
use kraai_types::{ConversationItem, SessionId};

use crate::benchmark::{Benchmark, Context};
use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::runtime;

const SCRIPT: &str = "# timeout=30sec\nopen --raw note.txt";
const NOTE: &str = "performance note";
const REPLY: &str = "Done.";

pub(super) struct Case;

pub(super) struct Fixture {
    handle: RuntimeHandle,
    session: SessionId,
    _server: ModelServer,
}

impl Benchmark for Case {
    type Fixture = Fixture;
    type Output = ();

    const NAME: &str = "script-turn";
    const OPERATIONS: u64 = 1;
    const DESCRIPTION: &str = "Run one turn in which the model reads a file with a sandboxed script, the first in the process, and then replies";
    const FIXTURES: &[&[u8]] = runtime::SOURCES;

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let server = ModelServer::start(vec![
            Reply::Script(SCRIPT.into()),
            Reply::Text(REPLY.into()),
        ])
        .await?;
        runtime::prepare(&context.directory, &server.url)?;
        std::fs::write(
            runtime::workspace(&context.directory).join("note.txt"),
            NOTE,
        )?;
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
        let result = messages.iter().find_map(|message| {
            if let ConversationItem::ScriptResult {
                outcome, output, ..
            } = &message.content
            {
                Some((outcome.status, output.text_only().into_owned()))
            } else {
                None
            }
        });
        ensure!(
            result.as_ref().is_some_and(|(status, output)| {
                *status == ScriptExecutionStatus::Completed && output.contains(NOTE)
            }),
            "The script did not read its file: {result:?}"
        );
        ensure!(
            messages
                .last()
                .is_some_and(|reply| reply.content.display_text() == REPLY),
            "The turn did not continue after its script"
        );
        runtime::shutdown(fixture.handle).await
    }
}
