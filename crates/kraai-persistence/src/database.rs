use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use color_eyre::eyre::{Context, Result, ensure, eyre};
use kraai_io::lock::FileLock;
use kraai_types::SessionId;
use rand::RngExt;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, config::DbConfig,
    params, types::ValueRef,
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::Semaphore;

mod writer;

pub(crate) const SCHEMA_VERSION: i64 = 12;
const RECORDS_OF_SESSION: &str = "SELECT data FROM records INDEXED BY records_session
    WHERE kind = ?1 AND session_id = ?2 ORDER BY id";
const READER_CONNECTIONS: usize = 4;
const BUSY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(crate) struct LeaseTokens {
    pub(crate) exclusive: bool,
    held: Mutex<BTreeMap<SessionId, i64>>,
}

impl LeaseTokens {
    fn tokens(&self) -> std::sync::MutexGuard<'_, BTreeMap<SessionId, i64>> {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn get(&self, session: &SessionId) -> Option<i64> {
        self.tokens().get(session).copied()
    }

    pub(crate) fn insert(&self, session: SessionId, token: i64) {
        self.tokens().insert(session, token);
    }

    pub(crate) fn remove(&self, session: &SessionId) -> Option<i64> {
        self.tokens().remove(session)
    }

    pub(crate) fn snapshot(&self) -> Vec<(SessionId, i64)> {
        self.tokens()
            .iter()
            .map(|(session, token)| (session.clone(), *token))
            .collect()
    }
}

struct Writer {
    connection: Connection,
    _lock: FileLock,
}

#[derive(Clone)]
pub struct Database {
    path: PathBuf,
    writer: Arc<Mutex<Option<Writer>>>,
    queue: Arc<writer::Queue>,
    initialized: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    readers: Arc<Mutex<Vec<Connection>>>,
    reader_permits: Arc<Semaphore>,
    leases: Arc<LeaseTokens>,
}

impl Database {
    pub(crate) fn new(directory: &Path) -> Self {
        Self::with_access(directory, false)
    }

    pub(crate) fn with_access(directory: &Path, exclusive: bool) -> Self {
        let path = directory.join("kraai.sqlite3");
        Self {
            queue: writer::Queue::shared(&path),
            path,
            writer: Arc::default(),
            initialized: Arc::default(),
            closed: Arc::default(),
            readers: Arc::default(),
            reader_permits: Arc::new(Semaphore::new(READER_CONNECTIONS)),
            leases: Arc::new(LeaseTokens {
                exclusive,
                ..Default::default()
            }),
        }
    }

    pub(crate) fn leases(&self) -> &LeaseTokens {
        &self.leases
    }

