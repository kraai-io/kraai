use color_eyre::eyre::{Result, ensure};
use kraai_execution_types::ScriptExecutionStatus;
use kraai_runtime::RuntimeHandle;
use kraai_types::{ConversationItem, SessionId};

use crate::benchmark::{Benchmark, Context};
use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::{conversation, runtime};

const SCRIPTS: usize = 12;
const REPLY: &str = "Done.";

pub(super) struct Case;

pub(super) struct Fixture {
    handle: RuntimeHandle,
    session: SessionId,
    server: ModelServer,
}

fn file(script: usize) -> String {
    format!("notes_{script}.rs")
}

/// Differs from every stored listing, because Kraai abridges output that repeats one.
fn source(script: usize) -> String {
    conversation::module_source(conversation::EXCHANGES + script)
}

impl Benchmark for Case {
    type Fixture = Fixture;
    type Output = ();

    const NAME: &str = "long-session-scripts";
    const OPERATIONS: u64 = SCRIPTS as u64;
    const DESCRIPTION: &str = "Run one turn in which the model reads 12 files with one sandboxed script after another and then replies, in a session that already holds 800 messages of prompts, script calls, script output and Markdown";
    const FIXTURES: &[&[u8]] = &[
        include_bytes!("../fixtures/runtime.rs"),
        crate::fixtures::model::SOURCE,
        conversation::SOURCE,
        crate::fixtures::history::SOURCE,
        crate::fixtures::text::SOURCE,
    ];

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let replies = (0..SCRIPTS)
            .map(|script| Reply::Script(format!("# timeout=30sec\nopen --raw {}", file(script))))
            .chain([Reply::Text(REPLY.into())])
            .collect();
        let server = ModelServer::start(replies).await?;
        runtime::prepare(&context.directory, &server.url)?;
        for script in 0..SCRIPTS {
            std::fs::write(
                runtime::workspace(&context.directory).join(file(script)),
                source(script),
            )?;
        }
        let session = conversation::store(&context.directory).await?;
        let handle = runtime::start(&context.directory).await?;
        Ok(Fixture {
            handle,
            session,
            server,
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
        let outputs: Vec<_> = messages
            .iter()
            .rev()
            .take_while(|message| !matches!(message.content, ConversationItem::User { .. }))
            .filter_map(|message| {
                if let ConversationItem::ScriptResult {
                    outcome, output, ..
                } = &message.content
                {
                    Some((outcome.status, output.text_only()))
                } else {
                    None
                }
            })
            .collect();
        ensure!(
            outputs.len() == SCRIPTS,
            "The turn has {} script results",
            outputs.len()
        );
        for (script, (status, output)) in (0..SCRIPTS).rev().zip(&outputs) {
            ensure!(
                *status == ScriptExecutionStatus::Completed && output.contains(&source(script)),
                "Script {script} did not read its file: {status:?}, {output}"
            );
        }
        ensure!(
            messages
                .last()
                .is_some_and(|reply| reply.content.display_text() == REPLY),
            "The turn did not continue after its scripts"
        );
        let prompts = fixture.server.prompts().await;
        ensure!(
            prompts.len() == SCRIPTS + 1,
            "The turn took {} requests",
            prompts.len()
        );
        for prompt in &prompts {
            ensure!(
                conversation::is_whole_in(prompt)?,
                "A request did not carry the whole history"
            );
        }
        runtime::shutdown(fixture.handle).await
    }
}
