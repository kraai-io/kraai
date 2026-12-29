use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use baseline_perf::section_async;
use color_eyre::eyre::{OptionExt, Result, bail, ensure};
use futures::future::try_join_all;
use kraai_execution_types::ScriptExecutionStatus;
use kraai_persistence::{Persistence, SessionMeta, SessionStore};
use kraai_runtime::{RuntimeHandle, RuntimeStartupState};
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

fn module(index: usize, file: usize) -> String {
    let source = conversation::module_source(index * (FILES + 1) + file);
    format!("{}\n{source}", snapshot(index, file))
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
            std::fs::write(&path, module(index, file))?;
            paths.push(path);
        }
        open_files(&store, &session, &workspace, &paths).await?;
        std::fs::write(workspace.join("changes.rs"), changes(index))?;
        sessions.push(session);
    }
    Ok(sessions)
}

async fn connect(directory: &Path) -> Result<RuntimeHandle> {
    let handle = kraai_perf::client(directory)
        .connect_shared_on(&tokio::runtime::Handle::current(), runtime::PROGRAM.into());
    let startup = handle.wait_for_startup().await?;
    ensure!(
        startup == RuntimeStartupState::ready(),
        "Shared runtime did not start: {startup:?}"
    );
    Ok(handle)
}

fn request_session(prompt: &str) -> Option<&str> {
    let (_, tail) = prompt.split_once(REVIEW)?;
    Some(tail.split_once('.')?.0)
}

fn by_session(prompts: &[String]) -> Result<HashMap<&str, Vec<&str>>> {
    let mut requests = HashMap::<_, Vec<_>>::new();
    for prompt in prompts {
        let session = request_session(prompt).ok_or_eyre("Missing session history")?;
        requests.entry(session).or_default().push(prompt.as_str());
    }
    Ok(requests)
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
    })?;
    runtime::prepare(directory, &server.url)?;
    let sessions = prepare(directory, count).await?;
    let handle = connect(directory).await?;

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
    let requests = by_session(&prompts)?;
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
    let exchange = verify_turn(session, messages, SCRIPT, &changes(index))?;
    let history = || prefix().chain(tail(session));
    ensure!(
        conversation::contains_messages(first, history())?
            && conversation::contains_messages(
                followup,
                history().chain(exchange.map(Clone::clone))
            )?,
        "Missing history or tool exchange for {session}"
    );
    Ok(())
}

fn verify_turn<'a>(
    session: &SessionId,
    messages: &'a [Message],
    input: &str,
    expected: &str,
) -> Result<[&'a ConversationItem; 2]> {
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
        script.input == input
            && script.call_id == *call_id
            && outcome.status == ScriptExecutionStatus::Completed
            && output.text_only().contains(expected),
        "Wrong script result for {session}: {outcome:?}, {}",
        output.text_only()
    );
    ensure!(
        matches!(user.content, ConversationItem::User { .. })
            && reply.status == MessageStatus::Complete
            && reply.content.display_text() == DONE,
        "Incomplete script turn for {session}"
    );
    Ok([&call.content, &result.content])
}

const EDIT_SESSIONS: usize = 16;
const ROUNDS: usize = 12;
const ORIGINAL: &str = "    input.get(offset..)?.find('#').map(|end| end + offset + 1)";
const FIXED: &str = "    input.get(offset..)?.find('#').map(|end| end + offset)";