    fn open_writer(&self) -> Result<Writer> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| eyre!("Database has no parent"))?;
        kraai_io::fs::create_dir_all(parent)?;
        let lock = kraai_io::lock::open_private_lock_file(&parent.join("kraai.lock"))?;
        let lock = if self.leases.exclusive {
            FileLock::try_acquire(lock)
        } else {
            FileLock::try_acquire_shared(lock)
        }.wrap_err("Kraai storage is already in use. Connect to the shared runtime or close other instances")?;
        let mut connection = self.connect()?;
        ensure!(
            !connection.is_readonly("main")?,
            "Database {} is read-only",
            self.path.display()
        );
        connection.set_prepared_statement_cache_capacity(64);
        enable_wal(&connection)?;
        connection.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        if ensure_schema_not_newer(&connection)? != SCHEMA_VERSION {
            self.update_schema(&mut connection)?;
        }
        if self.leases.exclusive {
            connection.execute(
                "UPDATE model_lists SET claimed_until = 0 WHERE claimed_until != 0",
                [],
            )?;
        }
        Ok(Writer {
            connection,
            _lock: lock,
        })
    }

    fn update_schema(&self, connection: &mut Connection) -> Result<()> {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = ensure_schema_not_newer(&transaction)?;
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        ensure!(
            matches!(version, 0 | 3..=SCHEMA_VERSION),
            "Database {} has schema version {version}, but this build needs version \
             {SCHEMA_VERSION}. Delete the database to recreate it",
            self.path.display()
        );
        transaction.execute_batch(include_str!("schema.sql"))?;
        if version > 0 {
            let active: bool = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM sessions WHERE lease_active AND lease_expires_at >= ?1)",
                [now_nanos()?],
                |row| row.get(0),
            )?;
            ensure!(
                !active,
                "An older Kraai runtime still owns active turns. Close it before updating storage"
            );
        }
        if version == 3 || version == 4 {
            crate::context::migrate_to_v5(&transaction, version == 3)?;
        }
        if matches!(version, 3..=5) {
            crate::context::migrate_to_v6(&transaction)?;
        }
        if matches!(version, 3..=6) {
            crate::provider_types::migrate_to_v7(&transaction)?;
        }
        if matches!(version, 3..=9) {
            transaction.execute(
                "INSERT OR IGNORE INTO stream_prefixes(message_id, through)
                 SELECT message_id, MAX(sequence) FROM stream_deltas GROUP BY message_id",
                [],
            )?;
        }
        if matches!(version, 3..=11) {
            crate::compaction::migrate_to_v12(&transaction)?;
        }
        transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        transaction.commit()?;
        Ok(())
    }

    fn open_reader(&self) -> Result<Connection> {
        let connection = self.connect()?;
        connection.execute_batch("PRAGMA query_only = ON")?;
        Ok(connection)
    }

    fn connect(&self) -> Result<Connection> {
        let mut connection = Connection::open(&self.path)
            .with_context(|| format!("Failed to open database {}", self.path.display()))?;
        let mut started = Instant::now();
        connection.busy_handler(Some(move |attempt| {
            if attempt == 0 {
                started = Instant::now();
            }
            let Some(remaining) = BUSY_TIMEOUT.checked_sub(started.elapsed()) else {
                return false;
            };
            let window = match attempt {
                0 => 50..=250,
                1 => 100..=500,
                2 => 200..=1_000,
                3 => 400..=2_000,
                _ => 500..=5_000,
            };
            let delay = Duration::from_micros(rand::rng().random_range(window));
            std::thread::sleep(delay.min(remaining));
            true
        }))?;
        // Otherwise SQLite parses a cached statement again whenever a parameter that its query
        // planner compared with a literal is bound.
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
        Ok(connection)
    }

    fn with_writer<T>(
        &self,
        operation: impl FnOnce(&mut Connection, &LeaseTokens) -> Result<T>,
    ) -> Result<T> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|_poisoned| eyre!("Database mutex poisoned"))?;
        ensure!(!self.closed.load(Ordering::Acquire), "Database is closed");
        if writer.is_none() {
            *writer = Some(self.open_writer()?);
            self.initialized.store(true, Ordering::Release);
        }
        let result = operation(
            &mut writer
                .as_mut()
                .ok_or_else(|| eyre!("Database was not initialized"))?
                .connection,
            &self.leases,
        );
        drop(writer);
        result
    }

    pub(crate) async fn read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Connection, &LeaseTokens) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self
            .reader_permits
            .clone()
            .acquire_owned()
            .await
            .context("Database reader pool closed")?;
        let database = self.clone();
        tokio::task::spawn_blocking(move || {
            ensure!(
                !database.closed.load(Ordering::Acquire),
                "Database is closed"
            );
            if !database.initialized.load(Ordering::Acquire) {
                database.with_writer(|_, _| Ok(()))?;
            }
            let idle = database
                .readers
                .lock()
                .map_err(|_poisoned| eyre!("Database reader pool poisoned"))?
                .pop();
            let mut connection = match idle {
                Some(connection) => connection,
                None => database.open_reader()?,
            };
            let result = connection
                .transaction()
                .map_err(Into::into)
                .and_then(|transaction| {
                    ensure_schema_not_newer(&transaction)?;
                    operation(&transaction, &database.leases)
                });
            if connection.is_autocommit() {
                database
                    .readers
                    .lock()
                    .map_err(|_poisoned| eyre!("Database reader pool poisoned"))?
                    .push(connection);
            }
            drop(permit);
            result
        })
        .await
        .context("Database task failed")?
    }

    pub async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::Release);
        let readers = u32::try_from(READER_CONNECTIONS)?;
        drop(
            self.reader_permits
                .acquire_many(readers)
                .await
                .context("Database reader pool closed")?,
        );
        let database = self.clone();
        tokio::task::spawn_blocking(move || {
            database
                .readers
                .lock()
                .map_err(|_poisoned| eyre!("Database reader pool poisoned"))?
                .clear();
            database
                .writer
                .lock()
                .map_err(|_poisoned| eyre!("Database mutex poisoned"))?
                .take();
            Ok(())
        })
        .await
        .context("Database task failed")?
    }
}

/// SQLite ignores the busy timeout here when another client is creating the same database, because
/// the switch turns a read lock into a write lock.
fn enable_wal(connection: &Connection) -> Result<()> {
    let started = Instant::now();
    loop {
        match connection.execute_batch("PRAGMA journal_mode = WAL") {
            Err(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && started.elapsed() < BUSY_TIMEOUT =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return Ok(result?),
        }
    }
}

pub(crate) fn write_transaction<T>(
    connection: &mut Connection,
    operation: &'static str,
    write: impl FnOnce(&Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let started = tracing::enabled!(target: "kraai_persistence::writes", tracing::Level::TRACE)
        .then(Instant::now);
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let acquired = started.map(|_| Instant::now());
    ensure_schema_not_newer(&transaction)?;
    let result = write(&transaction)?;
    transaction.commit()?;
    if let (Some(started), Some(acquired)) = (started, acquired) {
        tracing::trace!(
            target: "kraai_persistence::writes",
            "{}\t{}\t{operation}",
            acquired.duration_since(started).as_micros(),
            acquired.elapsed().as_micros(),
        );
    }
    Ok(result)
}

fn ensure_schema_not_newer(connection: &Connection) -> Result<i64> {
    let version: i64 = connection
        .prepare_cached("PRAGMA user_version")?
        .query_row([], |row| row.get(0))?;
    ensure!(
        version <= SCHEMA_VERSION,
        "A newer kraai updated the database. Restart with the newer kraai to continue"
    );
    Ok(version)
}

pub(crate) fn now_nanos() -> Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
    )?)
}

