use std::path::{Path, PathBuf};

use baseline_perf::section_async;
use color_eyre::eyre::{OptionExt, Result, ensure};
use futures::future::try_join_all;
use kraai_persistence::{Persistence, SessionMeta, SessionStore};
use kraai_types::{
    ContextStateMutation, ConversationItem, MessageStatus, OpenFileScope, SessionId,
};

use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::{self, conversation, history, runtime};

pub(crate) async fn open_files(
    store: &Persistence,
    session: &SessionId,
    workspace: &Path,
    paths: &[PathBuf],
) -> Result<()> {
    let opened = paths
        .iter()
        .map(|path| ContextStateMutation::OpenFile {
            path: path.clone(),
            scope: OpenFileScope::Workspace {
                root: workspace.to_owned(),
            },
        })
        .collect();
    store
        .context()
        .append_runtime(session, "fixture", opened)
        .await?;
    Ok(())
}

#[tokio::test]
async fn concurrent_long_sessions() -> Result<()> {
    const SESSIONS: usize = 12;
    const FILES: usize = 8;
    const REPLY: &str = "Review complete.";

    let directory = fixtures::directory()?;
    let directory = directory.path();
    let replies = (0..SESSIONS).map(|_| Reply::Text(REPLY.into())).collect();
    let server = ModelServer::start(replies).await?;
    runtime::prepare(directory, &server.url)?;
    let workspace = runtime::workspace(directory);
    let prefix = || (0..256).map(|index| history::content(index, 512));
    let original = history::store(directory, prefix().collect(), None).await?;
    let store = Persistence::open(&history::database(directory)).await?;
    let base = store
        .sessions()
        .get(&original)
        .await?
        .ok_or_eyre("Missing original session")?;
    let marker = |index: usize, file: usize| format!("mod snapshot_{index}_{file} {{}}");
    let mut sessions = Vec::new();
    for index in 0..SESSIONS {
        let session = SessionId::new(format!("review-{index}"));
        store
            .sessions()
            .save(&SessionMeta {
                id: session.clone(),
                revision: 0,
                ..base.clone()
            })
            .await?;
        let tail = vec![
            ConversationItem::User {
                content: format!("Review module group {index}.").into(),
            },
            history::content(1, 512),
        ];
        history::append(&store, &session, tail.clone()).await?;
        let mut paths = Vec::new();
        for file in 0..FILES {
            let module = index * FILES + file;
            let path = workspace.join(format!("module_{module}.rs"));
            let source = conversation::module_source(module);
            std::fs::write(&path, format!("{}\n{source}", marker(index, file)))?;
            paths.push(path);
        }
        open_files(&store, &session, &workspace, &paths).await?;
        sessions.push((session, tail));
    }
    let handle = runtime::start(directory).await?;

    section_async(try_join_all(
        sessions
            .iter()
            .map(|(session, _)| runtime::run_turn(&handle, session)),
    ))
    .await?;

    let prompts = server.prompts().await;
    ensure!(prompts.len() == SESSIONS, "Unexpected request count");
    for (index, (session, tail)) in sessions.into_iter().enumerate() {
        let prompt = prompts
            .iter()
            .find(|prompt| prompt.contains(&marker(index, 0)))
            .ok_or_eyre("Missing session request")?;
        ensure!(
            prompt.matches("mod snapshot_").count() == FILES
                && (0..FILES).all(|file| prompt.contains(&marker(index, file))),
            "Wrong file snapshots for {session}"
        );
        ensure!(
            conversation::contains_messages(prompt, prefix().chain(tail.iter().cloned()))?,
            "Wrong history for {session}"
        );
        let messages = runtime::latest_messages(&handle, &session).await?;
        ensure!(
            matches!(
                messages.as_slice(),
                [.., review, answer, user, reply]
                    if review.content == tail[0]
                        && answer.content == tail[1]
                        && matches!(user.content, ConversationItem::User { .. })
                        && reply.status == MessageStatus::Complete
                        && reply.content.display_text() == REPLY
            ),
            "The reply did not extend {session}"
        );
    }
    runtime::shutdown(handle).await
}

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
    open_files(&store, &session, &workspace, &paths).await?;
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
