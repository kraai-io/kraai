use std::path::Path;
use std::process::Stdio;

use baseline_perf::section_async;
use color_eyre::eyre::{OptionExt, Result, ensure};
use futures::future::try_join_all;
use kraai_test_support::hang_guard;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::fixtures::model::{self, ModelServer, Reply};
use crate::fixtures::{self, runtime};

mod scale;

const AGENTS: usize = 16;
const ROUNDS: usize = 3;

#[tokio::test]
async fn single_agent() -> Result<()> {
    run(1, true).await
}

#[tokio::test]
async fn shared_database() -> Result<()> {
    run(AGENTS, true).await
}

#[tokio::test]
async fn separate_databases() -> Result<()> {
    run(AGENTS, false).await
}

#[tokio::test]
async fn startup_during_streams() -> Result<()> {
    hang_guard(start_during_streams()).await?
}

async fn start_during_streams() -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = runtime::workspace(directory);
    let mut senders = Vec::new();
    let mut replies = Vec::new();
    for _ in 0..AGENTS {
        let (sender, deltas) = tokio::sync::mpsc::channel(1);
        sender.try_send(model::Delta::new("ready"))?;
        senders.push(sender);
        replies.push(Reply::Unfinished {
            text: "agent ".into(),
            deltas,
        });
    }
    let server = ModelServer::start(replies).await?;
    runtime::prepare(directory, &server.url)?;
    let mut agents =
        try_join_all((0..AGENTS).map(|_| Agent::start(directory, &workspace, None))).await?;
    let prompts = try_join_all(agents.iter_mut().map(|agent| agent.prompt(0)));
    let startup = async {
        let permits = try_join_all(senders.iter().map(|sender| sender.reserve())).await?;
        let newcomer = section_async(Agent::start(directory, &workspace, None)).await?;
        for permit in permits {
            permit.send(model::Delta::finish());
        }
        color_eyre::eyre::Ok(newcomer)
    };
    let (texts, newcomer) = tokio::try_join!(prompts, startup)?;
    ensure!(
        texts.iter().all(|text| text == "agent ready"),
        "Incomplete concurrent reply"
    );
    agents.push(newcomer);
    try_join_all(agents.into_iter().map(Agent::stop)).await?;
    Ok(())
}

async fn run(count: usize, shared: bool) -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let reply = "A fixed model reply.\n".repeat(768);
    let replies = (0..count * ROUNDS)
        .map(|_| Reply::Text(reply.clone()))
        .collect();
    let server = ModelServer::start(replies).await?;
    let mut homes = Vec::new();
    for index in 0..count {
        let home = directory.join(if shared { 0 } else { index }.to_string());
        if !shared || index == 0 {
            runtime::prepare(&home, &server.url)?;
        }
        homes.push(home);
    }
    let workspace = directory.join("work");
    std::fs::create_dir(&workspace)?;
    let mut agents = hang_guard(try_join_all(
        homes
            .iter()
            .map(|home| Agent::start(home, &workspace, None)),
    ))
    .await??;
    for round in 0..ROUNDS {
        let responses = section_async(hang_guard(try_join_all(
            agents.iter_mut().map(|agent| agent.prompt(round)),
        )))
        .await??;
        for text in responses {
            ensure!(
                text == reply,
                "ACP did not deliver the complete streamed reply"
            );
        }
    }
    hang_guard(try_join_all(agents.into_iter().map(Agent::stop))).await??;
    ensure!(
        server.prompts().await.len() == count * ROUNDS,
        "Unexpected number of model requests"
    );
    Ok(())
}

struct Agent {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    session: String,
}

impl Agent {
    async fn start(
        directory: &Path,
        workspace: &Path,
        measurements: Option<&Path>,
    ) -> Result<Self> {
        let mut child = Command::new(runtime::PROGRAM)
            .arg(kraai_perf::ACP_COMMAND)
            .arg(directory)
            .args([model::PROVIDER, model::MODEL])
            .args(measurements)
            .env("HOME", kraai_perf::home(directory))
            .current_dir(workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut agent = Self {
            input: child.stdin.take().ok_or_eyre("Missing ACP stdin")?,
            output: BufReader::new(child.stdout.take().ok_or_eyre("Missing ACP stdout")?).lines(),
            child,
            session: String::new(),
        };
        agent
            .request(
                0,
                "initialize",
                json!({"protocolVersion":2,"capabilities":{}}),
            )
            .await?;
        agent.session = agent.new_session(1, workspace).await?;
        Ok(agent)
    }

    async fn new_session(&mut self, id: usize, workspace: &Path) -> Result<String> {
        let (result, _) = self
            .request(id, "session/new", json!({"cwd":workspace,"mcpServers":[]}))
            .await?;
        Ok(result["sessionId"]
            .as_str()
            .ok_or_eyre("Missing ACP session ID")?
            .to_owned())
    }

    async fn prompt(&mut self, round: usize) -> Result<String> {
        let (result, text) = self.request(round + 2, "session/prompt", json!({
            "sessionId": self.session, "prompt": [{"type":"text","text":format!("Run round {round}")}]
        })).await?;
        ensure!(
            result["stopReason"] == "end_turn",
            "ACP turn failed: {result}"
        );
        Ok(text)
    }

    async fn send(&mut self, id: usize, method: &str, params: Value) -> Result<()> {
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        self.input
            .write_all(format!("{request}\n").as_bytes())
            .await?;
        Ok(())
    }

    async fn receive(&mut self) -> Result<Value> {
        let line = self
            .output
            .next_line()
            .await?
            .ok_or_eyre("ACP closed stdout")?;
        let message: Value = serde_json::from_str(&line)?;
        ensure!(
            message.get("error").is_none(),
            "ACP request failed: {message}"
        );
        Ok(message)
    }

    async fn request(&mut self, id: usize, method: &str, params: Value) -> Result<(Value, String)> {
        self.send(id, method, params).await?;
        let mut text = String::new();
        loop {
            let mut message = self.receive().await?;
            if message["id"] == id {
                return Ok((message["result"].take(), text));
            }
            if let Some(chunk) = message_text(&message)? {
                text.push_str(chunk);
            }
        }
    }

    async fn stop(mut self) -> Result<()> {
        drop(self.input);
        ensure!(self.child.wait().await?.success(), "ACP process failed");
        Ok(())
    }
}

fn message_text(message: &Value) -> Result<Option<&str>> {
    let update = &message["params"]["update"];
    if update["sessionUpdate"] != "agent_message_chunk" {
        return Ok(None);
    }
    Ok(Some(
        update["content"]["text"]
            .as_str()
            .ok_or_eyre("Missing message text")?,
    ))
}
