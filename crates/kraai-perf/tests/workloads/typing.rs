use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use baseline_perf::section;
use color_eyre::eyre::{self, OptionExt, Result, bail, ensure};
use kraai_runtime::{Event, RuntimeEventReceiver, RuntimeHandle};
use kraai_test_support::{HANG_TIMEOUT, hang_guard};
use kraai_types::{AssistantItem, SessionId};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::fixtures::model::{Delta, MODEL, ModelServer, PROVIDER, Reply};
use crate::fixtures::terminal::{FIRST_KEY, Terminal};
use crate::fixtures::{self, conversation, runtime, text};

const KEYS: usize = 64;
const BATCH: usize = 16;
const REPLY_BYTES: usize = 64 * 1024;
const DRAFT_BYTES: usize = 100 * 1024;
const DRAFT_LINE: &str = "The parser reads the input and keeps the offset of every token in it.\n";
const SHOWN: char = '◆';
const TARGET_SENDS_PER_SECOND: u32 = 40;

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
    let (_server, mut terminal, handle, mut agents) =
        start_background_agents(directory.path(), AGENTS).await?;
    let mut expected = SHOWN.to_string();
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
                for (agent, delta) in agents.iter().zip(deltas) {
                    agent.send.try_send(delta)?;
                }
                terminal.type_and_wait(key)?;
            }
            eyre::Ok(())
        })?;
        for agent in &mut agents {
            agent.wait_for(conversation::mark(end - 1)).await?;
        }
    }

    terminal.terminate()?;
    for agent in agents {
        agent.verify(&handle, &expected).await?;
    }
    runtime::shutdown(handle).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "streams 64 background sessions, run alone with --ignored --nocapture"]
async fn while_many_background_agents_stream() -> Result<()> {
    hang_guard(measure_loaded_typing::<64>(false)).await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "types for ten seconds with 256 streams producing 40 small deltas per second each"]
async fn sustained_typing() -> Result<()> {
    hang_guard(measure_loaded_typing::<256>(true)).await?
}

