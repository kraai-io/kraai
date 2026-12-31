use std::path::{Path, PathBuf};

use color_eyre::eyre::{OptionExt, Result};
use kraai_persistence::{
    AppendMessageRequest, NewMessage, Persistence, SessionMeta, SessionStore, next_id,
};
use kraai_types::{
    AssistantItem, AssistantPhase, ConversationItem, Message, MessageGeneration, MessageId,
    MessageStatus, SessionId,
};

use super::runtime;

/// A single character, because the TUI may draw only the changed part of a longer title.
pub(crate) const TITLE: char = '★';

pub(crate) fn database(directory: &Path) -> PathBuf {
    kraai_perf::storage(directory).join("data")
}

pub(crate) async fn store(
    directory: &Path,
    contents: Vec<ConversationItem>,
    generation: Option<&MessageGeneration>,
) -> Result<SessionId> {
    let persistence = Persistence::open(&database(directory)).await?;
    let session = create_session(&persistence, &runtime::workspace(directory)).await?;
    let messages = new_messages(contents, generation);
    persistence
        .conversations()
        .append_messages(&session, None, messages, None, None)
        .await?;
    Ok(session)
}

pub(crate) async fn seed_for_reads(
    directory: &Path,
    contents: Vec<ConversationItem>,
) -> Result<SessionId> {
    let database = database(directory);
    let persistence = Persistence::open(&database).await?;
    let id = create_session(&persistence, &runtime::workspace(directory)).await?;
    let mut session = persistence
        .sessions()
        .get(&id)
        .await?
        .ok_or_eyre("Missing fixture session")?;
    {
        // Keep changes to the bulk writer from changing the reader worker's CPU frequency.
        let mut connection = rusqlite::Connection::open(database.join("kraai.sqlite3"))?;
        let transaction = connection.transaction()?;
        let mut insert = transaction.prepare(
            "INSERT INTO records(kind, id, session_id, data) VALUES ('message', ?1, ?2, ?3)",
        )?;
        for (index, content) in contents.into_iter().enumerate() {
            let message = Message {
                id: MessageId::new(format!("{index:026}")),
                parent_id: session.tip_id.take(),
                content,
                status: MessageStatus::Complete,
                agent_profile_id: None,
                generation: None,
            };
            insert.execute(rusqlite::params![
                message.id.as_str(),
                id.as_str(),
                serde_json::to_string(&message)?
            ])?;
            session.tip_id = Some(message.id);
        }
        drop(insert);
        transaction.commit()?;
    }
    persistence.sessions().save(&session).await?;
    Ok(id)
}

pub(crate) fn new_messages(
    contents: Vec<ConversationItem>,
    generation: Option<&MessageGeneration>,
) -> Vec<NewMessage> {
    contents
        .into_iter()
        .map(|content| NewMessage {
            id: MessageId::new(next_id()),
            generation: generation
                .filter(|_| matches!(content, ConversationItem::Assistant { .. }))
                .cloned(),
            content,
            status: MessageStatus::Complete,
            agent_profile_id: None,
        })
        .collect()
}

pub(crate) async fn create_session(
    persistence: &Persistence,
    workspace: &Path,
) -> Result<SessionId> {
    let session = SessionId::new("performance-history");
    persistence
        .sessions()
        .save(&SessionMeta {
            revision: 0,
            id: session.clone(),
            tip_id: None,
            workspace_dir: workspace.to_path_buf(),
            created_at: 1,
            updated_at: 1,
            title: Some(TITLE.into()),
            selected_profile_id: Some(kraai_perf::PROFILE.into()),
            selected_model: None,
            forked_from: Vec::new(),
        })
        .await?;
    Ok(session)
}

pub(crate) fn content(index: usize, bytes: usize) -> ConversationItem {
    let text = "0123456789abcde\n".repeat(bytes / 16);
    if index.is_multiple_of(2) {
        ConversationItem::User {
            content: text.into(),
        }
    } else {
        ConversationItem::Assistant {
            items: vec![AssistantItem::Text {
                phase: AssistantPhase::FinalAnswer,
                text,
            }],
        }
    }
}

pub(crate) async fn append(
    persistence: &Persistence,
    session: &SessionId,
    contents: Vec<ConversationItem>,
) -> Result<Vec<MessageId>> {
    let mut ids = Vec::with_capacity(contents.len());
    for content in contents {
        let appended = persistence
            .conversations()
            .append_message(AppendMessageRequest {
                session_id: session.clone(),
                content,
                status: MessageStatus::Complete,
                agent_profile_id: None,
                generation: None,
                title_if_first_message: None,
            })
            .await?;
        ids.push(appended.message.id);
    }
    Ok(ids)
}