pub(crate) fn assert_owner(
    connection: &Connection,
    leases: &LeaseTokens,
    session: &SessionId,
) -> Result<()> {
    if leases.exclusive {
        return Ok(());
    }
    let ownership: Option<(bool, i64)> = connection
        .prepare_cached("SELECT lease_active, lease_token FROM sessions WHERE id = ?1")?
        .query_row([session.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    if let Some((active, token)) = ownership {
        if let Some(expected) = leases.get(session) {
            ensure!(
                active && expected == token,
                kraai_execution_types::DomainError::conflict(format!(
                    "Ownership of session {session} was lost"
                ))
            );
        } else {
            ensure!(
                !active,
                kraai_execution_types::DomainError::conflict(format!(
                    "Session {session} is owned by another runtime"
                ))
            );
        }
    } else {
        ensure!(
            leases.get(session).is_none(),
            "Owned session {session} was deleted"
        );
    }
    Ok(())
}

pub(crate) fn bump_revision(connection: &Connection, session: &SessionId) -> Result<()> {
    connection
        .prepare_cached("UPDATE sessions SET revision = revision + 1 WHERE id = ?1")?
        .execute([session.as_str()])?;
    Ok(())
}

pub(crate) fn read_record<T: DeserializeOwned>(
    connection: &Connection,
    kind: &str,
    id: &str,
) -> Result<Option<T>> {
    read_record_with(connection, kind, id, |json| Ok(serde_json::from_str(json)?))
}

pub(crate) fn read_record_with<T>(
    connection: &Connection,
    kind: &str,
    id: &str,
    decode: impl FnOnce(&str) -> Result<T>,
) -> Result<Option<T>> {
    let mut statement =
        connection.prepare_cached("SELECT data FROM records WHERE kind = ?1 AND id = ?2")?;
    let mut rows = statement.query(params![kind, id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let value = row.get_ref(0)?;
    let ValueRef::Text(json) = value else {
        return Err(rusqlite::Error::InvalidColumnType(0, "data".into(), value.data_type()).into());
    };
    let json = std::str::from_utf8(json).map_err(|error| rusqlite::Error::Utf8Error(0, error))?;
    decode(json).map(Some)
}

pub(crate) fn parse_session_id(value: String) -> Result<SessionId> {
    SessionId::try_new(value).map_err(|error| eyre!("Invalid stored session id: {error}"))
}

pub(crate) fn record_session(
    connection: &Connection,
    kind: &str,
    id: &str,
) -> Result<Option<SessionId>> {
    connection
        .prepare_cached("SELECT session_id FROM records WHERE kind = ?1 AND id = ?2")?
        .query_row(params![kind, id], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .flatten()
        .map(parse_session_id)
        .transpose()
}

pub(crate) fn write_record(
    connection: &Connection,
    kind: &str,
    id: &str,
    session: Option<&SessionId>,
    value: &impl Serialize,
) -> Result<()> {
    write_record_json(
        connection,
        kind,
        id,
        session,
        &serde_json::to_string(value)?,
    )
}

pub(crate) fn write_record_json(
    connection: &Connection,
    kind: &str,
    id: &str,
    session: Option<&SessionId>,
    json: &str,
) -> Result<()> {
    connection
        .prepare_cached(
            "INSERT INTO records(kind, id, session_id, data) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(kind, id) DO UPDATE SET data = excluded.data,
             session_id = COALESCE(records.session_id, excluded.session_id)",
        )?
        .execute(params![kind, id, session.map(SessionId::as_str), json])?;
    if let Some(session) = session {
        bump_revision(connection, session)?;
    }
    Ok(())
}

pub(crate) fn list_records<T: DeserializeOwned>(
    connection: &Connection,
    kind: &str,
    session: Option<&SessionId>,
) -> Result<Vec<T>> {
    let mut statement;
    let mut rows = match session {
        Some(session) => {
            statement = connection.prepare_cached(RECORDS_OF_SESSION)?;
            statement.query([kind, session.as_str()])?
        }
        None => {
            statement = connection
                .prepare_cached("SELECT data FROM records WHERE kind = ?1 ORDER BY id")?;
            statement.query([kind])?
        }
    };
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        records.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
    }
    Ok(records)
}

#[cfg(test)]
mod tests;
