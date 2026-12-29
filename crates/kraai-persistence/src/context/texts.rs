use std::collections::HashMap;

use color_eyre::eyre::Result;
use kraai_types::SessionId;
use rusqlite::{Connection, params};

fn sql_id(id: u64) -> Result<i64> {
    Ok(i64::try_from(id)?)
}

pub(super) fn read(connection: &Connection, session: &SessionId) -> Result<HashMap<u64, String>> {
    let mut statement =
        connection.prepare_cached("SELECT id, text FROM context_texts WHERE session_id = ?1")?;
    let rows = statement.query_map([session.as_str()], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    rows.map(|row| {
        let (id, text) = row?;
        Ok((u64::try_from(id)?, text))
    })
    .collect()
}

pub(super) fn insert(
    connection: &Connection,
    session: &SessionId,
    id: u64,
    text: &str,
) -> Result<()> {
    connection
        .prepare_cached("INSERT INTO context_texts(session_id, id, text) VALUES (?1, ?2, ?3)")?
        .execute(params![session.as_str(), sql_id(id)?, text])?;
    Ok(())
}

pub(super) fn delete(
    connection: &Connection,
    session: &SessionId,
    ids: impl IntoIterator<Item = u64>,
) -> Result<()> {
    let mut statement =
        connection.prepare_cached("DELETE FROM context_texts WHERE session_id = ?1 AND id = ?2")?;
    for id in ids {
        statement.execute(params![session.as_str(), sql_id(id)?])?;
    }
    Ok(())
}

pub(super) fn delete_session(connection: &Connection, session: &SessionId) -> Result<()> {
    connection.execute(
        "DELETE FROM context_texts WHERE session_id = ?1",
        [session.as_str()],
    )?;
    Ok(())
}

pub(super) fn fork(connection: &Connection, source: &SessionId, fork: &SessionId) -> Result<()> {
    connection.execute(
        "INSERT INTO context_texts(session_id, id, text)
         SELECT ?2, id, text FROM context_texts WHERE session_id = ?1",
        [source.as_str(), fork.as_str()],
    )?;
    Ok(())
}
