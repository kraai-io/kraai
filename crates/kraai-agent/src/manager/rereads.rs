use super::*;
use crate::rereads;

pub struct AbridgedStdout {
    pub stdout: String,
    pub references: Vec<MessageId>,
    pub notices: Vec<String>,
    pub reminder: bool,
}

impl AgentManager {
    pub async fn abridge_rereads(
        &self,
        record: &kraai_persistence::ScriptExecutionRecord,
        script: &str,
        workspace: &Path,
        stdout: &str,
    ) -> AgentResult<Option<AbridgedStdout>> {
        let opened: Vec<_> = self
            .context_state_store
            .load(&record.session_id)
            .await?
            .open_files()
            .into_iter()
            .map(|open| open.path)
            .collect();
        let (script, workspace, stdout, open_paths) = (
            script.to_owned(),
            workspace.to_owned(),
            stdout.to_owned(),
            opened.clone(),
        );
        let candidates = tokio::task::spawn_blocking(move || {
            let files = rereads::read_candidate_files(&script, &workspace, &open_paths);
            let shown = rereads::shown_files(&stdout, &files);
            (!shown.is_empty()).then_some((files, shown, stdout))
        })
        .await?;
        let Some((files, shown, stdout)) = candidates else {
            return Ok(None);
        };
        let Some(generation) = self
            .message_store
            .get(&record.source_message_id)
            .await?
            .and_then(|message| message.generation)
        else {
            return Ok(None);
        };
        let history = self
            .retained_history(
                &record.source_message_id,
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
        let reminded = history
            .iter()
            .any(|message| rereads::reminded(&message.content, &retained));
        let (abridged, files, stdout) = tokio::task::spawn_blocking(move || {
            let texts: Vec<_> = texts.iter().map(String::as_str).collect();
            (rereads::abridge(&stdout, &files, &texts), files, stdout)
        })
        .await?;
        let is_open = |file: &&rereads::ReadFile| opened.contains(&file.path);
        let read_open: Vec<_> = shown
            .iter()
            .filter_map(|index| files.get(*index))
            .filter(is_open)
            .collect();
        let mut notices = Vec::new();
        if !read_open.is_empty() {
            notices.push(rereads::already_open(&read_open));
        }
        let can_open = record
            .profile
            .commands
            .iter()
            .any(|command| command == kraai_commands::open_files::METADATA.id);
        let unopened: Vec<_> = abridged
            .iter()
            .flat_map(|abridged| &abridged.files)
            .filter_map(|index| files.get(*index))
            .filter(|file| !is_open(file))
            .collect();
        let reminder = can_open && !reminded && !unopened.is_empty();
        if reminder {
            notices.push(rereads::reminder(&unopened));
        }
        let (stdout, references) = match abridged {
            Some(abridged) => (
                abridged.stdout,
                abridged
                    .references
                    .into_iter()
                    .filter_map(|index| ids.get(index).cloned())
                    .collect(),
            ),
            None if notices.is_empty() => return Ok(None),
            None => (stdout, Vec::new()),
        };
        Ok(Some(AbridgedStdout {
            stdout,
            references,
            notices,
            reminder,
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
