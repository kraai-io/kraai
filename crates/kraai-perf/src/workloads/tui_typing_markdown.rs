use color_eyre::eyre::{OptionExt, Result};

use super::typing::{self, KEYS, REPLY_BYTES};
use crate::benchmark::{Benchmark, Context};
use crate::fixtures::text;

pub(super) struct Case;

impl Benchmark for Case {
    type Fixture = Option<typing::Fixture>;
    type Output = typing::Fixture;

    const NAME: &str = "tui-typing-markdown-reply";
    const OPERATIONS: u64 = KEYS as u64;
    const DESCRIPTION: &str = "Type 64 characters one after another, each once the last is drawn, while the TUI streams past 64 KiB of markdown; only wall time describes the TUI, since it is still running when CPU time is read";
    const FIXTURES: &[&[u8]] = typing::SOURCES;

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        typing::setup(context, text::markdown(REPLY_BYTES), text::markdown_word)
            .await
            .map(Some)
    }

    async fn run(_context: &Context, fixture: &mut Self::Fixture) -> Result<Self::Output> {
        typing::run(
            fixture
                .take()
                .ok_or_eyre("Typing fixture was already used")?,
        )
        .await
    }

    async fn verify(
        _context: &Context,
        _fixture: Self::Fixture,
        output: Self::Output,
    ) -> Result<()> {
        typing::verify(output)
    }
}
