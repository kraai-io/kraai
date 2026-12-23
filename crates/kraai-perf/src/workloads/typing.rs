use color_eyre::eyre::{Result, ensure};

use crate::benchmark::Context;
use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::terminal::Terminal;
use crate::fixtures::{runtime, text};

pub(super) const KEYS: u32 = 64;
pub(super) const REPLY_BYTES: usize = 64 * 1024;
pub(super) const SOURCES: &[&[u8]] = &[
    include_bytes!("typing.rs"),
    crate::fixtures::terminal::SOURCE,
    include_bytes!("../fixtures/runtime.rs"),
    crate::fixtures::model::SOURCE,
    crate::fixtures::text::SOURCE,
];

const SHOWN: char = '◆';
const FIRST_KEY: char = 'А';

pub(super) struct Fixture {
    terminal: Terminal,
    halfway: usize,
    _server: ModelServer,
}

pub(super) async fn setup(
    context: &Context,
    mut text: String,
    next_word: fn(usize) -> String,
) -> Result<Fixture> {
    text.push_str(&format!("{SHOWN}\n"));
    let server = ModelServer::start(vec![Reply::Unfinished { text, next_word }]).await?;
    runtime::prepare(&context.directory, &server.url)?;
    let mut terminal = Terminal::spawn(&context.directory, Some("Stream the fixed reply"))?;
    let terminal = tokio::task::spawn_blocking(move || {
        terminal.wait_for(&SHOWN.to_string()).map(|()| terminal)
    })
    .await??;
    server.resume();
    Ok(Fixture {
        terminal,
        halfway: 0,
        _server: server,
    })
}

pub(super) async fn run(fixture: Fixture) -> Result<Fixture> {
    tokio::task::spawn_blocking(move || {
        let mut fixture = fixture;
        for (index, key) in (FIRST_KEY..).take(KEYS as usize).enumerate() {
            if index == KEYS as usize / 2 {
                fixture.halfway = fixture.terminal.waited();
            }
            fixture.terminal.type_and_wait(key)?;
        }
        Ok(fixture)
    })
    .await?
}

pub(super) fn verify(mut fixture: Fixture) -> Result<()> {
    ensure!(
        fixture
            .terminal
            .drawn_since(fixture.halfway)
            .windows(text::WORD.len())
            .any(|drawn| drawn == text::WORD.as_bytes()),
        "The reply stopped being drawn before typing finished"
    );
    fixture.terminal.terminate()
}
