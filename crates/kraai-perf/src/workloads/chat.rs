use color_eyre::eyre::Result;

use crate::benchmark::Context;
use crate::fixtures::model::ModelServer;
use crate::fixtures::terminal::Terminal;
use crate::fixtures::{conversation, history, runtime};

pub(super) const SOURCES: &[&[u8]] = &[
    include_bytes!("chat.rs"),
    crate::fixtures::terminal::SOURCE,
    include_bytes!("../fixtures/runtime.rs"),
    crate::fixtures::model::SOURCE,
    conversation::SOURCE,
    history::SOURCE,
    crate::fixtures::text::SOURCE,
];

const DOWN: &str = "\x1b[B";
const HOME: &str = "\x1b[H";
const END: &str = "\x1b[F";

pub(super) struct Fixture {
    pub(super) terminal: Terminal,
    _server: ModelServer,
}

pub(super) async fn setup(context: &Context) -> Result<Fixture> {
    let server = ModelServer::start(Vec::new()).await?;
    runtime::prepare(&context.directory, &server.url)?;
    conversation::store(&context.directory).await?;
    let mut terminal = Terminal::spawn(&context.directory, None)?;
    terminal.wait_until_open()?;
    terminal.press("/sessions\r")?;
    terminal.wait_for(history::TITLE)?;
    Ok(Fixture {
        terminal,
        _server: server,
    })
}

pub(super) fn open(terminal: &mut Terminal) -> Result<()> {
    terminal.press(&format!("{DOWN}\r"))?;
    wait_for_exchange(terminal, conversation::EXCHANGES - 1)
}

/// The TUI loads the older part of a chat only after drawing its end.
pub(super) fn load_older(terminal: &mut Terminal) -> Result<()> {
    terminal.press(HOME)?;
    wait_for_exchange(terminal, 0)?;
    terminal.press(END)?;
    wait_for_exchange(terminal, conversation::EXCHANGES - 1)
}

fn wait_for_exchange(terminal: &mut Terminal, exchange: usize) -> Result<()> {
    terminal.wait_for(conversation::mark(exchange).encode_utf8(&mut [0; 4]))
}
