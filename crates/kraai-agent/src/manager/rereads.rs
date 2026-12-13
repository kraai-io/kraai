use super::*;
use crate::rereads;

pub struct AbridgedStdout {
    pub stdout: String,
    pub references: Vec<MessageId>,
}

impl AgentManager {
    pub async fn abridge_rereads(
        &self,
        source_message: &MessageId,
        script: &str,
        workspace: &Path,
        stdout: &str,
    ) -> AgentResult<Option<AbridgedStdout>> {
        let (script, workspace, stdout) =
            (script.to_owned(), workspace.to_owned(), stdout.to_owned());
        let candidates = tokio::task::spawn_blocking(move || {
            let files = rereads::read_candidate_files(&script, &workspace);
            rereads::has_rereads(&stdout, &files).then_some((files, stdout))
        })
        .await?;
        let Some((files, stdout)) = candidates else {
            return Ok(None);
        };
        let Some(generation) = self
            .message_store
            .get(source_message)
            .await?
            .and_then(|message| message.generation)
        else {
            return Ok(None);
        };
        let history = self
            .retained_history(
                source_message,
                (&generation.provider_id, &generation.model_id),
            )
            .await?;
        let retained: HashSet<_> = history.iter().map(|message| &message.id).collect();
        let (ids, texts): (Vec<_>, Vec<_>) = history
            .iter()
            .filter(|message| matches!(message.content, ConversationItem::ScriptResult { .. }))
            .map(|message| {
                let item = rereads::model_item(&message.content, &retained);
                (message.id.clone(), visible_stdout(&item))
            })
            .unzip();
        let abridged = tokio::task::spawn_blocking(move || {
            let texts: Vec<_> = texts.iter().map(String::as_str).collect();
            rereads::abridge(&stdout, &files, &texts)
        })
        .await?;
        Ok(abridged.map(|abridged| AbridgedStdout {
            stdout: abridged.stdout,
            references: abridged
                .references
                .into_iter()
                .filter_map(|index| ids.get(index).cloned())
                .collect(),
        }))
    }
}

fn visible_stdout(item: &ConversationItem) -> String {
    let ConversationItem::ScriptResult { output, .. } = item else {
        return String::new();
    };
    let text = output.display_text();
    kraai_script_protocol::parse_tool_call_result(&text)
        .and_then(|parsed| {
            parsed
                .sections
                .into_iter()
                .find(|section| section.name == "stdout")
        })
        .map(|section| section.text.to_owned())
        .unwrap_or_default()
}
