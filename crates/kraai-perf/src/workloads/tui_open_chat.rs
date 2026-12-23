use color_eyre::eyre::Result;

use super::chat;
use crate::benchmark::{Benchmark, Context};

pub(super) struct Case;

impl Benchmark for Case {
    type Fixture = chat::Fixture;
    type Output = ();

    const NAME: &str = "tui-open-chat";
    const OPERATIONS: u64 = 1;
    const DESCRIPTION: &str = "Open a stored chat of 800 messages of prompts, script calls, script output and Markdown from the TUI's session list, until the end of its last reply is drawn; only wall time describes the TUI, since it is still running when CPU time is read";
    const FIXTURES: &[&[u8]] = chat::SOURCES;

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        chat::setup(context).await
    }

    async fn run(_context: &Context, fixture: &mut Self::Fixture) -> Result<Self::Output> {
        chat::open(&mut fixture.terminal)
    }

    async fn verify(
        _context: &Context,
        mut fixture: Self::Fixture,
        _output: Self::Output,
    ) -> Result<()> {
        chat::load_older(&mut fixture.terminal)?;
        fixture.terminal.terminate()
    }
}
