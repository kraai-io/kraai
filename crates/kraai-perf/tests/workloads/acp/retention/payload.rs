use std::fs;

use super::*;
use crate::fixtures::{history, text};
use crate::images;

#[derive(Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Case {
    LargeResponses,
    Images,
    ToolOutput,
    Forks,
    Reconnect,
}

pub(super) struct Fixture<'a> {
    case: Case,
    directory: &'a Path,
    workspace: PathBuf,
    pub(super) model: ModelServer,
    pub(super) seed: String,
    response: String,
    image_sizes: Vec<usize>,
    output: String,
}

impl<'a> Fixture<'a> {
    pub(super) fn new(directory: &'a Path, case: Case, turns: usize, bytes: usize) -> Result<Self> {
        let workspace = runtime::workspace(directory);
        let seed = if matches!(case, Case::Forks | Case::Reconnect) {
            text::markdown(bytes / 4)
        } else {
            "Source reply.".into()
        };
        let response = if case == Case::LargeResponses {
            text::markdown(bytes)
        } else {
            String::new()
        };
        let images = if case == Case::Images {
            bytes.div_ceil(128 * 1024)
        } else {
            0
        };
        let script = match case {
            Case::Images => Some(
                (0..images)
                    .map(|index| format!("kraai-view-image image-{index}.png"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Case::ToolOutput => Some("print -n (open --raw output.txt)".into()),
            Case::LargeResponses | Case::Forks | Case::Reconnect => None,
        };
        let mut replies = vec![Reply::Text(seed.clone())];
        if case != Case::Reconnect {
            for number in 1..=turns {
                if let Some(input) = &script {
                    replies.push(Reply::Script(input.clone()));
                }
                replies.push(Reply::Text(format!("Reply {number}\n{response}")));
            }
        }
        let model = ModelServer::with_chunk_size(replies, 2048)?;
        runtime::prepare(directory, &model.url)?;
        let mut image_sizes = Vec::new();
        if case == Case::Images {
            images::enable(directory)?;
            for index in 0..images {
                let image = images::screenshot(index)?;
                image_sizes.push(image.len());
                fs::write(workspace.join(format!("image-{index}.png")), image)?;
            }
        }
        let mut output = String::new();
        if case == Case::ToolOutput {
            output = text::code(bytes * 8);
            fs::write(workspace.join("output.txt"), &output)?;
        }
        Ok(Self {
            case,
            directory,
            workspace,
            model,
            seed,
            response,
            image_sizes,
            output,
        })
    }

    pub(super) fn payload_bytes(&self) -> usize {
        match self.case {
            Case::LargeResponses => self.response.len(),
            Case::Images => self.image_sizes.iter().sum(),
            Case::ToolOutput => self.output.len(),
            Case::Forks | Case::Reconnect => self.seed.len(),
        }
    }

    pub(super) async fn start(&self, probe: Option<&Path>) -> Result<Agent> {
        let mut command = Agent::command(self.directory, &self.workspace, LAYOUT, None);
        if let Some(path) = probe {
            command.env(kraai_perf::GLIBC_SOCKET_ENV, path);
        }
        Agent::launch(command, &self.workspace, LAYOUT == Layout::SocketClients).await
    }

    pub(super) async fn start_peer(&self) -> Result<Agent> {
        let mut peer = self.start(None).await?;
        delete(&mut peer).await?;
        Ok(peer)
    }

    fn params(&self, session: &str) -> Value {
        json!({"sessionId":session, "cwd":self.workspace, "mcpServers":[]})
    }

    pub(super) async fn replay_source(&self, agent: &mut Agent, source: &str) -> Result<()> {
        source.clone_into(&mut agent.session);
        let (_, text) = agent
            .request(6, "session/load", self.params(source))
            .await?;
        ensure!(text == self.seed, "Source history changed");
        Ok(())
    }

    pub(super) async fn turn(&self, agent: &mut Agent, source: &str, number: usize) -> Result<()> {
        let fork = self.case == Case::Forks;
        agent.session = if fork {
            let (result, _) = agent
                .request(2, "session/fork", self.params(source))
                .await?;
            result["sessionId"]
                .as_str()
                .ok_or_eyre("Missing fork ID")?
                .to_owned()
        } else {
            agent.new_session(2, &self.workspace).await?
        };
        ensure!(agent.session != source, "Reused source session");
        let reply = agent.prompt(number).await?;
        ensure!(
            reply == format!("Reply {number}\n{}", self.response),
            "Wrong reply {number}"
        );
        let prompts = self.model.take_prompts().await;
        let tool = matches!(self.case, Case::Images | Case::ToolOutput);
        ensure!(
            prompts.len() == 1 + usize::from(tool)
                && prompts
                    .iter()
                    .all(|request| request.contains(&format!("Run round {number}")))
                && (!fork || prompts[0].contains(&serde_json::to_string(&self.seed)?)),
            "Unexpected request history for turn {number}"
        );
        let mut results = 0;
        let (_, replay) = agent
            .request_with_updates(4, "session/load", self.params(&agent.session), |update| {
                if update["sessionUpdate"] == "tool_call_update" {
                    results += 1;
                    ensure!(
                        update["status"] == "completed",
                        "Script failed on turn {number}"
                    );
                    let followup = prompts.get(1).ok_or_eyre("Unexpected script result")?;
                    self.verify_output(update, followup)?;
                }
                Ok(())
            })
            .await?;
        let prefix = if fork { self.seed.as_str() } else { "" };
        ensure!(
            results == usize::from(tool) && replay.strip_prefix(prefix) == Some(reply.as_str()),
            "Wrong replay for turn {number}"
        );
        if self.case == Case::ToolOutput {
            let dir = history::database(self.directory)
                .join("script-output")
                .join(&agent.session);
            let mut files = fs::read_dir(dir)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            files.retain(|path| path.extension().is_some_and(|ext| ext == "stdout"));
            ensure!(
                files.len() == 1 && fs::read(&files[0])? == self.output.as_bytes(),
                "Incomplete saved script output"
            );
        }
        Ok(())
    }

    fn verify_output(&self, update: &Value, followup: &str) -> Result<()> {
        let blocks = update["content"]
            .as_array()
            .ok_or_eyre("Missing script result")?;
        let mut sizes = Vec::new();
        for block in blocks {
            let content = &block["content"];
            if content["type"] == "image" {
                let data = content["data"].as_str().ok_or_eyre("Missing image data")?;
                ensure!(
                    content["mimeType"] == "image/png"
                        && followup.contains(&format!("data:image/png;base64,{data}")),
                    "Replayed image missing from followup"
                );
                sizes.push(data.len());
            }
        }
        ensure!(
            sizes
                .iter()
                .copied()
                .eq(self.image_sizes.iter().map(|bytes| bytes.div_ceil(3) * 4)),
            "Wrong script images"
        );
        if self.case == Case::ToolOutput {
            let text = update
                .pointer("/content/0/content/text")
                .and_then(Value::as_str)
                .ok_or_eyre("No script text")?;
            ensure!(
                text.contains(&format!("byte_count=\"{}\"", self.output.len()))
                    && text.contains("truncated=\"true\"")
                    && followup.contains(&serde_json::to_string(text)?),
                "Missing output excerpt"
            );
        }
        Ok(())
    }
}
