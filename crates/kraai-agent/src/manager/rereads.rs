use super::*;
use crate::rereads;
use std::borrow::Cow;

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
        let document = self.context_state_store.load(&record.session_id).await?;
        let opened = document.open_files();
        let (script, workspace, stdout, open_files) = (
            script.to_owned(),
            workspace.to_owned(),
            stdout.to_owned(),
            opened.clone(),
        );
        let candidates = tokio::task::spawn_blocking(move || {
            let files = rereads::read_candidate_files(&script, &workspace, &open_files);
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
                &record.session_id,
                &record.source_message_id,
                (&generation.provider_id, &generation.model_id),
            )
            .await?;
        let retained: HashSet<_> = history.iter().map(|message| &message.id).collect();
        let dropped = rereads::drops::by_message(&document.dropped);
        let (ids, results): (Vec<_>, Vec<_>) = history
            .iter()
            .filter(|message| matches!(message.content, ConversationItem::ScriptResult { .. }))
            .map(|message| {
                (
                    message.id.clone(),
                    rereads::request_item(message, &retained, &dropped),
                )
            })
            .unzip();
        let is_open = |file: &rereads::ReadFile| opened.iter().any(|open| open.path == file.path);
        let shown_exactly = |file: &rereads::ReadFile| {
            is_open(file) && crate::context_state::shows_exactly(&document.entries, &file.path)
        };
        let read_open: Vec<_> = shown
            .iter()
            .filter_map(|index| files.get(*index))
            .filter(|file| shown_exactly(file))
            .collect();
        let mut notices = Vec::new();
        if !read_open.is_empty() {
            notices.push(rereads::already_open(&read_open));
        }
        let files: Vec<_> = files
            .into_iter()
            .filter(|file| !shown_exactly(file))
            .collect();
        let reminded = history
            .iter()
            .any(|message| rereads::reminded(&message.content, &retained));
        let (abridged, files, stdout) = tokio::task::spawn_blocking(move || {
            let texts: Vec<_> = results.iter().map(|item| visible_stdout(item)).collect();
            let texts: Vec<_> = texts.iter().map(AsRef::as_ref).collect();
            (rereads::abridge(&stdout, &files, &texts), files, stdout)
        })
        .await?;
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

fn visible_stdout(item: &ConversationItem) -> Cow<'_, str> {
    let ConversationItem::ScriptResult { output, .. } = item else {
        return Cow::Borrowed("");
    };
    match output.display_text() {
        Cow::Borrowed(text) => Cow::Borrowed(stdout_section(text)),
        Cow::Owned(text) => Cow::Owned(stdout_section(&text).to_owned()),
    }
}

fn stdout_section(result: &str) -> &str {
    kraai_script_protocol::parse_tool_call_result(result)
        .and_then(|parsed| {
            parsed
                .sections
                .into_iter()
                .find(|section| section.name == "stdout")
        })
        .map_or("", |section| section.text)
}
