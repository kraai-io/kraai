use crate::database::{now_nanos, read_record, write_transaction};
use crate::{MessageOutline, SqliteSessionStore};
use color_eyre::eyre::{Result, ensure, eyre};
use kraai_types::{MessageStatus, SessionId};
use rusqlite::{Connection, OptionalExtension, params};
use std::time::Duration;

pub const LEASE_DURATION: Duration = Duration::from_secs(30);
pub const LEASE_RENEWAL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionObservation {
    pub revision: i64,
    pub lease_active: bool,
    pub lease_expired: bool,
    pub lease_expires_at: i64,
    pub turn_timer: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SnapshotStatus {
    pub observation: Option<SessionObservation>,
    pub owns_turn: bool,
    pub queued_messages: usize,
}

pub(crate) fn read_snapshot_status(
    connection: &Connection,
    leases: &crate::database::LeaseTokens,
    session: &SessionId,
) -> Result<SnapshotStatus> {
    let expected = leases.get(session);
    let observation = if leases.exclusive && expected.is_some() {
        None
    } else {
        read_observation_and_token(connection, session, now_nanos()?)?
    };
    let owns_turn = expected.is_some_and(|token| {
        leases.exclusive
            || observation.as_ref().is_some_and(|(state, stored)| {
                *stored == token && (state.lease_active || state.lease_expired)
            })
    });
    Ok(SnapshotStatus {
        observation: observation.map(|(state, _)| state),
        owns_turn,
        queued_messages: crate::queue::queue_count(connection, session)?,
    })
}

fn read_observation(
    connection: &Connection,
    session: &SessionId,
    now: i64,
) -> Result<Option<SessionObservation>> {
    Ok(read_observation_and_token(connection, session, now)?.map(|(state, _)| state))
}

fn read_observation_and_token(
    connection: &Connection,
    session: &SessionId,
    now: i64,
) -> Result<Option<(SessionObservation, i64)>> {
    Ok(connection
        .prepare_cached(
            "SELECT revision, lease_active AND lease_expires_at >= ?2,
                 lease_active AND lease_expires_at < ?2, lease_expires_at, turn_timer, lease_token
             FROM sessions WHERE id = ?1",
        )?
        .query_row(params![session.as_str(), now], |row| {
            Ok((
                SessionObservation {
                    revision: row.get(0)?,
                    lease_active: row.get(1)?,
                    lease_expired: row.get(2)?,
                    lease_expires_at: row.get(3)?,
                    turn_timer: row.get(4)?,
                },
                row.get(5)?,
            ))
        })
        .optional()?)
}

fn claimed_token(transaction: &rusqlite::Transaction<'_>, session: &SessionId) -> Result<i64> {
    Ok(transaction
        .prepare_cached("SELECT lease_token FROM sessions WHERE id = ?1")?
        .query_row([session.as_str()], |row| row.get(0))?)
}

fn ensure_claimable(connection: &Connection, session: &SessionId) -> Result<i64> {
    let (active, expires_at): (bool, i64) = connection
        .prepare_cached("SELECT lease_active, lease_expires_at FROM sessions WHERE id = ?1")?
        .query_row([session.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?
        .ok_or_else(|| {
            eyre!(kraai_execution_types::DomainError::not_found(format!(
                "Session not found: {session}"
            )))
        })?;
    let now = now_nanos()?;
    ensure!(
        !active || expires_at < now,
        kraai_execution_types::DomainError::conflict(format!(
            "Session {session} is already running in another instance"
        ))
    );
    Ok(now)
}

fn lease_expiry(now: i64, duration: Duration) -> Result<i64> {
    now.checked_add(i64::try_from(duration.as_nanos())?)
        .ok_or_else(|| eyre!("Lease expiry overflow"))
}

fn renew(connection: &Connection, session: &SessionId, expected: i64, expiry: i64) -> Result<()> {
    let updated = connection
        .prepare_cached(
            "UPDATE sessions SET lease_expires_at = ?3
             WHERE id = ?1 AND lease_active = 1 AND lease_token = ?2",
        )?
        .execute(params![session.as_str(), expected, expiry])?;
    ensure!(
        updated == 1,
        kraai_execution_types::DomainError::conflict(format!(
            "Ownership of session {session} was lost"
        ))
    );
    Ok(())
}

impl SqliteSessionStore {
    pub async fn snapshot_status(&self, session_id: &SessionId) -> Result<SnapshotStatus> {
        let session = session_id.clone();
        self.database
            .read(move |connection, leases| read_snapshot_status(connection, leases, &session))
            .await
    }

    pub async fn observe(&self, session_id: &SessionId) -> Result<Option<SessionObservation>> {
        let session = session_id.clone();
        self.database
            .read(move |connection, _| read_observation(connection, &session, now_nanos()?))
            .await
    }

    pub async fn observe_all(
        &self,
        sessions: Vec<SessionId>,
    ) -> Result<Vec<Result<Option<SessionObservation>>>> {
        if sessions.is_empty() {
            return Ok(Vec::new());
        }
        self.database
            .read(move |connection, _| {
                let now = now_nanos()?;
                Ok(sessions
                    .iter()
                    .map(|session| read_observation(connection, session, now))
                    .collect())
            })
            .await
    }

    pub fn exclusive(&self) -> bool {
        self.database.leases().exclusive
    }

    pub async fn resume_unfinished_turns(&self) -> Result<Vec<SessionId>> {
        ensure!(self.exclusive(), "Recovery requires exclusive access");
        self.database
            .read(|connection, leases| {
                let mut statement = connection.prepare(
                    "SELECT id, lease_token FROM sessions WHERE lease_active = 1 ORDER BY id",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?;
                let mut sessions = Vec::new();
                for row in rows {
                    let (id, token) = row?;
                    let session = crate::database::parse_session_id(id)?;
                    leases.insert(session.clone(), token);
                    sessions.push(session);
                }
                Ok(sessions)
            })
            .await
    }

    pub async fn ensure_writable(&self, session_id: &SessionId) -> Result<()> {
        if self.exclusive() {
            return Ok(());
        }
        let session = session_id.clone();
        self.database
            .read(move |connection, leases| {
                crate::database::assert_owner(connection, leases, &session)
            })
            .await
    }

    pub async fn owns_turn(&self, session_id: &SessionId) -> Result<bool> {
        let Some(expected) = self.database.leases().get(session_id) else {
            return Ok(false);
        };
        if self.exclusive() {
            return Ok(true);
        }
        let session = session_id.clone();
        self.database
            .read(move |connection, _| {
                Ok(connection
                    .prepare_cached(
                        "SELECT lease_active AND lease_token = ?2 FROM sessions WHERE id = ?1",
                    )?
                    .query_row(params![session.as_str(), expected], |row| row.get(0))
                    .optional()?
                    .unwrap_or(false))
            })
            .await
    }

    pub async fn claim_turn(&self, session_id: &SessionId) -> Result<()> {
        if self.exclusive() {
            let session = session_id.clone();
            let claimed = session.clone();
            return self
                .database
                .transaction_with_commit(
                    move |connection, _| {
                        let changed = connection
                            .prepare_cached(
                                "UPDATE sessions SET lease_active = 1, lease_expires_at = 0,
                                 lease_token = lease_token + 1, revision = revision + 1
                                 WHERE id = ?1 AND NOT lease_active",
                            )?
                            .execute([session.as_str()])?;
                        ensure!(
                            changed == 1,
                            kraai_execution_types::DomainError::conflict(format!(
                                "Session {session} is missing or already active"
                            ))
                        );
                        claimed_token(connection, &session)
                    },
                    move |leases, token| leases.insert(claimed, *token),
                )
                .await
                .map(drop);
        }
        self.claim_turn_for(session_id, self.turn_lease_duration)
            .await
    }

    pub async fn claim_turn_for(&self, session_id: &SessionId, duration: Duration) -> Result<()> {
        ensure!(!self.exclusive(), "Timed leases require a shared database");
        ensure!(!duration.is_zero(), "Lease duration must be positive");
        let session = session_id.clone();
        self.database
            .read(move |connection, _| ensure_claimable(connection, &session).map(drop))
            .await?;
        let session = session_id.clone();
        self.database
            .run(move |connection, leases| {
                let token = write_transaction(connection, "claim_turn", |transaction| {
                    let now = ensure_claimable(transaction, &session)?;
                    transaction
                        .prepare_cached(
                            "UPDATE sessions SET lease_active = 1, lease_token = lease_token + 1,
                         lease_expires_at = ?2, revision = revision + 1
                         WHERE id = ?1",
                        )?
                        .execute(params![session.as_str(), lease_expiry(now, duration)?])?;
                    claimed_token(transaction, &session)
                })?;
                leases.insert(session, token);
                Ok(())
            })
            .await
    }

    pub async fn renew_turn(&self, session_id: &SessionId) -> Result<()> {
        let expected = self
            .database
            .leases()
            .get(session_id)
            .ok_or_else(|| eyre!("Session is not owned by this runtime"))?;
        self.renew_expected(session_id.clone(), expected).await
    }

    async fn renew_expected(&self, session: SessionId, expected: i64) -> Result<()> {
        let duration = self.turn_lease_duration;
        self.database
            .transaction(move |connection, _| {
                renew(
                    connection,
                    &session,
                    expected,
                    lease_expiry(now_nanos()?, duration)?,
                )
            })
            .await
    }

    pub async fn renew_turns(
        &self,
        turns: &[(SessionId, i64)],
    ) -> Vec<(SessionId, i64, color_eyre::Report)> {
        if turns.is_empty() {
            return Vec::new();
        }
        let batch = turns.to_vec();
        let duration = self.turn_lease_duration;
        let result = self
            .database
            .transaction(move |connection, leases| {
                let expiry = lease_expiry(now_nanos()?, duration)?;
                let mut failed = Vec::new();
                for (session, expected) in batch {
                    if leases.get(&session) != Some(expected) {
                        continue;
                    }
                    if let Err(error) = renew(connection, &session, expected, expiry) {
                        if !error.is::<kraai_execution_types::DomainError>() {
                            return Err(error);
                        }
                        failed.push((session, expected, error));
                    }
                }
                Ok(failed)
            })
            .await;
        let error = match result {
            Ok(failed) => return failed,
            Err(error) => error,
        };
        let busy = error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            == Some(rusqlite::ErrorCode::DatabaseBusy);
        let mut failed = Vec::new();
        for (session, expected) in turns {
            if !self.lease_token_matches(session, *expected) {
                continue;
            }
            if busy
                && self
                    .lease_still_active(session, *expected)
                    .await
                    .unwrap_or(false)
            {
                tracing::warn!(%session, "Database busy, retrying lease renewal on the next heartbeat");
                continue;
            }
            if !busy && turns.len() > 1 {
                if let Err(error) = self.renew_expected(session.clone(), *expected).await {
                    failed.push((session.clone(), *expected, error));
                }
            } else {
                failed.push((session.clone(), *expected, eyre!("{error:#}")));
            }
        }
        failed
    }

    async fn lease_still_active(&self, session: &SessionId, expected: i64) -> Result<bool> {
        let session = session.clone();
        self.database
            .read(move |connection, _| {
                Ok(connection
                    .prepare_cached(
                        "SELECT lease_active AND lease_token = ?2 AND lease_expires_at > ?3
                         FROM sessions WHERE id = ?1",
                    )?
                    .query_row(params![session.as_str(), expected, now_nanos()?], |row| {
                        row.get(0)
                    })
                    .optional()?
                    .unwrap_or(false))
            })
            .await
    }

    pub async fn release_turn(&self, session_id: &SessionId) -> Result<bool> {
        self.release(session_id, None).await
    }

    pub async fn release_turn_with_timer(
        &self,
        session_id: &SessionId,
        turn_timer: String,
    ) -> Result<bool> {
        self.release(session_id, Some(turn_timer)).await
    }

    async fn release(&self, session_id: &SessionId, turn_timer: Option<String>) -> Result<bool> {
        let session = session_id.clone();
        if self.exclusive() {
            let Some(token) = self.database.leases().get(&session) else {
                return Ok(false);
            };
            let released = session.clone();
            return self
                .database
                .transaction_with_commit(
                    move |connection, _| {
                        let updated = connection
                            .prepare_cached(
                                "UPDATE sessions SET lease_active = 0, revision = revision + 1,
                                 turn_timer = COALESCE(?3, turn_timer)
                                 WHERE id = ?1 AND lease_active = 1 AND lease_token = ?2",
                            )?
                            .execute(params![session.as_str(), token, turn_timer])?;
                        Ok(updated == 1)
                    },
                    move |leases, _| {
                        if leases.get(&released) == Some(token) {
                            leases.remove(&released);
                        }
                    },
                )
                .await;
        }
        self.database
            .run(move |connection, leases| {
                let Some(expected) = leases.remove(&session) else {
                    return Ok(false);
                };
                write_transaction(connection, "release_turn", |transaction| {
                    let updated = transaction
                        .prepare_cached(
                            "UPDATE sessions SET lease_active = 0, revision = revision + 1,
                             turn_timer = COALESCE(?3, turn_timer)
                         WHERE id = ?1 AND lease_active = 1 AND lease_token = ?2",
                        )?
                        .execute(params![session.as_str(), expected, turn_timer])?;
                    Ok(updated == 1)
                })
            })
            .await
    }

    pub async fn save_turn_timer(
        &self,
        session_id: &SessionId,
        capture: impl FnOnce() -> Result<Option<String>> + Send,
    ) -> Result<()> {
        let Some(expected) = self.database.leases().get(session_id) else {
            return Ok(());
        };
        let Some(turn_timer) = capture()? else {
            return Ok(());
        };
        let session = session_id.clone();
        let save = move |transaction: &rusqlite::Transaction<'_>| {
            transaction
                .prepare_cached(
                    "UPDATE sessions SET turn_timer = ?3
                 WHERE id = ?1 AND lease_active = 1 AND lease_token = ?2",
                )?
                .execute(params![session.as_str(), expected, turn_timer])?;
            Ok(())
        };
        if self.exclusive() {
            self.database
                .transaction(move |transaction, _| save(transaction))
                .await
        } else {
            let session = session_id.clone();
            self.database
                .run(move |connection, leases| {
                    if leases.get(&session) == Some(expected) {
                        write_transaction(connection, "save_turn_timer", save)?;
                    }
                    Ok(())
                })
                .await
        }
    }

    pub fn owned_sessions(&self) -> Vec<SessionId> {
        self.database
            .leases()
            .snapshot()
            .into_iter()
            .map(|(session, _)| session)
            .collect()
    }

    pub fn owned_turns(&self) -> Vec<(SessionId, i64)> {
        self.database.leases().snapshot()
    }

    pub fn lease_token_matches(&self, session_id: &SessionId, expected: i64) -> bool {
        self.database.leases().get(session_id) == Some(expected)
    }
}

impl SqliteSessionStore {
    pub async fn expired_leases(&self) -> Result<Vec<SessionId>> {
        self.database
            .read(|connection, _| {
                let mut statement = connection.prepare(
                    "SELECT id FROM sessions WHERE lease_active = 1 AND lease_expires_at < ?1 ORDER BY id",
                )?;
                let rows = statement.query_map([now_nanos()?], |row| row.get::<_, String>(0))?;
                rows.map(|id| crate::database::parse_session_id(id?))
                    .collect()
            })
            .await
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForeignSessionActivity {
    pub awaiting_approval: bool,
    pub streaming: bool,
}

fn read_activity(
    connection: &Connection,
    session: &SessionId,
    tip: Option<&str>,
) -> Result<ForeignSessionActivity> {
    let awaiting_approval = crate::executions::list_unsettled(connection, session)?
        .iter()
        .any(|record| {
            record.phase == kraai_execution_types::ScriptExecutionPhase::AwaitingApproval
        });
    let streaming = match tip {
        Some(tip) => read_record::<MessageOutline>(connection, "message", tip)?
            .is_some_and(|message| matches!(message.status, MessageStatus::Streaming { .. })),
        None => false,
    };
    Ok(ForeignSessionActivity {
        awaiting_approval,
        streaming,
    })
}

impl SqliteSessionStore {
    pub async fn foreign_activity_of(
        &self,
        session: &SessionId,
    ) -> Result<Option<ForeignSessionActivity>> {
        let session = session.clone();
        self.database
            .read(move |connection, leases| {
                let running: Option<(i64, Option<String>)> = connection
                    .prepare_cached(
                        "SELECT lease_token, tip_id FROM sessions
                         WHERE id = ?1 AND lease_active = 1 AND lease_expires_at >= ?2",
                    )?
                    .query_row(params![session.as_str(), now_nanos()?], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .optional()?;
                running
                    .filter(|(token, _)| leases.get(&session) != Some(*token))
                    .map(|(_, tip)| read_activity(connection, &session, tip.as_deref()))
                    .transpose()
            })
            .await
    }

    pub async fn foreign_session_activity(
        &self,
    ) -> Result<std::collections::HashMap<SessionId, ForeignSessionActivity>> {
        self.database
            .read(|connection, leases| {
                let mut statement = connection.prepare_cached(
                    "SELECT id, lease_token, tip_id FROM sessions
                     WHERE lease_active = 1 AND lease_expires_at >= ?1",
                )?;
                let rows = statement
                    .query_map([now_nanos()?], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut activity = std::collections::HashMap::new();
                for (id, token, tip) in rows {
                    let session = crate::database::parse_session_id(id)?;
                    if leases.get(&session) == Some(token) {
                        continue;
                    }
                    let running = read_activity(connection, &session, tip.as_deref())?;
                    activity.insert(session, running);
                }
                Ok(activity)
            })
            .await
    }
}

#[cfg(test)]
mod tests;
