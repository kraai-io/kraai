use std::collections::HashSet;
use std::time::Instant;

use kraai_runtime::{RuntimeHandle, RuntimeStartupState, SessionActivity};
use kraai_types::{MessageId, MessageStatus, SessionId};
use tokio::sync::mpsc;

use super::*;
use crate::fixtures::model::Delta;

const CLIENTS: usize = 16;
const IDLE: usize = 128;
const STREAMS: usize = 8;
const RECONNECTING: usize = 4;
const CYCLES: usize = 8;
const LAYOUT: Layout = Layout::SocketClients;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "reconnects active ACP clients alongside 2048 idle sessions and 128 live streams"]
async fn reconnect_during_streams() -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = runtime::workspace(directory);
    let mut replies = Vec::new();
    let senders = unfinished(&mut replies, CLIENTS * STREAMS);
    let mut interruptions = Vec::new();
    for cycle in 1..=CYCLES {
        interruptions.push(unfinished(&mut replies, RECONNECTING));
        replies.extend((0..RECONNECTING).map(|_| Reply::Text(format!("resumed {cycle}\n"))));
    }
    let server = ModelServer::start(replies)?;
    runtime::prepare(directory, &server.url)?;
    let observer = kraai_perf::client(directory)
        .connect_shared_on(&tokio::runtime::Handle::current(), runtime::PROGRAM.into());
    ensure!(
        hang_guard(observer.wait_for_startup()).await?? == RuntimeStartupState::ready(),
        "Shared runtime did not start"
    );
    let mut agents = hang_guard(try_join_all(
        (0..CLIENTS + RECONNECTING).map(|_| Agent::start(directory, &workspace, LAYOUT, None)),
    ))
    .await??;
    let pid = LAYOUT
        .server_pid(directory, &agents)?
        .ok_or_eyre("Missing server PID")?;
    let mut moving = agents.split_off(CLIENTS);
    let sessions =
        hang_guard(try_join_all(agents.iter_mut().map(|agent| {
            mixed::open_sessions(agent, &workspace, IDLE + STREAMS)
        })))
        .await??;
    let unique: HashSet<_> = sessions.iter().flatten().collect();
    ensure!(
        unique.len() == CLIENTS * (IDLE + STREAMS),
        "Duplicate session"
    );
    measure(pid, "idle", 0, 0)?;
    let mut streams = Vec::new();
    for (index, sender) in senders.into_iter().enumerate() {
        let client = index / STREAMS;
        let slot = index % STREAMS;
        let session = &sessions[client][slot];
        let request = IDLE + STREAMS + slot + 1;
        let message = hang_guard(begin(&mut agents[client], request, session)).await??;
        streams.push(Stream {
            session,
            message,
            sender,
            request,
            expected: "partial".into(),
        });
    }
    measure(pid, "streaming", 0, 0)?;
    let mut history = String::new();
    for (index, held) in interruptions.into_iter().enumerate() {
        let cycle = index + 1;
        for agent in &mut moving {
            let session = agent.session.clone();
            hang_guard(begin(agent, CYCLES + 3, &session)).await??;
        }
        let started = Instant::now();
        let reconnect = try_join_all(
            moving
                .into_iter()
                .map(|agent| reconnect(agent, directory, &workspace, &observer, cycle, &history)),
        );
        let progress = try_join_all(
            agents
                .iter_mut()
                .zip(streams.chunks_mut(STREAMS))
                .map(|(agent, turns)| advance(agent, turns, cycle)),
        );
        let (next, _) =
            section_async(hang_guard(async { tokio::try_join!(reconnect, progress) })).await??;
        moving = next;
        drop(held);
        history.push_str(&format!("resumed {cycle}\n"));
        ensure!(
            LAYOUT.server_pid(directory, &agents)? == Some(pid),
            "Server changed on reconnect {cycle}"
        );
        measure(pid, "streaming", cycle, started.elapsed().as_millis())?;
    }
    hang_guard(try_join_all(
        agents
            .iter_mut()
            .zip(streams.chunks(STREAMS))
            .map(|(agent, turns)| finish(agent, turns)),
    ))
    .await??;
    let resumed: Vec<_> = moving.iter().map(|agent| agent.session.clone()).collect();
    hang_guard(try_join_all(
        agents.into_iter().chain(moving).map(Agent::stop),
    ))
    .await??;
    measure(pid, "disconnected", CYCLES, 0)?;
    for session in resumed {
        hang_guard(check_session(
            &observer,
            &session,
            Some(&format!("resumed {CYCLES}\n")),
        ))
        .await??;
    }
    for stream in streams {
        hang_guard(check_session(
            &observer,
            stream.session,
            Some(&stream.expected),
        ))
        .await??;
    }
    for ids in &sessions {
        hang_guard(try_join_all(
            ids.iter()
                .skip(STREAMS)
                .map(|id| check_session(&observer, id, None)),
        ))
        .await??;
    }
    ensure!(
        hang_guard(server.arrivals()).await?.len() == CLIENTS * STREAMS + 2 * RECONNECTING * CYCLES,
        "Unexpected model request count"
    );
    hang_guard(runtime::shutdown(observer)).await??;
    Ok(())
}

fn unfinished(replies: &mut Vec<Reply>, count: usize) -> Vec<mpsc::Sender<Delta>> {
    (0..count)
        .map(|_| {
            let (sender, deltas) = mpsc::channel(1);
            replies.push(Reply::Unfinished {
                text: "partial".into(),
                deltas,
            });
            sender
        })
        .collect()
}

