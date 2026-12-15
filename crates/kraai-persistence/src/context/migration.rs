use color_eyre::eyre::{Result, bail};
use kraai_types::{ContextStateEvent, MessageId, SessionId};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::path::PathBuf;

use super::{
    ContextEntry, ContextEntryState, ContextSource, OpenedFile, StoredDocument, replace_entries,
};

/// A version 4 document, which kept every entry's text inline. Documents written before
/// entries existed have `snapshots` and `instructions` instead.
#[derive(Deserialize)]
struct Version4 {
    #[serde(default)]
    opened: Vec<OpenedFile>,
    events: Vec<ContextStateEvent>,
    #[serde(default)]
    entries: Vec<Version4Entry>,
    #[serde(default)]
    sequence: u64,
    #[serde(default)]
    snapshots: Vec<Version4Snapshot>,
    #[serde(default)]
    instructions: Vec<Version4Instruction>,
}

#[derive(Deserialize)]
struct Version4Entry {
    #[serde(default)]
    anchor: Option<MessageId>,
    source: ContextSource,
    state: ContextEntryState,
    text: String,
    #[serde(default)]
    changes: u32,
    #[serde(default)]
    changed_at: u64,
    #[serde(default)]
    added: bool,
}

#[derive(Deserialize)]
struct Version4Snapshot {
    path: PathBuf,
    opened_event: String,
    anchor: MessageId,
    text: String,
}

#[derive(Deserialize)]
struct Version4Instruction {
    key: String,
    label: String,
    anchor: Option<MessageId>,
    text: String,
}

fn current(anchor: Option<MessageId>, source: ContextSource, text: String) -> ContextEntry {
    ContextEntry {
        id: None,
        anchor,
        source,
        state: ContextEntryState::Current,
        text,
        changes: 0,
        changed_at: 0,
        added: false,
    }
}

impl Version4 {
    fn into_entries(self) -> (StoredDocument, Vec<ContextEntry>) {
        let instructions = self.instructions.into_iter().map(|section| {
            current(
                section.anchor,
                ContextSource::Instruction {
                    key: section.key,
                    label: section.label,
                },
                section.text,
            )
        });
        let snapshots = self.snapshots.into_iter().map(|snapshot| {
            current(
                Some(snapshot.anchor),
                ContextSource::File {
                    path: snapshot.path,
                    opened_event: snapshot.opened_event,
                },
                snapshot.text,
            )
        });
        let entries = self.entries.into_iter().map(|entry| ContextEntry {
            id: None,
            anchor: entry.anchor,
            source: entry.source,
            state: entry.state,
            text: entry.text,
            changes: entry.changes,
            changed_at: entry.changed_at,
            added: entry.added,
        });
        let document = StoredDocument {
            generation: 0,
            opened: self.opened,
            events: self.events,
            entries: Vec::new(),
            sequence: self.sequence,
            next_entry: 0,
        };
        (
            document,
            instructions.chain(snapshots).chain(entries).collect(),
        )
    }
}

/// Version 4 documents that could not be read keep their data unchanged under this kind, so
/// one bad document does not keep the database from opening.
pub(super) const UNMIGRATED: &str = "unmigrated_context";

fn parse(data: ValueRef<'_>) -> Result<Version4, String> {
    let ValueRef::Text(text) = data else {
        return Err(format!("its data is {}, not text", data.data_type()));
    };
    let text = std::str::from_utf8(text).map_err(|error| error.to_string())?;
    serde_json::from_str(text).map_err(|error| error.to_string())
}

/// Moves entry texts out of every version 4 context document. A document that cannot be read
/// is set aside instead; any other failure fails the migration.
pub(crate) fn migrate_from_v4(connection: &Connection) -> Result<()> {
    let documents: Vec<(String, Result<Version4, String>)> = connection
        .prepare("SELECT id, data FROM records WHERE kind = 'context'")?
        .query_map([], |row| Ok((row.get(0)?, parse(row.get_ref(1)?))))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, document) in documents {
        let readable = SessionId::try_new(id.clone())
            .map_err(|error| format!("its session id is invalid: {error}"))
            .and_then(|session| Ok((session, document?)));
        let (session, version4) = match readable {
            Ok(readable) => readable,
            Err(reason) => {
                tracing::warn!(session_id = %id, %reason,
                    "Keeping a file context that could not be upgraded");
                connection.execute(
                    "UPDATE records SET kind = ?2 WHERE kind = 'context' AND id = ?1",
                    params![id, UNMIGRATED],
                )?;
                continue;
            }
        };
        let (mut document, entries) = version4.into_entries();
        replace_entries(connection, &session, &mut document, entries)?;
        connection.execute(
            "UPDATE records SET data = ?2 WHERE kind = 'context' AND id = ?1",
            params![session.as_str(), serde_json::to_string(&document)?],
        )?;
    }
    Ok(())
}

pub(super) fn ensure_migrated(connection: &Connection, session: &SessionId) -> Result<()> {
    let Some(parsed) = connection
        .prepare_cached("SELECT data FROM records WHERE kind = ?1 AND id = ?2")?
        .query_row(params![UNMIGRATED, session.as_str()], |row| {
            Ok(parse(row.get_ref(0)?))
        })
        .optional()?
    else {
        return Ok(());
    };
    let reason = parsed
        .err()
        .unwrap_or_else(|| String::from("it was unreadable when the database was upgraded"));
    bail!(
        "The file context of session {session} could not be upgraded: {reason}. Its \
         original data is kept unchanged; delete the session to discard it"
    )
}