fn edit_script(round: usize) -> String {
    let line = 3 + 4 * round;
    let function = round + 1;
    format!(
        r#"kraai-edit-file module_0.rs [
    {{start_line: {line}, end_line: {line}, old_text: "{ORIGINAL}\n", new_text: "{FIXED}\n"}}
]
let updated = (open --raw module_1.rs | str replace "{ORIGINAL}" "{FIXED}")
$updated | save --raw --force module_1.rs
open --raw module_1.rs | split row 'pub fn ' | get {function} | str trim"#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "repeated concurrent file edits, run alone with --release --ignored --nocapture"]
async fn sustained_shared_server_edits() -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let mut counts = HashMap::<String, usize>::new();
    let server = ModelServer::responding(move |request| {
        let count = counts.entry(request_session(request)?.into()).or_default();
        let round = *count / 2;
        if round >= ROUNDS {
            return None;
        }
        *count += 1;
        Some(if count.is_multiple_of(2) {
            Reply::Text(DONE.into())
        } else {
            Reply::Script(edit_script(round))
        })
    })?;
    runtime::prepare(directory, &server.url)?;
    let sessions = prepare(directory, EDIT_SESSIONS).await?;
    let handle = connect(directory).await?;

    let start = Instant::now();
    for round in 1..=ROUNDS {
        let batch = Instant::now();
        section_async(try_join_all(
            sessions
                .iter()
                .map(|session| runtime::run_turn(&handle, session)),
        ))
        .await?;
        println!(
            "round {round}: {EDIT_SESSIONS} concurrent edits in {:?}",
            batch.elapsed()
        );
    }
    let elapsed = start.elapsed();
    runtime::shutdown(handle).await?;

    let store = Persistence::open(&history::database(directory)).await?;
    let prompts = server.prompts().await;
    drop(server);
    let requests = by_session(&prompts)?;
    ensure!(requests.len() == EDIT_SESSIONS, "Unexpected session count");
    for (index, session) in sessions.iter().enumerate() {
        let prompts = requests
            .get(session.as_str())
            .ok_or_eyre("Missing requests")?;
        let tip = store
            .sessions()
            .get(session)
            .await?
            .and_then(|meta| meta.tip_id)
            .ok_or_eyre("Missing persisted tip")?;
        let mut messages = store.messages().read_history(&tip, usize::MAX).await?;
        messages.reverse();
        verify_edits(session, index, &messages, prompts)?;
        let workspace = runtime::workspace(directory).join(session.as_str());
        for file in 0..FILES {
            let source = module(index, file);
            let expected = if file < 2 {
                source.replacen(ORIGINAL, FIXED, ROUNDS)
            } else {
                source
            };
            ensure!(
                std::fs::read_to_string(workspace.join(format!("module_{file}.rs")))? == expected,
                "Wrong contents for {session} module {file}"
            );
        }
    }
    println!("{} edit turns in {elapsed:?}", EDIT_SESSIONS * ROUNDS);
    Ok(())
}

fn verify_edits(
    session: &SessionId,
    index: usize,
    messages: &[Message],
    prompts: &[&str],
) -> Result<()> {
    let seed = prefix().chain(tail(session)).collect::<Vec<_>>();
    ensure!(
        messages.len() == seed.len() + ROUNDS * 4
            && messages
                .iter()
                .all(|message| message.status == MessageStatus::Complete)
            && messages
                .iter()
                .take(seed.len())
                .map(|message| &message.content)
                .eq(&seed)
            && prompts.len() == ROUNDS * 2,
        "Wrong persisted history or request count for {session}"
    );
    let source = module(index, 1);
    let mut before = source
        .lines()
        .enumerate()
        .map(|(index, line)| format!("{}|{line}", index + 1))
        .collect::<Vec<_>>()
        .join(r"\n");
    let (turns, _) = messages[seed.len()..].as_chunks::<4>();
    let (pairs, _) = prompts.as_chunks::<2>();
    for (round, (turn, [first, followup])) in turns.iter().zip(pairs).enumerate() {
        let signature = source
            .lines()
            .nth(1 + 4 * round)
            .ok_or_eyre("Missing function")?;
        let expected = format!("{signature}\n{FIXED}");
        verify_turn(
            session,
            turn,
            &edit_script(round),
            expected.trim_start_matches("pub fn "),
        )?;
        let after = before.replacen(ORIGINAL, FIXED, 1);
        ensure!(
            first.contains(&before) && !first.contains(&after) && followup.contains(&after),
            "Missing context refresh for {session} round {round}"
        );
        before = after;
        let history = |count| {
            messages
                .iter()
                .take(count)
                .map(|message| message.content.clone())
        };
        let through_user = seed.len() + round * 4 + 1;
        ensure!(
            conversation::contains_messages(first, history(through_user))?
                && conversation::contains_messages(followup, history(through_user + 2))?,
            "Wrong model history for {session} round {round}"
        );
    }
    Ok(())
}
