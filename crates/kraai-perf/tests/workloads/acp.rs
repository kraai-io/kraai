use std::path::{Path, PathBuf};
use std::process::Stdio;

use baseline_perf::section_async;
use color_eyre::eyre::{OptionExt, Result, ensure};
use futures::future::try_join_all;
use kraai_test_support::hang_guard;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::either::Either;

use crate::fixtures::model::{self, ModelServer, Reply};
use crate::fixtures::{self, runtime};

mod direct;
mod mixed;
mod reconnect;
mod retention;
mod scale;

const AGENTS: usize = 16;
const ROUNDS: usize = 3;

#[derive(Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Layout {
    SeparateDatabases,
    SharedDatabase,
    SharedServer,
    SocketClients,
    OneRuntime,
    OneSharedClient,
    PooledClients,
}

impl Layout {
    fn multiplexed(self) -> bool {
        matches!(
            self,
            Self::OneRuntime | Self::OneSharedClient | Self::PooledClients
        )
    }

    fn shared_server(self) -> bool {
        matches!(
            self,
            Self::SharedServer | Self::SocketClients | Self::OneSharedClient | Self::PooledClients
        )
    }

    fn prepare(self, directory: &Path, count: usize, model_url: &str) -> Result<Vec<PathBuf>> {
        let frontends = match self {
            Self::PooledClients => count.div_ceil(128),
            Self::OneRuntime | Self::OneSharedClient => 1,
            Self::SeparateDatabases
            | Self::SharedDatabase
            | Self::SharedServer
            | Self::SocketClients => count,
        };
        let mut homes = Vec::with_capacity(frontends);
        let separate = self == Self::SeparateDatabases;
        for index in 0..frontends {
            let home = directory.join(if separate { index } else { 0 }.to_string());
            if separate || index == 0 {
                runtime::prepare(&home, model_url)?;
            }
            homes.push(home);
        }
        Ok(homes)
    }

    fn server_pid(self, home: &Path, agents: &[Agent]) -> Result<Option<u32>> {
        if !self.shared_server() {
            return Ok(None);
        }
        let path = kraai_perf::storage(home).join("shared-runtime/pid");
        let pid = std::fs::read_to_string(path)?.trim().parse::<u32>()?;
        ensure!(
            pid != 0 && agents.iter().all(|agent| agent.child.id() != Some(pid)),
            "Invalid shared server PID: {pid}"
        );
        Ok(Some(pid))
    }
}

#[tokio::test]
async fn single_agent() -> Result<()> {
    run(1, Layout::SharedDatabase).await
}

#[tokio::test]
async fn shared_database() -> Result<()> {
    run(AGENTS, Layout::SharedDatabase).await
}

#[tokio::test]
async fn shared_server() -> Result<()> {
    run(4, Layout::SharedServer).await
}

#[tokio::test]
async fn shared_usage_accounting() -> Result<()> {
    use kraai_types::{ModelId, ProviderId, SessionId};

    const COUNT: usize = 8;
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = runtime::workspace(directory);
    let replies = (0..COUNT * ROUNDS)
        .map(|_| Reply::MeteredText("done".into()))
        .collect();
    let server = ModelServer::start(replies)?;
    runtime::prepare(directory, &server.url)?;
    let mut agent = hang_guard(Agent::start(
        directory,
        &workspace,
        Layout::OneSharedClient,
        None,
    ))
    .await??;
    let sessions = mixed::open_sessions(&mut agent, &workspace, COUNT).await?;
    for round in 0..ROUNDS {
        let responses = section_async(hang_guard(scale::multiplex(
            &mut agent,
            &sessions,
            round,
            std::time::Instant::now(),
        )))
        .await??;
        ensure!(
            responses.iter().all(|(text, _, _)| text == "done"),
            "Wrong response"
        );
    }
    hang_guard(agent.stop()).await??;
    let store =
        kraai_persistence::Persistence::open(&fixtures::history::database(directory)).await?;
    for session in sessions {
        let id = SessionId::new(session);
        let requests = store.usage().load(&id).await?;
        ensure!(
            requests.len() == ROUNDS
                && requests.values().all(|request| {
                    request.usage.as_ref().is_some_and(|usage| {
                        usage.cache_read_tokens == 1024 && usage.total_tokens == 2080
                    })
                }),
            "Missing token usage for {id}"
        );
        let context = store.context().load(&id).await?;
        let measured = context
            .layouts(
                &ProviderId::new(model::PROVIDER),
                &ModelId::new(model::MODEL),
            )
            .and_then(|layout| layout.measured.as_ref())
            .ok_or_eyre("No cache observation")?;
        ensure!(
            requests.contains_key(&measured.reply),
            "Usage from another session"
        );
    }
    Ok(())
}

