use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use baseline_perf::section_async;
use color_eyre::eyre::{OptionExt, Result, bail, ensure};
use futures::future::try_join_all;
use kraai_execution_types::ScriptExecutionStatus;
use kraai_persistence::{Persistence, SessionMeta, SessionStore};
use kraai_runtime::RuntimeStartupState;
use kraai_types::{AssistantItem, ConversationItem, Message, MessageStatus, SessionId};

use crate::context::open_files;
use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::{self, conversation, history, runtime};

const FILES: usize = 4;
const REVIEW: &str = "Review modules for ";
const SCRIPT: &str = "# timeout=30sec\nopen --raw changes.rs";
const DONE: &str = "Review complete.";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_server() -> Result<()> {
    run(4).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "runs 256 concurrent script turns, run alone with --ignored --nocapture"]
async fn shared_server_256() -> Result<()> {
    run(256).await
}

fn prefix() -> impl Iterator<Item = ConversationItem> {
    (0..256).map(|index| history::content(index, 512))
}

fn tail(session: &SessionId) -> Vec<ConversationItem> {
    vec![
        ConversationItem::User {
            content: format!("{REVIEW}{session}.").into(),
        },
        history::content(1, 512),
    ]
}

fn snapshot(index: usize, file: usize) -> String {
    format!("mod snapshot_{index}_{file} {{}}")
}

fn changes(index: usize) -> String {
    conversation::module_source(index * (FILES + 1) + FILES)
}

async fn prepare(directory: &Path, count: usize) -> Result<Vec<SessionId>> {
    let original = history::store(directory, prefix().collect(), None).await?;
    let store = Persistence::open(&history::database(directory)).await?;
    let base = store
        .sessions()
        .get(&original)
        .await?
        .ok_or_eyre("Missing history")?;
    let mut sessions = Vec::with_capacity(count);
    for index in 0..count {
        let session = SessionId::new(format!("agent-{index}"));
        let workspace = runtime::workspace(directory).join(session.as_str());
        std::fs::create_dir(&workspace)?;
        store
            .sessions()
            .save(&SessionMeta {
                id: session.clone(),
                revision: 0,
                workspace_dir: workspace.clone(),
                ..base.clone()
            })
            .await?;
        history::append(&store, &session, tail(&session)).await?;
        let mut paths = Vec::new();
        for file in 0..FILES {
            let path = workspace.join(format!("module_{file}.rs"));
            let source = conversation::module_source(index * (FILES + 1) + file);
            std::fs::write(&path, format!("{}\n{source}", snapshot(index, file)))?;
            paths.push(path);
        }
        open_files(&store, &session, &workspace, &paths).await?;
        std::fs::write(workspace.join("changes.rs"), changes(index))?;
        sessions.push(session);
    }
    Ok(sessions)
}

async fn run(count: usize) -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let mut remaining = count * 2;
    let server = ModelServer::responding(move |request| {
        remaining = remaining.checked_sub(1)?;
        if !request.contains(REVIEW) {
            return None;
        }
        Some(if request.contains("\"tool_call_id\"") {
            Reply::Text(DONE.into())
        } else {
            Reply::Script(SCRIPT.into())
        })
    })
    .await?;
    runtime::prepare(directory, &server.url)?;
    let sessions = prepare(directory, count).await?;
    let handle = kraai_perf::client(directory)
        .connect_shared_on(&tokio::runtime::Handle::current(), runtime::PROGRAM.into());
    let startup = handle.wait_for_startup().await?;
    ensure!(
        startup == RuntimeStartupState::ready(),
        "Shared runtime did not start: {startup:?}"
    );

    let start = Instant::now();
    section_async(try_join_all(
        sessions
            .iter()
            .map(|session| runtime::run_turn(&handle, session)),
    ))
    .await?;
    let elapsed = start.elapsed();

    let prompts = server.prompts().await;
    ensure!(prompts.len() == count * 2, "Unexpected request count");
    let mut requests = HashMap::<_, Vec<_>>::new();
    for prompt in &prompts {
        let (session, _) = prompt
            .split_once(REVIEW)
            .and_then(|(_, tail)| tail.split_once('.'))
            .ok_or_eyre("Missing session history")?;
        requests.entry(session).or_default().push(prompt.as_str());
    }
    for (index, session) in sessions.iter().enumerate() {
        let Some([first, followup]) = requests.get(session.as_str()).map(Vec::as_slice) else {
            bail!("Expected a script request and a followup for {session}");
        };
        let messages = runtime::latest_messages(&handle, session).await?;
        verify(session, index, &messages, first, followup)?;
    }
    runtime::shutdown(handle).await?;
    println!("{count} concurrent script turns in {elapsed:?}");
    Ok(())
}

fn verify(
    session: &SessionId,
    index: usize,
    messages: &[Message],
    first: &str,
    followup: &str,
) -> Result<()> {
    for prompt in [first, followup] {
        ensure!(
            prompt.matches("mod snapshot_").count() == FILES
                && (0..FILES).all(|file| prompt.contains(&snapshot(index, file))),
            "Wrong open files for {session}"
        );
    }
    let [.., user, call, result, reply] = messages else {
        bail!("Missing script turn for {session}");
    };
    let Some([AssistantItem::ScriptCall(script)]) = call.content.assistant_items() else {
        bail!("Missing script call for {session}");
    };
    let ConversationItem::ScriptResult {
        call_id,
        outcome,
        output,
        ..
    } = &result.content
    else {
        bail!("Missing script result for {session}");
    };
    ensure!(
        script.input == SCRIPT
            && script.call_id == *call_id
            && outcome.status == ScriptExecutionStatus::Completed
            && output.text_only().contains(&changes(index)),
        "Wrong script result for {session}: {outcome:?}, {}",
        output.text_only()
    );
    ensure!(
        matches!(user.content, ConversationItem::User { .. })
            && reply.status == MessageStatus::Complete
            && reply.content.display_text() == DONE,
        "Incomplete script turn for {session}"
    );
    let history = || prefix().chain(tail(session));
    ensure!(
        conversation::contains_messages(first, history())?
            && conversation::contains_messages(
                followup,
                history().chain([call.content.clone(), result.content.clone()])
            )?,
        "Missing history or tool exchange for {session}"
    );
    Ok(())
}
