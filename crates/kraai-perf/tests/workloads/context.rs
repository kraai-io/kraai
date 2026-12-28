use baseline_perf::section_async;
use color_eyre::eyre::{OptionExt, Result, ensure};
use kraai_persistence::Persistence;
use kraai_types::{ContextStateMutation, OpenFileScope};

use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::{self, history, runtime};

#[tokio::test]
async fn refresh_changed_files() -> Result<()> {
    refresh(true).await
}

#[tokio::test]
async fn refresh_unchanged_files() -> Result<()> {
    refresh(false).await
}

async fn refresh(change: bool) -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(vec![
        Reply::Text("ready".into()),
        Reply::Text("done".into()),
    ])
    .await?;
    runtime::prepare(directory, &server.url)?;
    let workspace = runtime::workspace(directory);
    let handle = runtime::start(directory).await?;
    let session = runtime::create_session(&handle, directory).await?;
    let store = Persistence::open(&history::database(directory)).await?;
    let count = if change { 256 } else { 16 };
    let lines = if change { 12 } else { 2048 };
    let paths: Vec<_> = (0..count)
        .map(|index| workspace.join(format!("module_{index}.txt")))
        .collect();
    let contents = "testing a context refresh\n".repeat(lines);
    for path in &paths {
        std::fs::write(path, format!("initial-file-version\n{contents}"))?;
    }
    let opened = paths
        .iter()
        .map(|path| ContextStateMutation::OpenFile {
            path: path.clone(),
            scope: OpenFileScope::Workspace {
                root: workspace.clone(),
            },
        })
        .collect();
    store
        .context()
        .append_runtime(&session, "fixture", opened)
        .await?;
    runtime::run_turn(&handle, &session).await?;
    let layout = || async {
        let document = store.context().load(&session).await?;
        document
            .layouts
            .0
            .into_iter()
            .find_map(|layout| layout.submitted)
            .ok_or_eyre("Missing submitted layout")
    };
    let before = layout().await?;
    if change {
        for path in paths {
            std::fs::write(path, format!("updated-file-version\n{contents}"))?;
        }
    }

    section_async(runtime::run_turn(&handle, &session)).await?;

    let after = layout().await?;
    ensure!(
        before.items.len() > count && after.items.starts_with(&before.items),
        "The file snapshots did not form a reusable prefix"
    );
    let prompts = server.prompts().await;
    let prompt = prompts.last().ok_or_eyre("No follow-up request")?;
    ensure!(
        prompts.len() == 2
            && prompt.matches("initial-file-version").count() == count
            && prompt.matches("updated-file-version").count() == if change { count } else { 0 },
        "The number of file versions in the follow-up changed"
    );
    runtime::shutdown(handle).await
}
