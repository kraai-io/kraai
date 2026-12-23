use color_eyre::eyre::{Result, ensure};

use crate::benchmark::{Benchmark, Context};
use crate::fixtures::model::ModelServer;
use crate::fixtures::runtime;
use crate::fixtures::terminal::{self, Terminal};

pub(super) struct Case;

impl Benchmark for Case {
    type Fixture = ModelServer;
    type Output = Terminal;

    const NAME: &str = "tui-startup";
    const OPERATIONS: u64 = 1;
    const DESCRIPTION: &str = "Relaunch the TUI in a terminal on an existing database and type one character, until that character is drawn; child CPU covers the TUI until it is terminated directly after";
    const FIXTURES: &[&[u8]] = &[
        terminal::SOURCE,
        include_bytes!("../fixtures/runtime.rs"),
        crate::fixtures::model::SOURCE,
    ];

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let server = ModelServer::start(Vec::new()).await?;
        runtime::prepare(&context.directory, &server.url)?;
        let handle = runtime::start(&context.directory).await?;
        runtime::shutdown(handle).await?;
        Ok(server)
    }

    async fn run(context: &Context, _fixture: &mut Self::Fixture) -> Result<Self::Output> {
        let mut terminal = Terminal::spawn(&context.directory, None)?;
        terminal.wait_until_open()?;
        terminal.type_and_wait('é')?;
        Ok(terminal)
    }

    fn reap(terminal: &mut Self::Output) -> Result<()> {
        terminal.terminate()
    }

    async fn verify(
        context: &Context,
        _fixture: Self::Fixture,
        _terminal: Self::Output,
    ) -> Result<()> {
        ensure!(
            runtime::storage(&context.directory).join("data").is_dir(),
            "The TUI ran without the prepared database"
        );
        Ok(())
    }
}
