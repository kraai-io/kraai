use color_eyre::eyre::{Result, ensure};
use kraai_runtime::RuntimeHandle;
use kraai_types::SessionId;

use crate::benchmark::{Benchmark, Context};
use crate::fixtures::model::{self, ModelServer};
use crate::fixtures::runtime;

pub(super) struct Case;

impl Benchmark for Case {
    type Fixture = ModelServer;
    type Output = (RuntimeHandle, SessionId);

    const NAME: &str = "runtime-first-session";
    const OPERATIONS: u64 = 1;
    const DESCRIPTION: &str = "Relaunch the runtime on an existing database with an offline provider, wait until it is ready and create the session for a first message";
    const FIXTURES: &[&[u8]] = runtime::SOURCES;

    async fn setup(context: &Context) -> Result<Self::Fixture> {
        let server = ModelServer::start(Vec::new()).await?;
        runtime::prepare(&context.directory, &server.url)?;
        let handle = runtime::start(&context.directory).await?;
        runtime::create_session(&handle, &context.directory).await?;
        runtime::shutdown(handle).await?;
        Ok(server)
    }

    async fn run(context: &Context, _fixture: &mut Self::Fixture) -> Result<Self::Output> {
        let handle = runtime::start(&context.directory).await?;
        let session = runtime::create_session(&handle, &context.directory).await?;
        Ok((handle, session))
    }

    async fn verify(
        _context: &Context,
        _fixture: Self::Fixture,
        output: Self::Output,
    ) -> Result<()> {
        let (handle, session) = output;
        let models = handle.list_models().await?;
        ensure!(
            models
                .get(model::PROVIDER)
                .is_some_and(|models| models.iter().any(|known| known.id == model::MODEL)),
            "Offline model was not listed"
        );
        let snapshot = handle.get_session_snapshot(session.clone()).await?;
        ensure!(
            snapshot.session.id == session && snapshot.history.is_empty(),
            "Relaunch did not create an empty session"
        );
        runtime::shutdown(handle).await
    }
}
