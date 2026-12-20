use std::collections::HashSet;

use color_eyre::eyre::Result;
use kraai_types::{MessageId, SessionId};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::database::{read_record, write_record};

pub(super) const DROPS: &str = "context_drops";

/// Lines of a script result's stdout the model no longer sees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedRead {
    pub message: MessageId,
    /// The digest of the stdout `lines` index into.
    pub stdout_digest: String,
    pub lines: Vec<DroppedLines>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedLines {
    pub start: usize,
    pub len: usize,
    pub pointer: String,
}

pub(super) fn read(connection: &Connection, session: &SessionId) -> Result<Vec<DroppedRead>> {
    Ok(read_record(connection, DROPS, session.as_str())?.unwrap_or_default())
}

pub(super) fn append(
    connection: &Connection,
    session: &SessionId,
    added: Vec<DroppedRead>,
) -> Result<()> {
    if added.is_empty() {
        return Ok(());
    }
    let mut drops = read(connection, session)?;
    drops.extend(added);
    write_record(connection, DROPS, session.as_str(), Some(session), &drops)
}

pub(super) fn revert(
    connection: &Connection,
    session: &SessionId,
    messages: &HashSet<MessageId>,
) -> Result<()> {
    let mut drops = read(connection, session)?;
    let before = drops.len();
    drops.retain(|drop| !messages.contains(&drop.message));
    if drops.len() == before {
        return Ok(());
    }
    write_record(connection, DROPS, session.as_str(), Some(session), &drops)
}