#[tokio::test]
async fn socket_clients() -> Result<()> {
    run(4, Layout::SocketClients).await
}

#[tokio::test]
async fn separate_databases() -> Result<()> {
    run(AGENTS, Layout::SeparateDatabases).await
}

#[tokio::test]
async fn startup_during_streams() -> Result<()> {
    hang_guard(start_during_streams(Layout::SharedDatabase)).await?
}

#[tokio::test]
async fn attach_during_streams() -> Result<()> {
    hang_guard(start_during_streams(Layout::SharedServer)).await?
}

async fn start_during_streams(layout: Layout) -> Result<()> {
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
    let server = ModelServer::start(replies)?;
    runtime::prepare(directory, &server.url)?;
    let start = || Agent::start(directory, &workspace, layout, None);
    let mut agents = try_join_all((0..AGENTS).map(|_| start())).await?;
    let pid = layout.server_pid(directory, &agents)?;
    let prompts = try_join_all(agents.iter_mut().map(|agent| agent.prompt(0)));
    let startup = async {
        let permits = try_join_all(senders.iter().map(|sender| sender.reserve())).await?;
        let newcomer = section_async(start()).await?;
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
    ensure!(
        layout.server_pid(directory, &agents)? == pid,
        "Runtime changed during attach"
    );
    try_join_all(agents.into_iter().map(Agent::stop)).await?;
    Ok(())
}

fn model_fixture(count: usize, chunk_size: usize) -> Result<(String, ModelServer)> {
    let reply = "A fixed model reply.\n".repeat(768);
    let replies = (0..count * ROUNDS)
        .map(|_| Reply::Text(reply.clone()))
        .collect();
    Ok((reply, ModelServer::with_chunk_size(replies, chunk_size)?))
}

#[tokio::test]
async fn prompts_with_large_catalog() -> Result<()> {
    run_with_catalog(4, Layout::SharedServer, 1024).await
}

async fn run(count: usize, layout: Layout) -> Result<()> {
    run_with_catalog(count, layout, 0).await
}

async fn run_with_catalog(count: usize, layout: Layout, extra_models: usize) -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let (reply, server) = model_fixture(count, model::DELTA_BYTES)?;
    let homes = layout.prepare(directory, count, &server.url)?;
    if extra_models > 0 {
        use std::io::Write;
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(kraai_perf::provider_config(&homes[0]))?;
        for index in 0..extra_models {
            writeln!(
                config,
                "\n[[model]]\nid = \"catalog-{index}\"\nprovider_id = \"{}\"",
                model::PROVIDER
            )?;
        }
    }
    let workspace = directory.join("work");
    std::fs::create_dir(&workspace)?;
    let mut agents = hang_guard(try_join_all(
        homes
            .iter()
            .map(|home| Agent::start(home, &workspace, layout, None)),
    ))
    .await??;
    let pid = layout.server_pid(&homes[0], &agents)?;
    ensure!(
        agents
            .iter()
            .all(|agent| agent.model_count == extra_models + 1),
        "ACP did not load the complete model catalog"
    );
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
    ensure!(
        layout.server_pid(&homes[0], &agents)? == pid,
        "Shared server changed during turns"
    );
    hang_guard(try_join_all(agents.into_iter().map(Agent::stop))).await??;
    ensure!(
        server.prompts().await.len() == count * ROUNDS,
        "Unexpected number of model requests"
    );
    Ok(())
}

