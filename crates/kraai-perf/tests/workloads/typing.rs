use baseline_perf::section;
use color_eyre::eyre::{self, OptionExt, Result, bail, ensure};
use kraai_runtime::{Event, RuntimeEvent};
use kraai_test_support::hang_guard;
use kraai_types::{AssistantItem, SessionId};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use crate::fixtures::model::{Delta, MODEL, ModelServer, PROVIDER, Reply};
use crate::fixtures::terminal::{FIRST_KEY, Terminal};
use crate::fixtures::{self, conversation, runtime, text};

const KEYS: usize = 64;
const BATCH: usize = 16;
const REPLY_BYTES: usize = 64 * 1024;
const DRAFT_BYTES: usize = 100 * 1024;
const DRAFT_LINE: &str = "The parser reads the input and keeps the offset of every token in it.\n";
const SHOWN: char = '◆';

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn during_markdown_reply() -> Result<()> {
    type_during(text::markdown(REPLY_BYTES), text::markdown_word).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn during_code_reply() -> Result<()> {
    type_during(text::code(REPLY_BYTES), text::code_word).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn during_table_reply() -> Result<()> {
    type_during(table(REPLY_BYTES), table_word).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn while_background_agents_stream() -> Result<()> {
    hang_guard(type_with_background_agents()).await?
}

async fn type_with_background_agents() -> Result<()> {
    const AGENTS: usize = 4;

    let directory = fixtures::directory()?;
    let directory = directory.path();
    let mut expected = SHOWN.to_string();
    let (senders, replies): (Vec<_>, Vec<_>) = (0..AGENTS)
        .map(|_| {
            let (send, deltas) = mpsc::channel(BATCH);
            let reply = Reply::Unfinished {
                text: expected.clone(),
                deltas,
            };
            (send, reply)
        })
        .unzip();
    let server = ModelServer::start(replies).await?;
    runtime::prepare(directory, &server.url)?;
    let mut terminal = Terminal::spawn(directory, None)?;
    terminal.wait_for(MODEL)?;
    terminal.type_and_wait('é')?;

    let handle = kraai_perf::client(directory)
        .connect_shared_on(&tokio::runtime::Handle::current(), runtime::PROGRAM.into());
    let mut agents = Vec::new();
    for _ in 0..AGENTS {
        let session = runtime::create_session(&handle, directory).await?;
        let events = handle.subscribe_session(&session);
        handle
            .send_message(
                session.clone(),
                "Stream the fixed reply".into(),
                MODEL.into(),
                PROVIDER.into(),
                Default::default(),
            )
            .await?;
        agents.push((session, events));
    }
    wait_for_agents(&mut agents, SHOWN).await?;

    let chunk = text::markdown(REPLY_BYTES / KEYS);
    let mut keys = FIRST_KEY..;
    for first in (0..KEYS).step_by(BATCH) {
        let end = (first + BATCH).min(KEYS);
        let mut batch = Vec::<[Delta; AGENTS]>::new();
        for index in first..end {
            let text = format!("{chunk}{}", conversation::mark(index));
            expected.push_str(&text);
            batch.push(std::array::from_fn(|_| Delta::new(&text)));
        }
        section(|| {
            for (deltas, key) in batch.into_iter().zip(&mut keys) {
                for (send, delta) in senders.iter().zip(deltas) {
                    send.try_send(delta)?;
                }
                terminal.type_and_wait(key)?;
            }
            eyre::Ok(())
        })?;
        wait_for_agents(&mut agents, conversation::mark(end - 1)).await?;
    }

    terminal.terminate()?;
    for (session, _) in agents {
        ensure!(
            handle.cancel_turn(session.clone()).await?,
            "Background session {session} stopped early"
        );
        let messages = runtime::latest_messages(&handle, &session).await?;
        ensure!(
            messages
                .last()
                .is_some_and(|message| message.content.display_text() == expected),
            "Background session {session} lost streamed text"
        );
    }
    runtime::shutdown(handle).await
}

async fn wait_for_agents(
    agents: &mut [(SessionId, broadcast::Receiver<RuntimeEvent>)],
    marker: char,
) -> Result<()> {
    for (session, events) in agents {
        loop {
            let event = events.recv().await?.event;
            if matches!(
                &event,
                Event::ItemStarted {
                    item: AssistantItem::Text { text, .. },
                    ..
                }
                | Event::ItemDelta { delta: text, .. }
                    if text.contains(marker)
            ) {
                break;
            }
            if matches!(
                event,
                Event::StreamError { .. }
                    | Event::StreamCancelled { .. }
                    | Event::StreamComplete { .. }
                    | Event::SessionError { .. }
                    | Event::ServiceError { .. }
                    | Event::ProviderRetryScheduled { .. }
            ) {
                bail!("Background session {session} stopped streaming: {event:?}");
            }
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn after_long_draft() -> Result<()> {
    const REPLY: &str = "∎";

    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(vec![Reply::Text(REPLY.into())]).await?;
    runtime::prepare(directory, &server.url)?;
    let mut terminal = Terminal::spawn(directory, None)?;
    terminal.wait_for(MODEL)?;
    let draft = DRAFT_LINE.repeat(DRAFT_BYTES.div_ceil(DRAFT_LINE.len()));
    terminal.press(&format!("\x1b[200~{draft}{SHOWN}\x1b[201~"))?;
    terminal.wait_for(&SHOWN.to_string())?;
    terminal.type_and_wait('é')?;

    let keys: String = (FIRST_KEY..).take(KEYS).collect();
    section(|| {
        for key in keys.chars() {
            terminal.type_and_wait(key)?;
        }
        eyre::Ok(())
    })?;

    terminal.press("\r")?;
    terminal.wait_for(REPLY)?;
    terminal.terminate()?;
    let prompts = server.prompts().await;
    let [request] = prompts.as_slice() else {
        bail!("Expected one submission, got {}", prompts.len());
    };
    let (_, body) = request
        .split_once("\r\n\r\n")
        .ok_or_eyre("Missing request body")?;
    let request: Value = serde_json::from_str(body)?;
    let expected = json!({"role": "user", "content": format!("{draft}{SHOWN}é{keys}")});
    ensure!(
        request
            .get("messages")
            .and_then(Value::as_array)
            .is_some_and(|messages| messages.contains(&expected)),
        "The submitted draft differs from the pasted and typed text"
    );
    Ok(())
}

async fn type_during(mut text: String, next_word: fn(usize, char) -> String) -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    text.push_str(&next_word(0, SHOWN));
    let (send, deltas) = mpsc::channel(BATCH);
    let server = ModelServer::start(vec![Reply::Unfinished { text, deltas }]).await?;
    runtime::prepare(directory, &server.url)?;
    let mut terminal = Terminal::spawn(directory, Some("Stream the fixed reply"))?;
    terminal.wait_for(&SHOWN.to_string())?;
    terminal.type_and_wait('é')?;

    let mut keys = FIRST_KEY..;
    for first in (0..KEYS).step_by(BATCH) {
        let end = (first + BATCH).min(KEYS);
        let batch: Vec<_> = (first..end)
            .map(|index| Delta::new(&next_word(index + 1, conversation::mark(index))))
            .collect();
        let start = terminal.waited();
        section(|| {
            for (delta, key) in batch.into_iter().zip(&mut keys) {
                send.try_send(delta)?;
                terminal.type_and_wait(key)?;
            }
            eyre::Ok(())
        })?;

        let last = conversation::mark(end - 1);
        if !String::from_utf8_lossy(terminal.drawn_since(start)).contains(last) {
            terminal.wait_for(last.encode_utf8(&mut [0; 4]))?;
        }
        let drawn = String::from_utf8_lossy(terminal.drawn_since(start));
        for index in first..end {
            ensure!(
                drawn.contains(conversation::mark(index)),
                "The TUI skipped reply delta {index}"
            );
        }
    }
    terminal.terminate()
}

fn table(bytes: usize) -> String {
    let mut text = String::from(
        "[docs]: https://example.com/docs\n\n| option | default | source |\n| --- | --- | --- |\n",
    );
    for row in 0_usize.. {
        if text.len() >= bytes {
            break;
        }
        text.push_str(&format!(
            "| `option_{row}` | **{row}** | [reference][docs] |\n"
        ));
    }
    text
}

fn table_word(index: usize, marker: char) -> String {
    let word = text::WORD;
    if index % 3 == 2 {
        format!("| {word}{marker} |\n")
    } else {
        format!("| {word}{marker} ")
    }
}