async fn measure_loaded_typing<const AGENTS: usize>(paced: bool) -> Result<()> {
    const SAMPLES: usize = 256;

    let directory = fixtures::directory()?;
    let (_server, mut terminal, handle, agents) =
        start_background_agents(directory.path(), AGENTS).await?;
    let stop = CancellationToken::new();
    let mut streams = JoinSet::new();
    let (ready, mut started) = mpsc::channel(AGENTS);
    for (index, mut agent) in agents.into_iter().enumerate() {
        let stop = stop.clone();
        let mut notify = Some(ready.clone());
        streams.spawn(async move {
            let chunk = if paced {
                String::new()
            } else {
                text::markdown(256)
            };
            let interval = Duration::from_secs(1) / TARGET_SENDS_PER_SECOND;
            let mut ticks = tokio::time::interval_at(
                tokio::time::Instant::now() + interval * index as u32 / AGENTS as u32,
                interval,
            );
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut expected = SHOWN.to_string();
            let mut markers = Vec::new();
            while !stop.is_cancelled() {
                if paced {
                    ticks.tick().await;
                }
                let marker = conversation::mark(markers.len() * AGENTS + index);
                let delta = format!("{chunk}{marker}");
                let payload = Delta::new(&delta);
                let sent = Instant::now();
                agent.send.try_send(payload)?;
                agent.wait_for(marker).await?;
                markers.push((sent, Instant::now()));
                expected.push_str(&delta);
                if let Some(ready) = notify.take() {
                    ready.try_send(())?;
                }
            }
            eyre::Ok((agent, expected, markers))
        });
    }
    drop(ready);
    for _ in 0..AGENTS {
        started
            .recv()
            .await
            .ok_or_eyre("Background stream failed to start")?;
    }

    let mut latency = Vec::with_capacity(SAMPLES);
    let start = Instant::now();
    for key in (FIRST_KEY..).take(SAMPLES) {
        ensure!(start.elapsed() < HANG_TIMEOUT, "Typing timed out");
        if paced {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let pressed = Instant::now();
        section(|| terminal.type_and_wait(key))?;
        latency.push(pressed.elapsed().as_micros());
    }
    let end = Instant::now();
    stop.cancel();
    terminal.terminate()?;

    let mut progress = Vec::with_capacity(AGENTS);
    let mut min_sends = usize::MAX;
    let mut delivery = Vec::new();
    while let Some(result) = streams.join_next().await {
        let (agent, expected, markers) = result??;
        let (sent, observed) = record_markers(markers, start..end, &mut delivery);
        min_sends = min_sends.min(sent);
        ensure!(
            observed > 0,
            "Session {} stalled during typing",
            agent.session
        );
        progress.push(observed);
        agent.verify(&handle, &expected).await?;
    }
    runtime::shutdown(handle).await?;
    let elapsed = end.duration_since(start);
    let min_rate = min_sends as f64 / elapsed.as_secs_f64();
    let mean_rate = delivery.len() as f64 / AGENTS as f64 / elapsed.as_secs_f64();
    ensure!(!delivery.is_empty(), "No markers sent during typing");
    delivery.sort_unstable();
    latency.sort_unstable();
    let percentile = |p: usize| latency[(latency.len() * p).div_ceil(100) - 1];
    println!(
        "{}",
        json!({
            "agents": progress.len(),
            "markers_during_typing": progress.iter().sum::<usize>(),
            "min_markers_per_agent": progress.iter().min(),
            "sends_per_second_per_agent": mean_rate,
            "min_sends_per_second_per_agent": min_rate,
            "delivery_p95_us": delivery[(delivery.len() * 95).div_ceil(100) - 1],
            "typing_ms": elapsed.as_millis(),
            "key_us": {
                "n": latency.len(), "p50": percentile(50), "p95": percentile(95),
                "p99": percentile(99), "max": latency.last(),
            },
        })
    );
    if paced {
        check_paced_load(min_rate)?;
    }
    Ok(())
}

fn record_markers(
    markers: Vec<(Instant, Instant)>,
    window: Range<Instant>,
    delivery: &mut Vec<u128>,
) -> (usize, usize) {
    let previous = delivery.len();
    let mut observed = 0;
    for (sent, received) in markers {
        if window.contains(&sent) {
            delivery.push(received.duration_since(sent).as_micros());
        }
        if window.contains(&received) {
            observed += 1;
        }
    }
    (delivery.len() - previous, observed)
}

fn check_paced_load(min_rate: f64) -> Result<()> {
    let minimum = f64::from(TARGET_SENDS_PER_SECOND) * 0.9;
    ensure!(
        min_rate >= minimum,
        "Underloaded run: slowest agent sent {min_rate:.2} markers/s, \
         minimum {minimum}, target {TARGET_SENDS_PER_SECOND}"
    );
    Ok(())
}

#[test]
#[ignore = "fixture check, not a timed workload"]
fn delivery_tracks_sends_and_progress_tracks_completions() {
    let origin = Instant::now();
    let at = |us| origin + Duration::from_micros(us);
    let mut delivery = Vec::new();
    let first = vec![(at(0), at(10)), (at(10), at(12)), (at(19), at(25))];
    let second = vec![(at(13), at(20)), (at(20), at(26))];
    assert_eq!(record_markers(first, at(10)..at(20), &mut delivery), (2, 2));
    assert_eq!(
        record_markers(second, at(10)..at(20), &mut delivery),
        (1, 0)
    );
    assert_eq!(delivery, [2, 6, 7]);
}

#[test]
#[ignore = "fixture check, not a timed workload"]
fn paced_load_tolerates_jitter_but_rejects_underload() {
    assert!(check_paced_load(36.0).is_ok());
    assert!(check_paced_load(35.9).is_err());
}

struct BackgroundAgent {
    session: SessionId,
    events: RuntimeEventReceiver,
    send: mpsc::Sender<Delta>,
}

async fn start_background_agents(
    directory: &Path,
    count: usize,
) -> Result<(ModelServer, Terminal, RuntimeHandle, Vec<BackgroundAgent>)> {
    let (senders, replies): (Vec<_>, Vec<_>) = (0..count)
        .map(|_| {
            let (send, deltas) = mpsc::channel(BATCH);
            let reply = Reply::Unfinished {
                text: SHOWN.to_string(),
                deltas,
            };
            (send, reply)
        })
        .unzip();
    let server = ModelServer::start(replies)?;
    runtime::prepare(directory, &server.url)?;
    let mut terminal = Terminal::spawn(directory, None)?;
    terminal.wait_for(MODEL)?;
    terminal.type_and_wait('é')?;

    let handle = kraai_perf::client(directory)
        .connect_shared_on(&tokio::runtime::Handle::current(), runtime::PROGRAM.into());
    let mut agents = Vec::with_capacity(count);
    for send in senders {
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
        let mut agent = BackgroundAgent {
            session,
            events,
            send,
        };
        agent.wait_for(SHOWN).await?;
        agents.push(agent);
    }
    Ok((server, terminal, handle, agents))
}

impl BackgroundAgent {
    async fn verify(&self, handle: &RuntimeHandle, expected: &str) -> Result<()> {
        let session = &self.session;
        ensure!(
            handle.cancel_turn(session.clone()).await?,
            "Background session {session} stopped early"
        );
        let messages = runtime::latest_messages(handle, session).await?;
        ensure!(
            messages
                .last()
                .is_some_and(|message| message.content.display_text() == expected),
            "Background session {session} lost streamed text"
        );
        Ok(())
    }

    async fn wait_for(&mut self, marker: char) -> Result<()> {
        loop {
            let event = self.events.recv().await?.event;
            if matches!(
                &event,
                Event::ItemStarted {
                    item: AssistantItem::Text { text, .. },
                    ..
                }
                | Event::ItemDelta { delta: text, .. }
                    if text.contains(marker)
            ) {
                return Ok(());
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
                bail!(
                    "Background session {} stopped streaming: {event:?}",
                    self.session
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn after_long_draft() -> Result<()> {
    const REPLY: &str = "∎";

    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(vec![Reply::Text(REPLY.into())])?;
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
    let server = ModelServer::start(vec![Reply::Unfinished { text, deltas }])?;
    runtime::prepare(directory, &server.url)?;
    let prompt = "Stream the fixed reply";
    let mut terminal = Terminal::spawn(directory, Some(prompt))?;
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
    terminal.terminate()?;
    ensure!(
        matches!(server.prompts().await.as_slice(), [request] if request.contains(prompt)),
        "Unexpected model request while typing"
    );
    Ok(())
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
