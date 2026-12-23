use color_eyre::eyre::{Result, ensure};

use super::chat;
use crate::benchmark::{Benchmark, Context};
use crate::fixtures::conversation;
use crate::fixtures::terminal::FIRST_KEY;

const PAGES: u32 = 64;
const PAGE_UP: &str = "\x1b[5~";
const EXCHANGES_PASSED: usize = 12;

pub(super) struct Case;

fn exchanges_in(text: &str) -> usize {
    (0..conversation::EXCHANGES)
        .filter(|exchange| text.contains(conversation::mark(*exchange)))
        .count()
}

impl Benchmark for Case {
    type Fixture = chat::Fixture;
    type Output = usize;

    const NAME: &str = "tui-scroll-chat";
    const OPERATIONS: u64 = PAGES as u64;
    const DESCRIPTION: &str = "Scroll up 64 pages in an open TUI chat of 800 messages, one after another, each once the last is drawn; only wall time describes the TUI, since it is still running when CPU time is read";
    const FIXTURES: &[&[u8]] = chat::SOURCES;

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let mut fixture = chat::setup(context).await?;
        chat::open(&mut fixture.terminal)?;
        chat::load_older(&mut fixture.terminal)?;
        Ok(fixture)
    }

    async fn run(_context: &Context, fixture: &mut Self::Fixture) -> Result<Self::Output> {
        let start = fixture.terminal.waited();
        for key in (FIRST_KEY..).take(PAGES as usize) {
            fixture.terminal.press_and_type(PAGE_UP, key)?;
        }
        Ok(start)
    }

    async fn verify(
        _context: &Context,
        mut fixture: Self::Fixture,
        start: Self::Output,
    ) -> Result<()> {
        let drawn = String::from_utf8_lossy(fixture.terminal.drawn_since(start));
        let passed = exchanges_in(&drawn);
        ensure!(
            passed >= EXCHANGES_PASSED,
            "Scrolling drew only {passed} exchanges"
        );
        fixture.terminal.terminate()
    }
}
