use std::path::Path;

use baseline_perf::section;
use color_eyre::eyre::{self, Result, ensure};

use crate::fixtures::model::ModelServer;
use crate::fixtures::terminal::{COLUMNS, FIRST_KEY, Terminal};
use crate::fixtures::{self, conversation, history, runtime};

const DOWN: &str = "\x1b[B";
const HOME: &str = "\x1b[H";
const END: &str = "\x1b[F";
const PAGE_UP: &str = "\x1b[5~";

const PAGES: usize = 64;
const STEPS: u16 = 16;
const GUTTER: u16 = 3;

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn open() -> Result<()> {
    let directory = fixtures::directory()?;
    let _server = store(directory.path()).await?;
    let mut terminal = list_chats(directory.path())?;

    section(|| open_listed(&mut terminal))?;

    terminal.terminate()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn scroll() -> Result<()> {
    let directory = fixtures::directory()?;
    let _server = store(directory.path()).await?;
    let mut terminal = list_chats(directory.path())?;
    open_listed(&mut terminal)?;
    load_older(&mut terminal)?;

    let mut pages = Vec::with_capacity(PAGES);
    section(|| {
        for key in (FIRST_KEY..).take(PAGES) {
            let start = terminal.waited();
            terminal.press_and_type(PAGE_UP, key)?;
            pages.push(start..terminal.waited());
        }
        eyre::Ok(())
    })?;

    let mut oldest = conversation::EXCHANGES - 1;
    for batch in pages.chunks(16) {
        let start = batch.first().unwrap().start;
        let end = batch.last().unwrap().end;
        let drawn = String::from_utf8_lossy(&terminal.drawn_since(start)[..end - start]);
        let previous = oldest;
        let mut passed = 0;
        for exchange in (0..previous).rev() {
            if drawn.contains(conversation::mark(exchange)) {
                oldest = exchange;
                passed += 1;
            }
        }
        ensure!(
            passed >= 3,
            "Scrolling past exchange {previous} drew only {passed} older exchanges"
        );
    }
    terminal.terminate()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn resize() -> Result<()> {
    let directory = fixtures::directory()?;
    let _server = store(directory.path()).await?;
    let mut terminal = list_chats(directory.path())?;
    open_listed(&mut terminal)?;
    load_older(&mut terminal)?;

    let widths = (1..=STEPS).map(|step| COLUMNS - step);
    let drawn = section(|| {
        let mut drawn = Vec::new();
        for (columns, key) in widths.zip(FIRST_KEY..) {
            let start = terminal.waited();
            terminal.resize(columns)?;
            terminal.type_and_wait(key)?;
            drawn.push((columns, start..terminal.waited()));
        }
        eyre::Ok(drawn)
    })?;

    for (columns, range) in drawn {
        let drawn = terminal.drawn_since(range.start);
        let drawn = String::from_utf8_lossy(drawn.get(..range.len()).unwrap_or_default());
        let width = longest_rule(&drawn);
        ensure!(
            width == usize::from(columns - GUTTER),
            "The last reply was drawn {width} columns wide in a terminal of {columns}"
        );
    }
    terminal.terminate()
}

async fn store(directory: &Path) -> Result<ModelServer> {
    let server = ModelServer::start(Vec::new()).await?;
    runtime::prepare(directory, &server.url)?;
    conversation::store(directory).await?;
    Ok(server)
}

fn list_chats(directory: &Path) -> Result<Terminal> {
    let mut terminal = Terminal::spawn(directory, None)?;
    terminal.wait_until_open()?;
    terminal.press("/sessions\r")?;
    terminal.wait_for(history::TITLE.encode_utf8(&mut [0; 4]))?;
    Ok(terminal)
}

fn open_listed(terminal: &mut Terminal) -> Result<()> {
    terminal.press(&format!("{DOWN}\r"))?;
    wait_for_exchange(terminal, conversation::EXCHANGES - 1)
}

/// The TUI loads the older part of a chat only after drawing its end.
fn load_older(terminal: &mut Terminal) -> Result<()> {
    terminal.press(HOME)?;
    wait_for_exchange(terminal, 0)?;
    terminal.press(END)?;
    wait_for_exchange(terminal, conversation::EXCHANGES - 1)
}

fn wait_for_exchange(terminal: &mut Terminal, exchange: usize) -> Result<()> {
    terminal.wait_for(conversation::mark(exchange).encode_utf8(&mut [0; 4]))
}

fn longest_rule(drawn: &str) -> usize {
    drawn
        .split(|character| character != conversation::RULE)
        .map(|run| run.chars().count())
        .max()
        .unwrap_or_default()
}
