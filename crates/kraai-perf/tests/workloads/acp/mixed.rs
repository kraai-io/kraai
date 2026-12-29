use std::collections::HashSet;

use tokio::sync::mpsc;

use super::*;
use crate::fixtures::model::Delta;

#[tokio::test]
async fn idle_and_streaming_sessions() -> Result<()> {
    hang_guard(run_mixed(3, 8, 2, 1)).await?
}

#[tokio::test]
#[ignore = "opens 512 sessions on one ACP client"]
async fn many_idle_sessions() -> Result<()> {
    hang_guard(run_mixed(1, 512, 1, 1)).await?
}

#[tokio::test]
#[ignore = "launches 256 ACP processes sharing one server"]
async fn many_idle_clients() -> Result<()> {
    hang_guard(run_mixed(256, 2, 2, 1)).await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "holds 256 streams open across 128 socket-backed ACP clients"]
async fn sustained_streaming() -> Result<()> {
    hang_guard(run_mixed(128, 2, 128, 16)).await?
}

struct Stream {
    session: String,
    request: usize,
    message: String,
    deltas: mpsc::Sender<Delta>,
    body: String,
    received: usize,
}

async fn run_mixed(
    clients: usize,
    per_client: usize,
    active_clients: usize,
    bursts: usize,
) -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = runtime::workspace(directory);
    let active = active_clients * 2;
    let mut senders = Vec::new();
    let mut replies = Vec::new();
    for index in 0..active {
        let (sender, deltas) = mpsc::channel(1);
        senders.push(sender);
        replies.push(Reply::Unfinished {
            text: index.to_string(),
            deltas,
        });
    }
    let server = ModelServer::start(replies)?;
    runtime::prepare(directory, &server.url)?;
    let layout = if bursts > 1 {
        Layout::SocketClients
    } else {
        Layout::SharedServer
    };
    let mut agents =
        try_join_all((0..clients).map(|_| Agent::start(directory, &workspace, layout, None)))
            .await?;
    let pid = layout.server_pid(directory, &agents)?;
    let sessions = try_join_all(
        agents
            .iter_mut()
            .map(|agent| open_sessions(agent, &workspace, per_client)),
    )
    .await?;
    let unique: HashSet<_> = sessions.iter().flatten().collect();
    ensure!(
        unique.len() == clients * per_client,
        "Duplicate ACP session ID"
    );

    let mut streams = Vec::new();
    let mut messages = HashSet::new();
    for (index, deltas) in senders.into_iter().enumerate() {
        let client = index / 2;
        let slot = index % 2;
        let session = sessions[client][slot * (per_client - 1)].clone();
        let request = per_client + slot + 1;
        let agent = &mut agents[client];
        agent
            .send(
                request,
                "session/prompt",
                json!({
                    "sessionId": session,
                    "prompt": [{"type":"text","text":format!("Stream {session}")}]
                }),
            )
            .await?;
        let first = agent.receive().await?;
        ensure!(
            first["params"]["sessionId"] == session
                && message_text(&first)? == Some(index.to_string().as_str()),
            "Unexpected first chunk: {first}"
        );
        let message = first["params"]["update"]["messageId"]
            .as_str()
            .ok_or_eyre("Missing ACP message ID")?
            .to_owned();
        ensure!(messages.insert(message.clone()), "Duplicate ACP message ID");
        streams.push(Stream {
            body: String::new(),
            session,
            request,
            message,
            deltas,
            received: 0,
        });
    }

    #[cfg(target_os = "linux")]
    let before = if bursts > 1 {
        Some(resources(&agents, pid)?)
    } else {
        None
    };
    let mut elapsed = std::time::Duration::ZERO;
    for burst in 0..bursts {
        for turn in &mut streams {
            turn.received = 0;
            turn.body = (0..512)
                .map(|n| format!("{}:{burst:02}:{n}\n", turn.session))
                .collect();
        }
        let start = std::time::Instant::now();
        section_async(try_join_all(
            agents
                .iter_mut()
                .zip(streams.chunks_mut(2))
                .map(|(agent, turns)| stream(agent, turns)),
        ))
        .await?;
        elapsed += start.elapsed();
    }
    #[cfg(target_os = "linux")]
    let streaming = if before.is_some() {
        Some(resources(&agents, pid)?)
    } else {
        None
    };
    for (index, turn) in streams.iter().enumerate().rev() {
        turn.deltas.try_send(Delta::finish())?;
        let response = agents[index / 2].receive().await?;
        ensure!(
            response["id"] == turn.request && response["result"]["stopReason"] == "end_turn",
            "Unexpected ACP completion for {}: {response}",
            turn.session
        );
    }
    ensure!(
        layout.server_pid(directory, &agents)? == pid,
        "Shared server changed during mixed turns"
    );
    if bursts > 1 {
        println!("clients={clients} streams={active} bursts={bursts} elapsed={elapsed:?}");
        #[cfg(target_os = "linux")]
        {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let idle = resources(&agents, pid)?;
            println!(
                "{}",
                json!({"before":before, "streaming":streaming, "idle":idle,
                "cpu_ticks_per_second":rustix::param::clock_ticks_per_second()})
            );
        }
    }
    try_join_all(agents.into_iter().map(stop_quietly)).await?;
    let prompts = server.prompts().await;
    ensure!(prompts.len() == active, "Unexpected model request count");
    for (prompt, turn) in prompts.iter().zip(streams) {
        ensure!(
            prompt.contains(&format!("Stream {}", turn.session)),
            "Model received the wrong prompt for {}",
            turn.session
        );
    }
    Ok(())
}

