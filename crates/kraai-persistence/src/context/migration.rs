use color_eyre::eyre::{Result, bail};
use kraai_types::{ContextStateEvent, MessageId, SessionId};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::path::PathBuf;

use super::{
    ContextEntry, ContextEntryState, ContextSource, OpenedFile, StoredDocument, replace_entries,
    texts,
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

/// Context documents that could not be upgraded keep their data unchanged under this kind, so
/// one bad document does not keep the database from opening.
pub(super) const UNMIGRATED: &str = "unmigrated_context";

/// Version 3 named open files pinned ones.
const VERSION3_RENAMES: [(&str, &str); 3] = [
    ("\"kind\":\"unpin-file\"", "\"kind\":\"close-file\""),
    ("\"kind\":\"pin-file\"", "\"kind\":\"open-file\""),
    ("\"pinned\":", "\"opened\":"),
];

fn parse(data: ValueRef<'_>, version3: bool) -> Result<Version4, String> {
    let ValueRef::Text(text) = data else {
        return Err(format!("its data is {}, not text", data.data_type()));
    };
    let text = std::str::from_utf8(text).map_err(|error| error.to_string())?;
    let parsed = if version3 {
        let renamed = VERSION3_RENAMES
            .iter()
            .fold(text.to_owned(), |text, (from, to)| text.replace(from, to));
        serde_json::from_str(&renamed)
    } else {
        serde_json::from_str(text)
    };
    parsed.map_err(|error| error.to_string())
}

fn session_id(id: ValueRef<'_>) -> Result<SessionId, String> {
    let ValueRef::Text(id) = id else {
        return Err(format!("its session id is {}, not text", id.data_type()));
    };
    let id = std::str::from_utf8(id).map_err(|error| format!("its session id is {error}"))?;
    SessionId::try_new(id.to_owned()).map_err(|error| format!("its session id is invalid: {error}"))
}

fn shown_id(id: ValueRef<'_>) -> String {
    match id {
        ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
        ValueRef::Null | ValueRef::Integer(_) | ValueRef::Real(_) | ValueRef::Blob(_) => {
            format!("<{}>", id.data_type())
        }
    }
}

/// A context row, by rowid so a malformed id still names exactly one row.
type StoredVersion4 = (i64, String, Result<(SessionId, Version4), String>);

/// Moves entry texts out of every version 3 or 4 context document. A document that cannot be
/// read is set aside byte for byte instead; any other failure fails the migration.
pub(crate) fn migrate_to_v5(connection: &Connection, version3: bool) -> Result<()> {
    let documents: Vec<StoredVersion4> = connection
        .prepare("SELECT rowid, id, data FROM records WHERE kind = 'context'")?
        .query_map([], |row| {
            let (id, data) = (row.get_ref(1)?, row.get_ref(2)?);
            let readable = session_id(id).and_then(|session| Ok((session, parse(data, version3)?)));
            Ok((row.get(0)?, shown_id(id), readable))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (row, id, readable) in documents {
        let (session, version4) = match readable {
            Ok(readable) => readable,
            Err(reason) => {
                tracing::warn!(session_id = %id, %reason,
                    "Keeping a file context that could not be upgraded");
                connection.execute(
                    "UPDATE records SET kind = ?2 WHERE rowid = ?1",
                    params![row, UNMIGRATED],
                )?;
                continue;
            }
        };
        let (mut document, entries) = version4.into_entries();
        replace_entries(connection, &session, &mut document, entries)?;
        connection.execute(
            "UPDATE records SET data = ?2 WHERE rowid = ?1",
            params![row, serde_json::to_string(&document)?],
        )?;
    }
    Ok(())
}

/// Sections version 5 kept in the conversation, which the system prompt holds again.
const VERSION5_PROMPT_SECTIONS: [&str; 3] = ["execution-context", "commands", "profile"];

fn prompt_section(source: &ContextSource) -> bool {
    matches!(source, ContextSource::Instruction { key, .. }
        if VERSION5_PROMPT_SECTIONS.contains(&key.as_str()))
}

fn stored_document(data: ValueRef<'_>) -> Result<StoredDocument, String> {
    let ValueRef::Text(text) = data else {
        return Err(format!("its data is {}, not text", data.data_type()));
    };
    serde_json::from_slice(text).map_err(|error| error.to_string())
}

/// Removes the sections the system prompt holds again from every version 5 context document,
/// with their texts. A document that cannot be read is left as it is.
pub(crate) fn migrate_to_v6(connection: &Connection) -> Result<()> {
    type StoredVersion5 = (i64, String, Result<(SessionId, StoredDocument), String>);
    let documents: Vec<StoredVersion5> = connection
        .prepare("SELECT rowid, id, data FROM records WHERE kind = 'context'")?
        .query_map([], |row| {
            let (id, data) = (row.get_ref(1)?, row.get_ref(2)?);
            let readable = session_id(id).and_then(|session| Ok((session, stored_document(data)?)));
            Ok((row.get(0)?, shown_id(id), readable))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (row, id, readable) in documents {
        let (session, mut document) = match readable {
            Ok(readable) => readable,
            Err(reason) => {
                tracing::warn!(session_id = %id, %reason,
                    "Leaving a file context that could not be upgraded unchanged");
                continue;
            }
        };
        let removed: Vec<_> = document
            .entries
            .iter()
            .filter(|entry| prompt_section(&entry.source))
            .map(|entry| entry.id)
            .collect();
        if removed.is_empty() {
            continue;
        }
        document
            .entries
            .retain(|entry| !prompt_section(&entry.source));
        texts::delete(connection, &session, removed)?;
        document.generation = document.generation.saturating_add(1);
        connection.execute(
            "UPDATE records SET data = ?2 WHERE rowid = ?1",
            params![row, serde_json::to_string(&document)?],
        )?;
    }
    Ok(())
}

pub(super) fn ensure_migrated(connection: &Connection, session: &SessionId) -> Result<()> {
    let Some(parsed) = connection
        .prepare_cached("SELECT data FROM records WHERE kind = ?1 AND id = ?2")?
        .query_row(params![UNMIGRATED, session.as_str()], |row| {
            Ok(parse(row.get_ref(0)?, false))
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
