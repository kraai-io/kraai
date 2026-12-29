use crate::database::{
    LeaseTokens, assert_owner, bump_revision, parse_session_id, record_session, write_record_json,
};
use color_eyre::eyre::{Result, ensure};
use kraai_types::{MessageId, SessionId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};

fn referencing_sessions(connection: &Connection, id: &str) -> Result<BTreeSet<SessionId>> {
    let mut statement = connection.prepare_cached(
        "WITH RECURSIVE descendants(id) AS (
                SELECT ?1
                UNION SELECT records.id FROM descendants CROSS JOIN records
                    WHERE records.kind = 'message' AND json_valid(records.data)
                    AND json_extract(records.data, '$.parent_id') = +descendants.id
            ) SELECT id FROM sessions WHERE tip_id IN (SELECT id FROM descendants)",
    )?;
    statement
        .query_map([id], |row| row.get::<_, String>(0))?
        .map(|session| parse_session_id(session?))
        .collect()
}

fn message_sessions(
    connection: &Connection,
    id: &str,
    associated_session: Option<&SessionId>,
) -> Result<BTreeSet<SessionId>> {
    let mut sessions = referencing_sessions(connection, id)?;
    let mut statement = connection.prepare_cached(
        "SELECT id FROM sessions WHERE id = ?2
            OR id = (SELECT session_id FROM records WHERE kind = 'message' AND id = ?1)",
    )?;
    let associated = statement.query_map(
        params![id, associated_session.map(SessionId::as_str)],
        |row| row.get::<_, String>(0),
    )?;
    for session in associated {
        sessions.insert(parse_session_id(session?)?);
    }
    Ok(sessions)
}