fn socket_pair() -> Result<(UnixStream, Stdio)> {
    let (parent, child) = std::os::unix::net::UnixStream::pair()?;
    parent.set_nonblocking(true)?;
    Ok((
        UnixStream::from_std(parent)?,
        Stdio::from(std::os::fd::OwnedFd::from(child)),
    ))
}

struct Agent {
    child: Child,
    input: Either<ChildStdin, UnixStream>,
    output: Lines<BufReader<Either<ChildStdout, UnixStream>>>,
    session: String,
    model_count: usize,
    first_text: Option<std::time::Instant>,
}

impl Agent {
    async fn start(
        directory: &Path,
        workspace: &Path,
        layout: Layout,
        measurements: Option<&Path>,
    ) -> Result<Self> {
        let command = Self::command(directory, workspace, layout, measurements);
        Self::launch(command, workspace, layout == Layout::SocketClients).await
    }

    fn command(
        directory: &Path,
        workspace: &Path,
        layout: Layout,
        measurements: Option<&Path>,
    ) -> Command {
        let mut command = Command::new(runtime::PROGRAM);
        command.env_remove(kraai_perf::GLIBC_SOCKET_ENV);
        command.env_remove(kraai_perf::SHARED_SERVER_ENV);
        command.env_remove(kraai_perf::WRITES_ENV);
        if layout.shared_server() {
            command.env(kraai_perf::SHARED_SERVER_ENV, "1");
        }
        if let Some(path) = measurements {
            command.env(kraai_perf::WRITES_ENV, path);
        }
        command
            .arg(kraai_perf::ACP_COMMAND)
            .arg(directory)
            .args([model::PROVIDER, model::MODEL])
            .env("HOME", kraai_perf::home(directory))
            .current_dir(workspace)
            .kill_on_drop(true);
        command
    }

    async fn launch(mut command: Command, workspace: &Path, sockets: bool) -> Result<Self> {
        let (child, input, output) = if sockets {
            let (input, stdin) = socket_pair()?;
            let (output, stdout) = socket_pair()?;
            let child = command.stdin(stdin).stdout(stdout).spawn()?;
            (child, Either::Right(input), Either::Right(output))
        } else {
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let input = child.stdin.take().ok_or_eyre("Missing ACP stdin")?;
            let output = child.stdout.take().ok_or_eyre("Missing ACP stdout")?;
            (child, Either::Left(input), Either::Left(output))
        };
        drop(command);
        let mut agent = Self {
            input,
            output: BufReader::new(output).lines(),
            child,
            session: String::new(),
            model_count: 0,
            first_text: None,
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
        self.model_count = result["configOptions"]
            .as_array()
            .and_then(|options| options.iter().find(|option| option["id"] == "model"))
            .and_then(|option| option["options"].as_array())
            .ok_or_eyre("Missing ACP model choices")?
            .len();
        Ok(result["sessionId"]
            .as_str()
            .ok_or_eyre("Missing ACP session ID")?
            .to_owned())
    }

    async fn prompt(&mut self, round: usize) -> Result<String> {
        self.first_text = None;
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
        self.request_with_updates(id, method, params, |_| Ok(()))
            .await
    }

    async fn request_with_updates(
        &mut self,
        id: usize,
        method: &str,
        params: Value,
        mut update: impl FnMut(&Value) -> Result<()> + Send,
    ) -> Result<(Value, String)> {
        self.send(id, method, params).await?;
        let mut text = String::new();
        loop {
            let mut message = self.receive().await?;
            if message["id"] == id {
                return Ok((message["result"].take(), text));
            }
            update(&message["params"]["update"])?;
            if let Some(chunk) = message_text(&message)? {
                ensure!(
                    message["params"]["sessionId"] == self.session,
                    "ACP reply for an unexpected session"
                );
                if !chunk.is_empty() {
                    self.first_text.get_or_insert_with(std::time::Instant::now);
                }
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
