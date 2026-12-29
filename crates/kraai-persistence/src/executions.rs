use crate::database::{
    Database, assert_owner, list_records, parse_session_id, read_record, write_record,
};
use color_eyre::eyre::{Result, ensure, eyre};
use kraai_execution_types::{
    OutputByteCounts, SandboxCapabilities, SandboxHint, ScriptExecutionId, ScriptExecutionPhase,
    ScriptExecutionStatus, ScriptOutputStream, ScriptProfileSnapshot, ScriptRewrites,
};
use kraai_types::{MessageId, SessionId, ToolCallId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const UNSETTLED_FOR_SESSION: &str = "SELECT data FROM records
    WHERE kind = 'execution' AND session_id = ?1 AND json_valid(data)
    AND json_extract(data, '$.settled') IS NOT 1 ORDER BY id";
const INSERT_OUTPUT: &str =
    "INSERT INTO execution_output(execution_id, stream, bytes) VALUES (?1, ?2, ?3)";

#[derive(Debug, Clone)]
pub struct NewScriptExecution {
    pub id: ScriptExecutionId,
    pub session_id: SessionId,
    pub source_message_id: MessageId,
    pub call_id: ToolCallId,
    pub profile: ScriptProfileSnapshot,
    pub source: Vec<u8>,
    pub rewrites: ScriptRewrites,
    pub requested_capabilities: SandboxCapabilities,
    pub effective_capabilities: SandboxCapabilities,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptExecutionRecord {
    pub id: ScriptExecutionId,
    pub result_message_id: MessageId,
    pub images: std::collections::BTreeMap<u64, kraai_execution_types::ImageAttachment>,
    pub session_id: SessionId,
    pub source_message_id: MessageId,
    pub call_id: ToolCallId,
    pub profile: ScriptProfileSnapshot,
    #[serde(flatten)]
    pub rewrites: ScriptRewrites,
    pub requested_capabilities: SandboxCapabilities,
    pub effective_capabilities: SandboxCapabilities,
    pub timeout: Option<Duration>,
    pub phase: ScriptExecutionPhase,
    pub status: Option<ScriptExecutionStatus>,
    pub created_at_millis: u64,
    pub started_at_millis: Option<u64>,
    pub updated_at_millis: u64,
    pub exit_code: Option<i32>,
    pub sandbox_denied: bool,
    #[serde(default)]
    pub sandbox_hint: Option<SandboxHint>,
    pub error: Option<String>,
    #[serde(default)]
    pub output_bytes: OutputByteCounts,
    #[serde(default)]
    pub settled: bool,
}

impl ScriptExecutionRecord {
    pub fn outcome(&self) -> Result<kraai_execution_types::ScriptExecutionOutcome> {
        Ok(kraai_execution_types::ScriptExecutionOutcome {
            status: self
                .status
                .ok_or_else(|| eyre!("Execution {} has no terminal status", self.id))?,
            exit_code: self.exit_code,
        })
    }

    pub fn elapsed_millis(&self) -> Option<u64> {
        self.started_at_millis
            .map(|started| self.updated_at_millis.saturating_sub(started))
    }
}

#[derive(Debug, Clone)]
pub struct ScriptExecutionCompletion {
    pub status: ScriptExecutionStatus,
    pub exit_code: Option<i32>,
    pub sandbox_denied: bool,
    pub sandbox_hint: Option<SandboxHint>,
    pub error: Option<String>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub output_bytes: OutputByteCounts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedScriptOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[async_trait::async_trait]
pub trait ScriptExecutionStore: Send + Sync {
    async fn create(&self, execution: NewScriptExecution) -> Result<ScriptExecutionRecord> {
        self.create_with_message(execution, None).await
    }

    async fn create_with_message(
        &self,
        execution: NewScriptExecution,
        message: Option<&kraai_types::Message>,
    ) -> Result<ScriptExecutionRecord>;

    async fn get(&self, id: &ScriptExecutionId) -> Result<Option<ScriptExecutionRecord>>;

    async fn list_for_session(&self, session_id: &SessionId) -> Result<Vec<ScriptExecutionRecord>>;

    async fn list_unsettled_for_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<ScriptExecutionRecord>>;

    async fn list_all(&self) -> Result<Vec<ScriptExecutionRecord>>;

    async fn read_source(&self, id: &ScriptExecutionId) -> Result<Vec<u8>>;

    async fn read_output(&self, id: &ScriptExecutionId) -> Result<PersistedScriptOutput>;

    async fn append_image(
        &self,
        id: &ScriptExecutionId,
        sequence: u64,
        image: kraai_execution_types::ImageAttachment,
    ) -> Result<()>;

    async fn mark_awaiting_approval(&self, id: &ScriptExecutionId)
    -> Result<ScriptExecutionRecord>;

    async fn mark_running(&self, id: &ScriptExecutionId) -> Result<ScriptExecutionRecord>;

    async fn append_output(
        &self,
        id: &ScriptExecutionId,
        chunks: Vec<(ScriptOutputStream, Vec<u8>)>,
    ) -> Result<()>;

    async fn finish(
        &self,
        id: &ScriptExecutionId,
        completion: ScriptExecutionCompletion,
    ) -> Result<ScriptExecutionRecord>;

    async fn mark_settled(&self, id: &ScriptExecutionId) -> Result<()>;
}

pub struct SqliteScriptExecutionStore {
    database: Database,
}
impl SqliteScriptExecutionStore {
    pub fn new(data_dir: &Path) -> Self {
        Self::with_database(Database::new(data_dir))
    }
    pub(crate) fn with_database(database: Database) -> Self {
        Self { database }
    }

    async fn update(
        &self,
        id: &ScriptExecutionId,
        update: impl FnOnce(&Connection, &mut ScriptExecutionRecord) -> Result<()> + Send + 'static,
    ) -> Result<ScriptExecutionRecord> {
        let id = id.to_string();
        self.database
            .transaction(move |transaction, leases| {
                let mut record =
                    read_record::<ScriptExecutionRecord>(transaction, "execution", &id)?
                        .ok_or_else(|| eyre!("Execution not found: {id}"))?;
                assert_owner(transaction, leases, &record.session_id)?;
                record.updated_at_millis = now_millis();
                update(transaction, &mut record)?;
                write_record(
                    transaction,
                    "execution",
                    &id,
                    Some(&record.session_id),
                    &record,
                )?;
                Ok(record)
            })
            .await
    }

    async fn transition(
        &self,
        id: &ScriptExecutionId,
        expected: Vec<ScriptExecutionPhase>,
        target: ScriptExecutionPhase,
    ) -> Result<ScriptExecutionRecord> {
        self.update(id, move |_, record| {
            require_phase(record, &expected)?;
            record.phase = target;
            if target == ScriptExecutionPhase::Running {
                record.started_at_millis = Some(record.updated_at_millis);
            }
            Ok(())
        })
        .await
    }
}

pub(crate) fn list_unsettled(
    connection: &Connection,
    session: &SessionId,
) -> Result<Vec<ScriptExecutionRecord>> {
    let mut statement = connection.prepare_cached(UNSETTLED_FOR_SESSION)?;
    let rows = statement.query_map([session.as_str()], |row| row.get::<_, String>(0))?;
    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}

fn coalesce_output(
    chunks: Vec<(ScriptOutputStream, Vec<u8>)>,
) -> Vec<(ScriptOutputStream, Vec<u8>)> {
    let mut coalesced: Vec<(ScriptOutputStream, Vec<u8>)> = Vec::with_capacity(chunks.len());
    for (stream, bytes) in chunks {
        if bytes.is_empty() {
            continue;
        }
        match coalesced.last_mut() {
            Some((last, joined)) if *last == stream => joined.extend_from_slice(&bytes),
            _ => coalesced.push((stream, bytes)),
        }
    }
    coalesced
}

#[async_trait::async_trait]
impl ScriptExecutionStore for SqliteScriptExecutionStore {
    async fn create_with_message(
        &self,
        execution: NewScriptExecution,
        message: Option<&kraai_types::Message>,
    ) -> Result<ScriptExecutionRecord> {
        let completed = if let Some(message) = message {
            ensure!(
                message.id == execution.source_message_id
                    && message.status == kraai_types::MessageStatus::Complete
                    && message.content.assistant_items().is_some_and(|items| items.iter().any(|item|
                        matches!(item, kraai_types::AssistantItem::ScriptCall(call) if call.call_id == execution.call_id))),
                "Execution does not match the completed assistant message"
            );
            Some(serde_json::to_string(message)?)
        } else {
            None
        };
        ScriptExecutionId::try_new(execution.id.as_str()).map_err(|error| eyre!(error))?;
        self.database
            .transaction(move |transaction, leases| {
                assert_owner(transaction, leases, &execution.session_id)?;
                ensure!(
                    read_record::<ScriptExecutionRecord>(
                        transaction,
                        "execution",
                        execution.id.as_str()
                    )?
                    .is_none(),
                    "Script execution already exists"
                );
                if let Some(json) = completed {
                    let source = execution.source_message_id.as_str();
                    let current: bool = transaction.prepare_cached(
                        "SELECT EXISTS (SELECT 1 FROM sessions JOIN records ON records.id = sessions.tip_id
                            WHERE sessions.id = ?1 AND sessions.tip_id = ?2 AND records.kind = 'message'
                            AND json_type(records.data, '$.status.Streaming') = 'object')"
                    )?.query_row(params![execution.session_id.as_str(), source], |row| row.get(0))?;
                    ensure!(current, "Script source is not the active streaming tip");
                    crate::message_references::write_message_json(
                        transaction, leases, "message", source, Some(&execution.session_id), Ok(json),
                    )?;
                }
                let timestamp = now_millis();
                let record = ScriptExecutionRecord {
                    id: execution.id,
                    result_message_id: MessageId::new(crate::next_id()),
                    images: Default::default(),
                    session_id: execution.session_id,
                    source_message_id: execution.source_message_id,
                    call_id: execution.call_id,
                    profile: execution.profile,
                    rewrites: execution.rewrites,
                    requested_capabilities: execution.requested_capabilities,
                    effective_capabilities: execution.effective_capabilities,
                    timeout: execution.timeout,
                    phase: ScriptExecutionPhase::Prepared,
                    status: None,
                    created_at_millis: timestamp,
                    started_at_millis: None,
                    updated_at_millis: timestamp,
                    exit_code: None,
                    sandbox_denied: false,
                    sandbox_hint: None,
                    error: None,
                    output_bytes: OutputByteCounts::default(),
                    settled: false,
                };
                transaction
                    .prepare_cached(
                        "INSERT INTO execution_sources(execution_id, source) VALUES (?1, ?2)",
                    )?
                    .execute(params![record.id.as_str(), execution.source])?;
                write_record(
                    transaction,
                    "execution",
                    record.id.as_str(),
                    Some(&record.session_id),
                    &record,
                )?;
                Ok(record)
            })
            .await
    }
    async fn get(&self, id: &ScriptExecutionId) -> Result<Option<ScriptExecutionRecord>> {
        let id = id.to_string();
        self.database
            .read(move |connection, _| read_record(connection, "execution", &id))
            .await
    }
    async fn list_for_session(&self, session_id: &SessionId) -> Result<Vec<ScriptExecutionRecord>> {
        let session = session_id.clone();
        self.database
            .read(move |connection, _| list_records(connection, "execution", Some(&session)))
            .await
    }
    async fn list_unsettled_for_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<ScriptExecutionRecord>> {
        let session = session_id.clone();
        self.database
            .read(move |connection, _| list_unsettled(connection, &session))
            .await
    }
    async fn list_all(&self) -> Result<Vec<ScriptExecutionRecord>> {
        self.database
            .read(|connection, _| list_records(connection, "execution", None))
            .await
    }
    async fn read_source(&self, id: &ScriptExecutionId) -> Result<Vec<u8>> {
        let id = id.to_string();
        self.database
            .read(move |connection, _| {
                Ok(connection
                    .prepare_cached("SELECT source FROM execution_sources WHERE execution_id = ?1")?
                    .query_row([id], |row| row.get(0))?)
            })
            .await
    }
    async fn read_output(&self, id: &ScriptExecutionId) -> Result<PersistedScriptOutput> {
        let id = id.to_string();
        self.database.read(move |connection, _| {
            ensure!(read_record::<ScriptExecutionRecord>(connection, "execution", &id)?.is_some(), "Execution not found: {id}");
            let mut output = PersistedScriptOutput { stdout: Vec::new(), stderr: Vec::new() };
            let mut statement = connection.prepare_cached("SELECT stream, bytes FROM execution_output WHERE execution_id = ?1 ORDER BY sequence")?;
            for row in statement.query_map([id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)))? {
                let (stream, bytes) = row?;
                match stream.as_str() {
                    "stdout" => output.stdout.extend(bytes),
                    "stderr" => output.stderr.extend(bytes),
                    _ => return Err(eyre!("Invalid stored output stream")),
                }
            }
            Ok(output)
        }).await
    }
    async fn append_image(
        &self,
        id: &ScriptExecutionId,
        sequence: u64,
        image: kraai_execution_types::ImageAttachment,
    ) -> Result<()> {
        image.validate().map_err(|error| eyre!(error))?;
        ensure!(sequence > 0, "Image attachment sequence must be positive");
        self.update(id, move |_, record| {
            if let Some(existing) = record.images.get(&sequence) {
                ensure!(
                    existing == &image,
                    "Image attachment sequence reused with different content"
                );
                return Ok(());
            }
            require_phase(record, &[ScriptExecutionPhase::Running])?;
            ensure!(
                record.images.len() < kraai_execution_types::image::MAX_IMAGE_ATTACHMENTS,
                "Too many image attachments in one script execution"
            );
            let total = record
                .images
                .values()
                .map(|image| image.byte_length)
                .try_fold(image.byte_length, u64::checked_add);
            ensure!(
                total.is_some_and(
                    |total| total <= kraai_execution_types::image::MAX_REQUEST_IMAGE_BYTES
                ),
                "Image attachments exceed the execution byte limit"
            );
            record.images.insert(sequence, image);
            Ok(())
        })
        .await
        .map(|_| ())
    }
    async fn mark_awaiting_approval(
        &self,
        id: &ScriptExecutionId,
    ) -> Result<ScriptExecutionRecord> {
        self.transition(
            id,
            vec![ScriptExecutionPhase::Prepared],
            ScriptExecutionPhase::AwaitingApproval,
        )
        .await
    }
    async fn mark_running(&self, id: &ScriptExecutionId) -> Result<ScriptExecutionRecord> {
        self.transition(
            id,
            vec![
                ScriptExecutionPhase::Prepared,
                ScriptExecutionPhase::AwaitingApproval,
            ],
            ScriptExecutionPhase::Running,
        )
        .await
    }
    async fn append_output(
        &self,
        id: &ScriptExecutionId,
        chunks: Vec<(ScriptOutputStream, Vec<u8>)>,
    ) -> Result<()> {
        let chunks = coalesce_output(chunks);
        if chunks.is_empty() {
            return Ok(());
        }
        let id = id.to_string();
        self.database
            .transaction(move |transaction, leases| {
                let (session, phase) = transaction
                    .prepare_cached(
                        "SELECT session_id, json_extract(data, '$.phase') FROM records
                         WHERE kind = 'execution' AND id = ?1",
                    )?
                    .query_row([&id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .optional()?
                    .ok_or_else(|| eyre!("Execution not found: {id}"))?;
                assert_owner(transaction, leases, &parse_session_id(session)?)?;
                let phase: ScriptExecutionPhase =
                    serde_json::from_value(serde_json::Value::String(phase))?;
                ensure!(
                    phase == ScriptExecutionPhase::Running,
                    "Execution {id} has status {phase:?}; expected one of {:?}",
                    [ScriptExecutionPhase::Running]
                );
                let mut insert = transaction.prepare_cached(INSERT_OUTPUT)?;
                for (stream, bytes) in chunks {
                    let stream = match stream {
                        ScriptOutputStream::Stdout => "stdout",
                        ScriptOutputStream::Stderr => "stderr",
                    };
                    insert.execute(params![id, stream, bytes])?;
                }
                Ok(())
            })
            .await
    }
    async fn finish(
        &self,
        id: &ScriptExecutionId,
        completion: ScriptExecutionCompletion,
    ) -> Result<ScriptExecutionRecord> {
        self.update(id, move |connection, record| {
            require_completion_transition(record.phase, completion.status, &record.id)?;
            connection
                .prepare_cached("DELETE FROM execution_output WHERE execution_id = ?1")?
                .execute([record.id.as_str()])?;
            for (stream, bytes) in [("stdout", completion.stdout), ("stderr", completion.stderr)] {
                if !bytes.is_empty() {
                    connection.prepare_cached(INSERT_OUTPUT)?.execute(params![
                        record.id.as_str(),
                        stream,
                        bytes
                    ])?;
                }
            }
            record.phase = ScriptExecutionPhase::Finished;
            record.status = Some(completion.status);
            record.exit_code = completion.exit_code;
            record.sandbox_denied = completion.sandbox_denied;
            record.sandbox_hint = completion.sandbox_hint;
            record.error = completion.error;
            record.output_bytes = completion.output_bytes;
            Ok(())
        })
        .await
    }
    async fn mark_settled(&self, id: &ScriptExecutionId) -> Result<()> {
        let id = id.to_string();
        self.database
            .transaction(move |transaction, leases| {
                let mut record =
                    read_record::<ScriptExecutionRecord>(transaction, "execution", &id)?
                        .ok_or_else(|| eyre!("Execution not found: {id}"))?;
                assert_owner(transaction, leases, &record.session_id)?;
                if record.settled {
                    return Ok(());
                }
                record.settled = true;
                write_record(
                    transaction,
                    "execution",
                    &id,
                    Some(&record.session_id),
                    &record,
                )
            })
            .await
    }
}
fn require_phase(record: &ScriptExecutionRecord, expected: &[ScriptExecutionPhase]) -> Result<()> {
    if expected.contains(&record.phase) {
        return Ok(());
    }
    Err(eyre!(
        "Execution {} has status {:?}; expected one of {expected:?}",
        record.id,
        record.phase
    ))
}

fn require_completion_transition(
    current: ScriptExecutionPhase,
    target: ScriptExecutionStatus,
    id: &ScriptExecutionId,
) -> Result<()> {
    let valid = match target {
        ScriptExecutionStatus::Denied | ScriptExecutionStatus::InvalidScript => matches!(
            current,
            ScriptExecutionPhase::Prepared | ScriptExecutionPhase::AwaitingApproval
        ),
        ScriptExecutionStatus::FailedToStart
        | ScriptExecutionStatus::HostUnavailable
        | ScriptExecutionStatus::SandboxUnavailable
        | ScriptExecutionStatus::RuntimeError => {
            matches!(
                current,
                ScriptExecutionPhase::Prepared
                    | ScriptExecutionPhase::AwaitingApproval
                    | ScriptExecutionPhase::Running
            )
        }
        ScriptExecutionStatus::Cancelled => matches!(
            current,
            ScriptExecutionPhase::AwaitingApproval | ScriptExecutionPhase::Running
        ),
        ScriptExecutionStatus::Completed
        | ScriptExecutionStatus::TimedOut
        | ScriptExecutionStatus::Interrupted => current == ScriptExecutionPhase::Running,
    };
    if valid {
        Ok(())
    } else {
        Err(eyre!(
            "Invalid script execution transition for {id}: {current:?} -> {target:?}"
        ))
    }
}

fn now_millis() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