async fn begin(agent: &mut Agent, request: usize, session: &str) -> Result<String> {
    agent
        .send(
            request,
            "session/prompt",
            json!({
                "sessionId":session,
                "prompt":[{"type":"text","text":format!("Stream {session}")}]
            }),
        )
        .await?;
    let first = agent.receive().await?;
    ensure!(
        first["params"]["sessionId"] == session && message_text(&first)? == Some("partial"),
        "Unexpected first chunk for {session}: {first}"
    );
    Ok(first["params"]["update"]["messageId"]
        .as_str()
        .ok_or_eyre("Missing message ID")?
        .to_owned())
}

struct Stream<'a> {
    session: &'a str,
    message: String,
    sender: mpsc::Sender<Delta>,
    request: usize,
    expected: String,
}

async fn advance(agent: &mut Agent, turns: &mut [Stream<'_>], cycle: usize) -> Result<()> {
    for turn in turns {
        let body: String = (0..16)
            .map(|n| format!(" {}:{cycle}:{n}", turn.session))
            .collect();
        turn.sender.try_send(Delta::new(&body))?;
        let mut remaining = body.as_str();
        while !remaining.is_empty() {
            let update = agent.receive().await?;
            ensure!(
                update["params"]["sessionId"] == turn.session
                    && update["params"]["update"]["messageId"] == turn.message,
                "Wrong stream update for {} in cycle {cycle}: {update}",
                turn.session
            );
            let chunk = message_text(&update)?.ok_or_eyre("Expected streamed text")?;
            remaining = remaining
                .strip_prefix(chunk)
                .ok_or_eyre("Wrong stream content")?;
        }
        turn.expected.push_str(&body);
    }
    Ok(())
}

async fn finish(agent: &mut Agent, turns: &[Stream<'_>]) -> Result<()> {
    for turn in turns {
        turn.sender.try_send(Delta::finish())?;
        let response = agent.receive().await?;
        ensure!(
            response["id"] == turn.request && response["result"]["stopReason"] == "end_turn",
            "Unexpected completion for {}: {response}",
            turn.session
        );
    }
    Ok(())
}

async fn reconnect(
    mut agent: Agent,
    directory: &Path,
    workspace: &Path,
    observer: &RuntimeHandle,
    cycle: usize,
    history: &str,
) -> Result<Agent> {
    let session = agent.session;
    let id = SessionId::new(session.as_str());
    let mut events = observer.subscribe_session(&id);
    let active = observer.get_session_snapshot(id).await?;
    ensure!(
        active.read_only
            && active.session.is_running
            && active.activity == SessionActivity::Streaming,
        "Expected an owned stream for {session}"
    );
    agent.child.kill().await?;
    while !matches!(
        events.recv().await?.event,
        kraai_runtime::Event::HistoryUpdated { .. }
    ) {}
    check_session(observer, &session, Some(&format!("Stream {session}"))).await?;
    let mut next = Agent::start(directory, workspace, LAYOUT, None).await?;
    next.session = session;
    let (_, replay) = next
        .request(
            2,
            "session/load",
            json!({"sessionId":next.session,"cwd":workspace,"mcpServers":[]}),
        )
        .await?;
    ensure!(replay == history, "Wrong replay for {}", next.session);
    ensure!(
        next.prompt(cycle).await? == format!("resumed {cycle}\n"),
        "Wrong resumed reply for {}",
        next.session
    );
    Ok(next)
}

async fn check_session(
    observer: &RuntimeHandle,
    session: &str,
    expected: Option<&str>,
) -> Result<()> {
    let id = SessionId::new(session);
    let snapshot = observer.get_session_snapshot(id.clone()).await?;
    ensure!(
        snapshot.session.id == id
            && !snapshot.read_only
            && !snapshot.session.is_running
            && snapshot.activity == SessionActivity::Idle
            && snapshot.queued_messages == 0,
        "Session {id} still busy or owned after disconnect"
    );
    let tip = snapshot.session.tip_id.map(MessageId::new);
    if let Some(text) = expected {
        ensure!(
            tip.as_ref()
                .and_then(|tip| snapshot.history.get(tip))
                .is_some_and(|message| {
                    message.status == MessageStatus::Complete && message.display_text() == text
                }),
            "Wrong stored message for {id}"
        );
    } else {
        ensure!(
            tip.is_none() && snapshot.history.is_empty(),
            "Idle session {id} changed"
        );
    }
    Ok(())
}

fn measure(pid: u32, phase: &str, cycle: usize, elapsed_ms: u128) -> Result<()> {
    let row = json!({
        "server_pid":pid, "phase":phase, "cycle":cycle, "elapsed_ms":elapsed_ms,
        "idle_sessions":CLIENTS * IDLE, "reconnects":cycle * RECONNECTING,
        "server":resources(pid)?,
    });
    println!("{row}");
    Ok(())
}

#[cfg(target_os = "linux")]
fn resources(pid: u32) -> Result<Value> {
    use std::fs;

    let process = PathBuf::from(format!("/proc/{pid}"));
    let status = fs::read_to_string(process.join("status"))?;
    let fds =
        fs::read_dir(process.join("fd"))?.try_fold(0_usize, |n, entry| entry.map(|_| n + 1))?;
    let pss = fs::read_to_string(process.join("smaps_rollup"))
        .ok()
        .and_then(|data| scale::proc_value(&data, "Pss:").ok());
    Ok(json!({
        "fds":fds, "rss_kib":scale::proc_value(&status, "VmRSS:")?, "pss_kib":pss,
    }))
}

#[cfg(not(target_os = "linux"))]
fn resources(_pid: u32) -> Result<Value> {
    Ok(Value::Null)
}
