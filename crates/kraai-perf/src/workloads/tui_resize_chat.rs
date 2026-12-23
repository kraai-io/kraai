use color_eyre::eyre::{Result, ensure};

use super::chat;
use crate::benchmark::{Benchmark, Context};
use crate::fixtures::conversation;
use crate::fixtures::terminal::{COLUMNS, FIRST_KEY};

const STEPS: u16 = 16;
const GUTTER: u16 = 3;

pub(super) struct Case;

impl Benchmark for Case {
    type Fixture = chat::Fixture;
    type Output = Vec<usize>;

    const NAME: &str = "tui-resize-chat";
    const OPERATIONS: u64 = STEPS as u64;
    const DESCRIPTION: &str = "Narrow the terminal by one column 16 times with a TUI chat of 800 messages open, each once the chat is drawn at the last width; only wall time describes the TUI, since it is still running when CPU time is read";
    const FIXTURES: &[&[u8]] = chat::SOURCES;

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let mut fixture = chat::setup(context).await?;
        chat::open(&mut fixture.terminal)?;
        chat::load_older(&mut fixture.terminal)?;
        Ok(fixture)
    }

    async fn run(_context: &Context, fixture: &mut Self::Fixture) -> Result<Self::Output> {
        let mut starts = Vec::with_capacity(usize::from(STEPS));
        for (columns, key) in widths().zip(FIRST_KEY..) {
            starts.push(fixture.terminal.waited());
            fixture.terminal.resize(columns)?;
            fixture.terminal.type_and_wait(key)?;
        }
        Ok(starts)
    }

    async fn verify(
        _context: &Context,
        mut fixture: Self::Fixture,
        starts: Self::Output,
    ) -> Result<()> {
        let ends = starts
            .iter()
            .copied()
            .skip(1)
            .chain([fixture.terminal.waited()]);
        for ((columns, start), end) in widths().zip(starts.iter().copied()).zip(ends) {
            let drawn = fixture.terminal.drawn_since(start);
            let drawn = String::from_utf8_lossy(drawn.get(..end - start).unwrap_or_default());
            let width = longest_rule(&drawn);
            ensure!(
                width == usize::from(columns - GUTTER),
                "The last reply was drawn {width} columns wide in a terminal of {columns}"
            );
        }
        fixture.terminal.terminate()
    }
}

fn longest_rule(drawn: &str) -> usize {
    drawn
        .split(|character| character != conversation::RULE)
        .map(|run| run.chars().count())
        .max()
        .unwrap_or_default()
}

fn widths() -> impl Iterator<Item = u16> {
    (1..=STEPS).map(|step| COLUMNS - step)
}