pub(crate) fn message_referenced(connection: &Connection, id: &str) -> Result<bool> {
    if !referencing_sessions(connection, id)?.is_empty() {
        return Ok(true);
    }
    // An unreadable message hides its parent, which may be this one.
    let mut statement = connection.prepare_cached(
        "SELECT id FROM records INDEXED BY records_unreadable_messages
            WHERE kind = 'message' AND NOT json_valid(data)",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if !referencing_sessions(connection, &row.get::<_, String>(0)?)?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn assert_message_owners(
    connection: &Connection,
    leases: &LeaseTokens,
    id: &str,
    associated_session: Option<&SessionId>,
) -> Result<BTreeSet<SessionId>> {
    let mut cursor = id.to_string();
    let mut associated_session = associated_session;
    let mut visited = HashSet::new();
    loop {
        ensure!(
            visited.insert(cursor.clone()),
            "Corrupt message parent graph: cycle repeats message {cursor}"
        );
        if let Some(session) = associated_session {
            assert_owner(connection, leases, session)?;
        }
        if let Some(session) = record_session(connection, "message", &cursor)?
            && Some(&session) != associated_session
        {
            assert_owner(connection, leases, &session)?;
        }
        let sessions = message_sessions(connection, &cursor, associated_session)?;
        for session in &sessions {
            assert_owner(connection, leases, session)?;
        }
        if !sessions.is_empty() {
            return Ok(sessions);
        }
        let parent: Option<Option<String>> = connection
            .prepare_cached(
                "SELECT json_extract(data, '$.parent_id') FROM records WHERE kind = 'message' AND id = ?1",
            )?
            .query_row([&cursor], |row| row.get(0))
            .optional()?;
        let Some(parent) = parent.flatten() else {
            return Ok(sessions);
        };
        cursor = parent;
        associated_session = None;
    }
}

pub(crate) fn message_session_for_save(
    connection: &Connection,
    leases: &LeaseTokens,
    id: &MessageId,
    parent_id: Option<&MessageId>,
) -> Result<Option<SessionId>> {
    let (session, exists): (Option<String>, bool) = connection
        .prepare_cached(
            "SELECT records.session_id, sessions.id IS NOT NULL
             FROM records LEFT JOIN sessions ON sessions.id = records.session_id
             WHERE records.kind = 'message' AND records.id = ?1",
        )?
        .query_row([id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?
        .unwrap_or_default();
    let session = session.map(parse_session_id).transpose()?;
    if !exists && let Some(parent) = parent_id {
        assert_message_owners(connection, leases, parent.as_str(), None)?;
        if session.is_none() {
            return record_session(connection, "message", parent.as_str());
        }
    }
    Ok(session)
}

pub(crate) fn write_message_record(
    connection: &Connection,
    leases: &LeaseTokens,
    kind: &str,
    id: &str,
    associated_session: Option<&SessionId>,
    value: &impl Serialize,
) -> Result<()> {
    write_message_json(
        connection,
        leases,
        kind,
        id,
        associated_session,
        serde_json::to_string(value),
    )
}

pub(crate) fn insert_fresh_message(
    connection: &Connection,
    id: &str,
    session: &SessionId,
    json: &str,
) -> Result<bool> {
    let inserted = connection
        .prepare_cached(
            "INSERT INTO records(kind, id, session_id, data)
         SELECT 'message', ?1, ?2, ?3
         WHERE NOT EXISTS (SELECT 1 FROM sessions WHERE tip_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM records WHERE kind = 'message' AND json_valid(data)
                           AND json_extract(data, '$.parent_id') = ?1)
           AND NOT EXISTS (SELECT 1 FROM stream_deltas WHERE message_id = ?1)
         ON CONFLICT(kind, id) DO NOTHING",
        )?
        .execute(params![id, session.as_str(), json])?;
    Ok(inserted == 1)
}

pub(crate) fn update_local_tip(connection: &Connection, id: &str, json: &str) -> Result<bool> {
    let session = connection
        .prepare_cached(
            "UPDATE records AS target SET data = ?2
         WHERE kind = 'message' AND id = ?1
           AND EXISTS (SELECT 1 FROM sessions WHERE id = target.session_id AND tip_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM sessions WHERE tip_id = ?1 AND id != target.session_id)
           AND NOT EXISTS (SELECT 1 FROM records WHERE kind = 'message' AND json_valid(data)
                           AND json_extract(data, '$.parent_id') = ?1)
         RETURNING session_id",
        )?
        .query_row(params![id, json], |row| row.get::<_, String>(0))
        .optional()?;
    let Some(session) = session else {
        return Ok(false);
    };
    bump_revision(connection, &parse_session_id(session)?)?;
    crate::stream_deltas::clear_stream_deltas(connection, id)?;
    Ok(true)
}

fn only_associated_session(connection: &Connection, id: &str, session: &SessionId) -> Result<bool> {
    let only_session = connection
        .prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM sessions WHERE id = ?2
                AND NOT EXISTS(
                    SELECT 1 FROM records WHERE kind = 'message' AND id = ?1 AND session_id != ?2
                )
                AND NOT EXISTS(SELECT 1 FROM sessions WHERE tip_id = ?1 AND id IS NOT ?2)
                AND (
                    NOT EXISTS(
                        SELECT 1 FROM records WHERE kind = 'message' AND json_valid(data)
                        AND json_extract(data, '$.parent_id') = ?1
                    )
                    OR NOT EXISTS(
                        SELECT 1 FROM sessions INDEXED BY sessions_tip
                        WHERE tip_id IS NOT NULL AND id IS NOT ?2
                    )
                )
            )",
        )?
        .query_row(params![id, session.as_str()], |row| row.get(0))?;
    Ok(only_session)
}

pub(crate) fn write_message_json(
    connection: &Connection,
    leases: &LeaseTokens,
    kind: &str,
    id: &str,
    associated_session: Option<&SessionId>,
    json: serde_json::Result<String>,
) -> Result<()> {
    let sessions = if leases.exclusive
        && let Some(session) = associated_session
        && only_associated_session(connection, id, session)?
    {
        BTreeSet::new()
    } else {
        assert_message_owners(connection, leases, id, associated_session)?
    };
    write_record_json(connection, kind, id, associated_session, &json?)?;
    if kind == "message" {
        crate::stream_deltas::clear_stream_deltas(connection, id)?;
    }
    for session in sessions {
        if Some(&session) != associated_session {
            bump_revision(connection, &session)?;
        }
    }
    Ok(())
}

pub(crate) fn delete_message_record(
    connection: &Connection,
    leases: &LeaseTokens,
    kind: &str,
    id: &str,
) -> Result<()> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM records WHERE kind = ?1 AND id = ?2)",
        params![kind, id],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(());
    }
    let associated_session = record_session(connection, kind, id)?;
    let sessions = assert_message_owners(connection, leases, id, associated_session.as_ref())?;
    connection.execute(
        "DELETE FROM records WHERE kind = ?1 AND id = ?2",
        params![kind, id],
    )?;
    if kind == "message" {
        crate::stream_deltas::clear_stream_deltas(connection, id)?;
    }
    for session in sessions {
        bump_revision(connection, &session)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