pub(super) async fn open_sessions(
    agent: &mut Agent,
    workspace: &Path,
    count: usize,
) -> Result<Vec<String>> {
    let mut ids = vec![agent.session.clone()];
    for id in 2..=count {
        ids.push(agent.new_session(id, workspace).await?);
    }
    Ok(ids)
}

async fn stream(agent: &mut Agent, turns: &mut [Stream]) -> Result<()> {
    for turn in turns.iter() {
        turn.deltas.try_send(Delta::new(&turn.body))?;
    }
    while turns.iter().any(|turn| turn.received < turn.body.len()) {
        let update = agent.receive().await?;
        let chunk = message_text(&update)?.ok_or_eyre("Expected streamed text")?;
        let turn = turns
            .iter_mut()
            .find(|turn| update["params"]["sessionId"] == turn.session)
            .ok_or_eyre("Stream reached an idle session or the wrong client")?;
        ensure!(
            update["params"]["update"]["messageId"] == turn.message
                && turn.body[turn.received..].starts_with(chunk),
            "Wrong ACP message ID or text for {}",
            turn.session
        );
        turn.received += chunk.len();
    }
    Ok(())
}

async fn stop_quietly(mut agent: Agent) -> Result<()> {
    drop(agent.input);
    if let Some(line) = agent.output.next_line().await? {
        color_eyre::eyre::bail!("Unexpected ACP traffic after mixed turns: {line}");
    }
    ensure!(agent.child.wait().await?.success(), "ACP process failed");
    Ok(())
}

#[cfg(target_os = "linux")]
fn resources(agents: &[Agent], server_pid: Option<u32>) -> Result<Value> {
    use std::fs;
    let mut threads = 0_u64;
    let mut pss = Some(0_u64);
    let mut client_ticks = 0_u64;
    let mut server_ticks = 0_u64;
    for pid in agents.iter().map(|a| a.child.id()).chain([server_pid]) {
        let pid = pid.ok_or_eyre("Missing PID")?;
        let root = PathBuf::from(format!("/proc/{pid}"));
        let stat = fs::read_to_string(root.join("stat"))?;
        let mut fields = stat
            .rsplit_once(')')
            .ok_or_eyre("Invalid process stat")?
            .1
            .split_ascii_whitespace();
        let user: u64 = fields.nth(11).ok_or_eyre("Missing user ticks")?.parse()?;
        let system: u64 = fields.next().ok_or_eyre("Missing system ticks")?.parse()?;
        threads += fields
            .nth(4)
            .ok_or_eyre("Missing thread count")?
            .parse::<u64>()?;
        if Some(pid) == server_pid {
            server_ticks += user + system;
        } else {
            client_ticks += user + system;
        }
        if let Some(total) = pss {
            pss = fs::read_to_string(root.join("smaps_rollup"))
                .ok()
                .and_then(|data| super::scale::proc_value(&data, "Pss:").ok())
                .map(|kib| total + kib);
        }
    }
    Ok(
        json!({"threads":threads, "pss_kib":pss, "frontend_cpu_ticks":client_ticks, "server_cpu_ticks":server_ticks}),
    )
}
