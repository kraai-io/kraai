use std::collections::HashSet;

use tokio::sync::mpsc;

use super::*;
use crate::fixtures::model::Delta;

#[tokio::test]
async fn idle_and_streaming_sessions() -> Result<()> {
    hang_guard(run_mixed(3, 8)).await?
}

#[tokio::test]
#[ignore = "opens 512 sessions on one ACP client"]
async fn many_idle_sessions() -> Result<()> {
    hang_guard(run_mixed(1, 512)).await?
}

#[tokio::test]
#[ignore = "launches 256 ACP processes sharing one server"]
async fn many_idle_clients() -> Result<()> {
    hang_guard(run_mixed(256, 2)).await?
}

struct Stream {
    session: String,
    request: usize,
    message: String,
    deltas: mpsc::Sender<Delta>,
    body: String,
    received: usize,
}

async fn run_mixed(clients: usize, per_client: usize) -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = runtime::workspace(directory);
    let active = clients.min(2) * 2;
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
    let server = ModelServer::start(replies).await?;
    runtime::prepare(directory, &server.url)?;
    let layout = Layout::SharedServer;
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
            body: (0..512).map(|n| format!("{session}:{n}\n")).collect(),
            session,
            request,
            message,
            deltas,
            received: 0,
        });
    }

    section_async(try_join_all(
        agents
            .iter_mut()
            .zip(streams.chunks_mut(2))
            .map(|(agent, turns)| stream(agent, turns)),
    ))
    .await?;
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

async fn open_sessions(agent: &mut Agent, workspace: &Path, count: usize) -> Result<Vec<String>> {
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
