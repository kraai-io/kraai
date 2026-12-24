use color_eyre::eyre::{OptionExt, Result};

use super::typing::{self, KEYS, REPLY_BYTES};
use crate::benchmark::{Benchmark, Context};
use crate::fixtures::text;

pub(super) struct Case;

impl Benchmark for Case {
    type Fixture = Option<typing::Fixture>;
    type Output = typing::Fixture;

    const NAME: &str = "tui-typing-table-reply";
    const OPERATIONS: u64 = KEYS as u64;
    const DESCRIPTION: &str = "Type 64 characters one after another, each once the last is drawn, while the TUI streams one table of defined links past 64 KiB; only wall time describes the TUI, since it is still running when CPU time is read";
    const FIXTURES: &[&[u8]] = typing::SOURCES;

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        typing::setup(context, table(REPLY_BYTES), table_word)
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

fn table(bytes: usize) -> String {
    let mut text = String::from(
        "[docs]: https://example.com/docs\n\n| option | default | source |\n| --- | --- | --- |\n",
    );
    for row in 0_usize.. {
        if text.len() >= bytes {
            break;
        }
        text.push_str(&format!(
            "| `option_{row}` | **{row}** | [reference][docs] |\n"
        ));
    }
    text
}

fn table_word(index: usize) -> String {
    let word = text::WORD;
    if index % 3 == 2 {
        format!("| {word} |\n")
    } else {
        format!("| {word} ")
    }
}
