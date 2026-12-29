use std::net::SocketAddr;
use std::time::{Duration, Instant};

use tokio::net::TcpStream;

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "compares shared ACP with direct HTTP replay, run alone with --ignored --nocapture"]
async fn provider_vs_shared_acp() -> Result<()> {
    for count in [1, 16, 64] {
        let row = hang_guard(measure(count)).await??;
        println!("{row}");
    }
    Ok(())
}

async fn measure(count: usize) -> Result<Value> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = runtime::workspace(directory);
    let (reply, server) = model_fixture(2 * count, model::DELTA_BYTES)?;
    runtime::prepare(directory, &server.url)?;
    let layout = Layout::OneSharedClient;
    let mut agent = Agent::start(directory, &workspace, layout, None).await?;
    let pid = layout.server_pid(directory, std::slice::from_ref(&agent))?;
    let sessions = mixed::open_sessions(&mut agent, &workspace, count).await?;

    let mut acp = Vec::with_capacity(count * ROUNDS);
    for round in 0..ROUNDS {
        acp.extend(scale::multiplex(&mut agent, &sessions, round, Instant::now()).await?);
    }
    ensure!(
        layout.server_pid(directory, std::slice::from_ref(&agent))? == pid,
        "Shared server changed during turns"
    );
    agent.stop().await?;
    let shared = summarize(acp, &reply)?;

    let requests = server.prompts().await;
    ensure!(requests.len() == count * ROUNDS, "Wrong ACP request count");
    let (address, _) = server
        .url
        .strip_prefix("http://")
        .and_then(|url| url.split_once('/'))
        .ok_or_eyre("Invalid model fixture URL")?;
    let address = address.parse::<SocketAddr>()?;
    let mut direct = Vec::with_capacity(requests.len());
    for (round, batch) in requests.chunks_exact(count).enumerate() {
        let prompt = format!("Run round {round}");
        ensure!(
            batch.iter().all(|request| request.contains(&prompt)),
            "Wrong provider prompt for round {round}"
        );
        let start = Instant::now();
        direct.extend(
            try_join_all(batch.iter().map(|request| replay(address, request, start))).await?,
        );
    }
    ensure!(
        server.arrivals().await.len() == 2 * requests.len(),
        "Wrong direct request count"
    );
    Ok(json!({
        "sessions": count, "rounds": ROUNDS,
        "reply_bytes": reply.len(), "delta_bytes": model::DELTA_BYTES,
        "shared_acp": shared, "direct_http_replay": summarize(direct, &reply)?,
    }))
}

async fn replay(
    address: SocketAddr,
    request: &str,
    start: Instant,
) -> Result<(String, Duration, Duration)> {
    let mut stream = TcpStream::connect(address).await?;
    stream.write_all(request.as_bytes()).await?;
    let mut lines = BufReader::new(stream).lines();
    ensure!(
        lines.next_line().await?.as_deref() == Some("HTTP/1.1 200 OK"),
        "Direct request failed"
    );
    let mut text = String::new();
    let mut first = None;
    let mut stopped = false;
    while let Some(line) = lines.next_line().await? {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        if data == "[DONE]" {
            ensure!(stopped, "Missing provider stop reason");
            return Ok((
                text,
                first.ok_or_eyre("Missing first text")?,
                start.elapsed(),
            ));
        }
        ensure!(!stopped, "Unexpected data after provider stop");
        let event: Value = serde_json::from_str(data)?;
        let choice = &event["choices"][0];
        if choice["finish_reason"] == "stop" {
            stopped = true;
        } else {
            let delta = choice["delta"]["content"]
                .as_str()
                .ok_or_eyre("Missing provider text")?;
            if !delta.is_empty() {
                first.get_or_insert_with(|| start.elapsed());
            }
            text.push_str(delta);
        }
    }
    color_eyre::eyre::bail!("Provider stream ended without [DONE]")
}

fn summarize(responses: Vec<(String, Duration, Duration)>, reply: &str) -> Result<Value> {
    let mut first_text = Vec::with_capacity(responses.len());
    let mut turns = Vec::with_capacity(responses.len());
    for (text, first, turn) in responses {
        ensure!(text == reply, "Incomplete streamed reply");
        first_text.push(first.as_micros());
        turns.push(turn.as_micros());
    }
    Ok(json!({
        "first_text_us": scale::distribution(first_text),
        "turn_us": scale::distribution(turns),
    }))
}
