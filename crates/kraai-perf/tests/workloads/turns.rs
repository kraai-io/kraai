use baseline_perf::section_async;
use color_eyre::eyre::{self, Result, ensure};
use kraai_execution_types::ScriptExecutionStatus;
use kraai_types::{ConversationItem, Message, MessageStatus};

use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::{self, conversation, history, runtime, text};

const DONE: &str = "Done.";
const NOTE: &str = "performance note";
const SCRIPTS: usize = 12;
const STORED: usize = 400;
const STORED_BYTES: usize = 2 * 1024;
const STREAMED_BYTES: usize = 256 * 1024;

#[tokio::test]
async fn streamed_reply() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let mut reply = text::markdown(STREAMED_BYTES);
    reply.truncate(STREAMED_BYTES);
    let server = ModelServer::start(vec![Reply::Text(reply.clone())])?;
    runtime::prepare(directory, &server.url)?;
    let handle = runtime::start(directory).await?;
    let session = runtime::create_session(&handle, directory).await?;

    section_async(runtime::run_turn(&handle, &session)).await?;

    let messages = runtime::latest_messages(&handle, &session).await?;
    ensure!(
        messages.last().is_some_and(|message| {
            message.status == MessageStatus::Complete && message.content.display_text() == reply
        }),
        "The stored reply does not match the streamed text"
    );
    runtime::shutdown(handle).await
}

#[tokio::test]
async fn long_session() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(vec![Reply::Text(DONE.into())])?;
    runtime::prepare(directory, &server.url)?;
    let contents = (0..STORED)
        .map(|index| history::content(index, STORED_BYTES))
        .collect();
    let session = history::store(directory, contents, None).await?;
    let handle = runtime::start(directory).await?;

    let snapshot = section_async(async {
        runtime::run_turn(&handle, &session).await?;
        eyre::Ok(handle.get_session_snapshot(session.clone()).await?)
    })
    .await?;

    ensure!(
        snapshot.older_history.is_some(),
        "The session did not keep its long history"
    );
    let prompts = server.prompts().await;
    let expected = (0..STORED).map(|index| history::content(index, STORED_BYTES));
    ensure!(
        prompts.len() == 1 && conversation::contains_messages(&prompts[0], expected)?,
        "The model did not receive the stored conversation"
    );
    let messages = runtime::latest_messages(&handle, &session).await?;
    ensure!(
        messages
            .last()
            .is_some_and(|message| message.content.display_text() == DONE),
        "The turn did not store its reply"
    );
    runtime::shutdown(handle).await
}

fn prepare_scripts(directory: &std::path::Path, url: &str) -> Result<()> {
    runtime::prepare(directory, url)?;
    let config = runtime::workspace(directory).join(".kraai");
    std::fs::create_dir(&config)?;
    std::fs::write(
        config.join("agents.toml"),
        r#"[[profiles]]
id = "coding"
extends = "coding"
environment = "minimal"
nushell_startup = "clean"
"#,
    )?;
    Ok(())
}

#[tokio::test]
async fn script() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(vec![
        Reply::Script("# timeout=30sec\nopen --raw note.txt".into()),
        Reply::Text(DONE.into()),
    ])?;
    prepare_scripts(directory, &server.url)?;
    std::fs::write(runtime::workspace(directory).join("note.txt"), NOTE)?;
    let handle = runtime::start(directory).await?;
    let session = runtime::create_session(&handle, directory).await?;

    section_async(runtime::run_turn(&handle, &session)).await?;

    let messages = runtime::latest_messages(&handle, &session).await?;
    ensure_scripts_read(&messages, &[NOTE.into()])?;
    runtime::shutdown(handle).await
}

#[tokio::test]
async fn long_session_scripts() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let file = |script| format!("notes_{script}.rs");
    // Kraai abridges output that repeats a stored listing, so these continue after the last one.
    let sources: Vec<_> = (0..SCRIPTS)
        .map(|script| conversation::module_source(conversation::EXCHANGES + script))
        .collect();
    let replies = (0..SCRIPTS)
        .map(|script| Reply::Script(format!("# timeout=30sec\nopen --raw {}", file(script))))
        .chain([Reply::Text(DONE.into())])
        .collect();
    let server = ModelServer::start(replies)?;
    prepare_scripts(directory, &server.url)?;
    for (script, source) in sources.iter().enumerate() {
        std::fs::write(runtime::workspace(directory).join(file(script)), source)?;
    }
    let session = conversation::store(directory).await?;
    let handle = runtime::start(directory).await?;

    section_async(runtime::run_turn(&handle, &session)).await?;

    let messages = runtime::latest_messages(&handle, &session).await?;
    ensure_scripts_read(&messages, &sources)?;
    let prompts = server.prompts().await;
    ensure!(
        prompts.len() == SCRIPTS + 1,
        "The turn took {} requests",
        prompts.len()
    );
    for prompt in &prompts {
        ensure!(
            conversation::is_whole_in(prompt)?,
            "A request did not carry the whole history"
        );
    }
    runtime::shutdown(handle).await
}

fn ensure_scripts_read(messages: &[Message], sources: &[String]) -> Result<()> {
    let start = messages
        .iter()
        .rposition(|message| matches!(message.content, ConversationItem::User { .. }))
        .unwrap_or_default();
    let outputs: Vec<_> = messages
        .iter()
        .skip(start)
        .filter_map(|message| {
            if let ConversationItem::ScriptResult {
                outcome, output, ..
            } = &message.content
            {
                Some((outcome.status, output.text_only()))
            } else {
                None
            }
        })
        .collect();
    ensure!(
        outputs.len() == sources.len(),
        "The turn has {} script results",
        outputs.len()
    );
    for ((status, output), source) in outputs.iter().zip(sources) {
        ensure!(
            *status == ScriptExecutionStatus::Completed && output.contains(source),
            "A script did not read its file: {status:?}, {output}"
        );
    }
    ensure!(
        messages
            .last()
            .is_some_and(|reply| reply.content.display_text() == DONE),
        "The turn did not continue after its scripts"
    );
    Ok(())
}
