use crate::database::{
    Database, assert_owner, read_record, read_record_with, write_record, write_transaction,
};
use color_eyre::eyre::{Result, ensure, eyre};
use kraai_execution_types::{CommandInvocationId, DomainError, ScriptExecutionId};
use kraai_types::{
    ContextStateEvent, ContextStateEventSource, ContextStateMutation, MessageId, ModelId,
    OpenFileScope, ProviderId, SessionId,
};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use ulid::Ulid;

mod drops;
mod layout;
mod migration;
mod texts;
pub use drops::{DroppedLines, DroppedRead};
pub use layout::{
    CacheObservation, MeasuredReply, ModelLayout, ModelLayouts, ReplyUsage, RequestLayout,
    SessionLayouts,
};
pub(crate) use migration::{migrate_to_v5, migrate_to_v6};

const DOCUMENT: &str = "context";

#[derive(Debug, Default)]
pub struct ContextStateDocument {
    /// Advances with every change to the open files, events or entries, and never goes back,
    /// even when the context is deleted. Recording a request layout leaves it unchanged.
    pub generation: u64,
    pub opened: Vec<OpenedFile>,
    pub events: Vec<ContextStateEvent>,
    /// Entries with the same anchor render in this order.
    pub entries: Vec<ContextEntry>,
    pub sequence: u64,
    pub layouts: SessionLayouts,
    pub dropped: Vec<DroppedRead>,
}

impl ContextStateDocument {
    pub fn open_files(&self) -> Vec<OpenedFile> {
        open_files(&self.opened, &self.events)
    }
}

/// What the `context` record holds. Entry texts live in `context_texts`, written once when the
/// entry is created, so moving or retiring an entry rewrites only this small record.
#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredDocument {
    generation: u64,
    opened: Vec<OpenedFile>,
    events: Vec<ContextStateEvent>,
    entries: Vec<StoredEntry>,
    sequence: u64,
    next_entry: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredEntry {
    id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor: Option<MessageId>,
    source: ContextSource,
    state: ContextEntryState,
    changes: u32,
    changed_at: u64,
    added: bool,
}

impl StoredEntry {
    fn new(id: u64, entry: &ContextEntry) -> Self {
        Self {
            id,
            anchor: entry.anchor.clone(),
            source: entry.source.clone(),
            state: entry.state,
            changes: entry.changes,
            changed_at: entry.changed_at,
            added: entry.added,
        }
    }

    fn with_text(self, text: String) -> ContextEntry {
        ContextEntry {
            id: Some(self.id),
            anchor: self.anchor,
            source: self.source,
            state: self.state,
            text,
            changes: self.changes,
            changed_at: self.changed_at,
            added: self.added,
        }
    }
}

fn prepare_record<'a, T, F>(
    connection: &Connection,
    kind: &'static str,
    session: &'a SessionId,
    decode: F,
) -> impl FnOnce(&Connection) -> Result<Option<T>> + use<'a, T, F>
where
    F: Fn(&str) -> serde_json::Result<T>,
{
    let prepared = read_record_with(connection, kind, session.as_str(), |json| {
        Ok((Box::<str>::from(json), decode(json)))
    });
    move |transaction| {
        read_record_with(transaction, kind, session.as_str(), |json| {
            if let Ok(Some((original, value))) = prepared
                && original.as_ref() == json
            {
                return Ok(value?);
            }
            Ok(decode(json)?)
        })
    }
}

fn ensure_migrated<T>(
    connection: &Connection,
    session: &SessionId,
    document: Option<T>,
) -> Result<Option<T>> {
    if document.is_none() {
        migration::ensure_migrated(connection, session)?;
    }
    Ok(document)
}

fn read_existing(connection: &Connection, session: &SessionId) -> Result<Option<StoredDocument>> {
    let document = read_record(connection, DOCUMENT, session.as_str())?;
    ensure_migrated(connection, session, document)
}

fn read_stored(connection: &Connection, session: &SessionId) -> Result<StoredDocument> {
    Ok(read_existing(connection, session)?.unwrap_or_default())
}

/// Returns the generation the write advanced the document to.
fn write_stored(
    connection: &Connection,
    session: &SessionId,
    document: &mut StoredDocument,
) -> Result<u64> {
    document.generation = document.generation.saturating_add(1);
    write_record(
        connection,
        DOCUMENT,
        session.as_str(),
        Some(session),
        document,
    )?;
    Ok(document.generation)
}

fn read_document(connection: &Connection, session: &SessionId) -> Result<ContextStateDocument> {
    let stored = read_stored(connection, session)?;
    let mut texts = if stored.entries.is_empty() {
        Default::default()
    } else {
        texts::read(connection, session)?
    };
    let entries = stored
        .entries
        .into_iter()
        .map(|entry| {
            let text = texts
                .remove(&entry.id)
                .ok_or_else(|| eyre!("Context entry {} of {session} has no text", entry.id))?;
            Ok(entry.with_text(text))
        })
        .collect::<Result<_>>()?;
    Ok(ContextStateDocument {
        generation: stored.generation,
        opened: stored.opened,
        events: stored.events,
        entries,
        sequence: stored.sequence,
        layouts: layout::read_layouts(connection, session)?,
        dropped: drops::read(connection, session)?,
    })
}

/// Stores the text of each entry without an id under a new one and deletes the texts of
/// entries that are no longer listed. An entry with an id must still be stored; its text is
/// not written again.
fn replace_entries(
    connection: &Connection,
    session: &SessionId,
    document: &mut StoredDocument,
    mut entries: Vec<ContextEntry>,
) -> Result<Vec<ContextEntry>> {
    let mut discarded: HashSet<_> = document.entries.iter().map(|entry| entry.id).collect();
    let mut stored = Vec::with_capacity(entries.len());
    for entry in &mut entries {
        let id = match entry.id {
            Some(id) => {
                ensure!(
                    discarded.remove(&id),
                    DomainError::conflict(format!(
                        "File context of {session} changed while it was being updated"
                    ))
                );
                id
            }
            None => {
                let id = document.next_entry;
                document.next_entry = id.saturating_add(1);
                texts::insert(connection, session, id, &entry.text)?;
                entry.id = Some(id);
                id
            }
        };
        stored.push(StoredEntry::new(id, entry));
    }
    texts::delete(connection, session, discarded)?;
    document.entries = stored;
    Ok(entries)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenedFile {
    pub path: PathBuf,
    pub scope: OpenFileScope,
    pub opened_event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    /// The digest of the contents the model last saw, in a snapshot or through its own edits
    /// since one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
}

fn open_files(opened: &[OpenedFile], events: &[ContextStateEvent]) -> Vec<OpenedFile> {
    let mut opened = opened.to_vec();
    for event in events {
        apply(&mut opened, event);
    }
    opened
}

impl StoredDocument {
    fn push_event(&mut self, event: ContextStateEvent) {
        self.events.push(event);
    }

    /// Only a prefix can fold: replaying a later event before an earlier one could change the
    /// result.
    fn fold(&mut self, revertible: &HashSet<MessageId>) -> bool {
        let folded = self
            .events
            .iter()
            .take_while(|event| {
                event
                    .message_id
                    .as_ref()
                    .is_none_or(|message| !revertible.contains(message))
            })
            .count();
        for event in self.events.drain(..folded) {
            apply(&mut self.opened, &event);
        }
        folded > 0
    }

    /// Entries shown after a reverted message, or taken from a file opened by one, go with it.
    /// Returns the ids of the removed entries, or `None` when nothing changed.
    fn revert(&mut self, messages: &HashSet<MessageId>) -> Option<Vec<u64>> {
        let reverted = |message: &Option<MessageId>| {
            message
                .as_ref()
                .is_some_and(|message| messages.contains(message))
        };
        let opened: HashSet<_> = self
            .events
            .iter()
            .filter(|event| reverted(&event.message_id))
            .map(|event| event.id.clone())
            .chain(
                self.opened
                    .iter()
                    .filter(|file| reverted(&file.message_id))
                    .map(|file| file.opened_event.clone()),
            )
            .collect();
        let before = (self.events.len(), self.opened.len());
        self.events.retain(|event| !reverted(&event.message_id));
        self.opened.retain(|file| !reverted(&file.message_id));
        let mut removed = Vec::new();
        self.entries.retain(|entry| {
            let kept = !reverted(&entry.anchor)
                && !matches!(&entry.source, ContextSource::File { opened_event, .. }
                    if opened.contains(opened_event));
            if !kept {
                removed.push(entry.id);
            }
            kept
        });
        if removed.is_empty() && (self.events.len(), self.opened.len()) == before {
            return None;
        }
        Some(removed)
    }
}

fn apply(opened: &mut Vec<OpenedFile>, event: &ContextStateEvent) {
    for mutation in &event.mutations {
        match mutation {
            ContextStateMutation::OpenFile { path, scope } => {
                if let Some(existing) = opened.iter_mut().find(|existing| &existing.path == path) {
                    existing.scope = scope.clone();
                } else {
                    opened.push(OpenedFile {
                        path: path.clone(),
                        scope: scope.clone(),
                        opened_event: event.id.clone(),
                        message_id: event.message_id.clone(),
                        known: None,
                    });
                }
            }
            ContextStateMutation::CloseFile { path, .. } => {
                opened.retain(|existing| &existing.path != path);
            }
            ContextStateMutation::EditFile {
                path,
                previous,
                digest,
            } => {
                if let Some(file) = opened.iter_mut().find(|file| &file.path == path) {
                    let follows = previous.is_none() || file.known == *previous;
                    file.known = follows.then(|| digest.clone());
                }
            }
            ContextStateMutation::FailEdit { path } => {
                if let Some(file) = opened.iter_mut().find(|file| &file.path == path) {
                    file.known = None;
                }
            }
            ContextStateMutation::ShowFile { path, digest } => {
                if let Some(file) = opened.iter_mut().find(|file| &file.path == path) {
                    file.known.clone_from(digest);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextEntry {
    /// Set once the entry is stored. A stored entry keeps the text it was stored with; a
    /// changed text is a new entry.
    pub id: Option<u64>,
    pub anchor: Option<MessageId>,
    pub source: ContextSource,
    pub state: ContextEntryState,
    pub text: String,
    pub changes: u32,
    pub changed_at: u64,
    /// Renders as newly added while it stays where it was added.
    pub added: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextSource {
    File {
        path: PathBuf,
        opened_event: String,
    },
    Instruction {
        key: String,
        label: String,
    },
    /// How full the context was when a request was sent.
    Usage,
}

impl ContextSource {
    pub fn same_subject(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File { path, .. }, Self::File { path: other, .. }) => path == other,
            (Self::Instruction { key, .. }, Self::Instruction { key: other, .. }) => key == other,
            (Self::Usage, Self::Usage) => true,
            (Self::File { .. } | Self::Instruction { .. } | Self::Usage, _) => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextEntryState {
    Current,
    Superseded,
    /// Says earlier snapshots of its file or section are outdated.
    Withdrawal,
    /// Says something happened to a file that was never shown.
    Notice,
    /// The current version of a file that the model knows from an earlier snapshot and its own
    /// edits since, so it is not shown.
    Edited,
}

impl ContextEntryState {
    pub fn is_snapshot(self) -> bool {
        matches!(self, Self::Current | Self::Superseded)
    }

    pub fn is_current(self) -> bool {
        matches!(self, Self::Current | Self::Edited)
    }
}

#[derive(Debug, Default)]
pub struct ContextRefresh {
    pub entries: Vec<ContextEntry>,
    pub sequence: u64,
    pub mutations: Vec<ContextStateMutation>,
    pub dropped: Vec<DroppedRead>,
}

#[derive(Debug)]
pub struct SavedRefresh {
    /// Each with its id.
    pub entries: Vec<ContextEntry>,
    pub generation: u64,
}

pub struct RereadContext {
    pub opened: Vec<OpenedFile>,
    pub shown: HashSet<PathBuf>,
    pub dropped: Vec<DroppedRead>,
}

#[async_trait::async_trait]
pub trait ContextStateStore: Send + Sync {
    async fn load(&self, session_id: &SessionId) -> Result<ContextStateDocument>;

    async fn reread_context(&self, session_id: &SessionId) -> Result<RereadContext>;

    async fn list(&self, session_id: &SessionId) -> Result<Vec<ContextStateEvent>> {
        Ok(self.load(session_id).await?.events)
    }

    async fn append_command(
        &self,
        session_id: &SessionId,
        execution_id: &ScriptExecutionId,
        sequence: u64,
        invocation_id: &CommandInvocationId,
        command_id: &str,
        mutations: Vec<ContextStateMutation>,
    ) -> Result<Option<ContextStateEvent>>;

    async fn append_runtime(
        &self,
        session_id: &SessionId,
        component: &str,
        mutations: Vec<ContextStateMutation>,
    ) -> Result<Option<ContextStateEvent>>;

    /// Saves a refresh of the document loaded at `generation`. Returns `None` without writing
    /// anything when the document changed since.
    async fn save_refresh(
        &self,
        session_id: &SessionId,
        generation: u64,
        refresh: ContextRefresh,
        revertible: &HashSet<MessageId>,
    ) -> Result<Option<SavedRefresh>>;

    /// Replaces the entries saved at `generation`. Returns the generation it saved them at, or
    /// `None` without writing anything when the document changed since.
    async fn save_compacted(
        &self,
        session_id: &SessionId,
        generation: u64,
        entries: Vec<ContextEntry>,
    ) -> Result<Option<u64>>;

    /// Records `layout` as the request the provider accepted, built from the document saved at
    /// `generation`. Returns `false` without writing anything when the document changed since.
    async fn record_sent(
        &self,
        session_id: &SessionId,
        generation: u64,
        layout: ModelLayout,
    ) -> Result<bool>;

    async fn cache_observation(
        &self,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> Result<Option<CacheObservation>>;

    /// Records the usage of the reply to the sent request once. Returns the cache observation
    /// stored for the model afterwards.
    async fn record_reply(
        &self,
        session_id: &SessionId,
        reply: &ReplyUsage,
    ) -> Result<Option<CacheObservation>>;

    async fn revert_messages(&self, session_id: &SessionId, messages: &[MessageId]) -> Result<()>;

    async fn delete(&self, session_id: &SessionId) -> Result<()>;
}

pub struct SqliteContextStateStore {
    database: Database,
}

impl SqliteContextStateStore {
    pub fn new(data_dir: &Path) -> Self {
        Self::with_database(Database::new(data_dir))
    }
    pub(crate) fn with_database(database: Database) -> Self {
        Self { database }
    }

    async fn update_at_generation<T: Send + 'static>(
        &self,
        session: SessionId,
        generation: u64,
        update: impl FnOnce(&Connection, &SessionId, StoredDocument) -> Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        let operation = std::any::type_name_of_val(&update);
        let apply =
            move |transaction: &Connection, session: &SessionId, document: StoredDocument| {
                if document.generation != generation {
                    return Ok(None);
                }
                update(transaction, session, document).map(Some)
            };
        if self.database.leases().exclusive {
            return self
                .database
                .transaction(move |transaction, leases| {
                    assert_owner(transaction, leases, &session)?;
                    apply(transaction, &session, read_stored(transaction, &session)?)
                })
                .await;
        }
        self.database
            .run(move |connection, leases| {
                let read = prepare_record(connection, DOCUMENT, &session, |json| {
                    serde_json::from_str::<StoredDocument>(json)
                });
                write_transaction(connection, operation, |transaction| {
                    assert_owner(transaction, leases, &session)?;
                    let document = ensure_migrated(transaction, &session, read(transaction)?)?
                        .unwrap_or_default();
                    apply(transaction, &session, document)
                })
            })
            .await
    }

    async fn append_event(
        &self,
        session_id: &SessionId,
        source: ContextStateEventSource,
        mutations: Vec<ContextStateMutation>,
    ) -> Result<Option<ContextStateEvent>> {
        ensure!(
            !mutations.is_empty(),
            "Context state events require at least one mutation"
        );
        let session = session_id.clone();
        self.database.transaction(move |transaction, leases| {
            assert_owner(transaction, leases, &session)?;
            let mut document = read_stored(transaction, &session)?;
            let open = open_files(&document.opened, &document.events);
            let mutations: Vec<_> = mutations.into_iter().filter(|mutation| match mutation {
                ContextStateMutation::EditFile { path, .. } | ContextStateMutation::FailEdit { path } => {
                    open.iter().any(|file| &file.path == path)
                }
                ContextStateMutation::OpenFile { .. }
                | ContextStateMutation::CloseFile { .. }
                | ContextStateMutation::ShowFile { .. } => true,
            }).collect();
            if mutations.is_empty() {
                return Ok(None);
            }
            if let ContextStateEventSource::Command { execution_id, sequence, invocation_id, .. } = &source {
                ensure!(!document.events.iter().any(|event| matches!(&event.source,
                    ContextStateEventSource::Command { execution_id: other_execution, sequence: other_sequence, invocation_id: other_invocation, .. }
                    if other_execution == execution_id && (other_sequence == sequence || other_invocation == invocation_id))),
                    "Context state effect {invocation_id} was already persisted for execution {execution_id}");
            }
            let message_id = match &source {
                ContextStateEventSource::Command { execution_id, .. } => execution_source(transaction, execution_id)?,
                ContextStateEventSource::Runtime { .. } => None,
            };
            let event = ContextStateEvent { id: Ulid::generate().to_string(), source, mutations, message_id };
            document.push_event(event.clone());
            write_stored(transaction, &session, &mut document)?;
            Ok(Some(event))
        }).await
    }
}

fn execution_source(
    connection: &Connection,
    execution_id: &ScriptExecutionId,
) -> Result<Option<MessageId>> {
    connection
        .prepare_cached(
            "SELECT json_extract(data, '$.source_message_id') FROM records
             WHERE kind = 'execution' AND id = ?1",
        )?
        .query_row([execution_id.as_str()], |row| {
            row.get::<_, Option<String>>(0)
        })
        .optional()?
        .flatten()
        .map(|id| MessageId::try_new(id).map_err(|error| eyre!(error)))
        .transpose()
}

#[async_trait::async_trait]
impl ContextStateStore for SqliteContextStateStore {
    async fn reread_context(&self, session_id: &SessionId) -> Result<RereadContext> {
        let session = session_id.clone();
        self.database
            .read(move |connection, _| {
                let stored = read_stored(connection, &session)?;
                let shown = stored
                    .entries
                    .into_iter()
                    .filter_map(|entry| {
                        if let ContextSource::File { path, .. } = entry.source
                            && entry.state == ContextEntryState::Current
                        {
                            Some(path)
                        } else {
                            None
                        }
                    })
                    .collect();
                Ok(RereadContext {
                    opened: open_files(&stored.opened, &stored.events),
                    shown,
                    dropped: drops::read(connection, &session)?,
                })
            })
            .await
    }

    async fn load(&self, session_id: &SessionId) -> Result<ContextStateDocument> {
        let session = session_id.clone();
        self.database
            .read(move |connection, _| read_document(connection, &session))
            .await
    }

    async fn list(&self, session_id: &SessionId) -> Result<Vec<ContextStateEvent>> {
        let session = session_id.clone();
        self.database
            .read(move |connection, _| Ok(read_stored(connection, &session)?.events))
            .await
    }

    async fn append_command(
        &self,
        session_id: &SessionId,
        execution_id: &ScriptExecutionId,
        sequence: u64,
        invocation_id: &CommandInvocationId,
        command_id: &str,
        mutations: Vec<ContextStateMutation>,
    ) -> Result<Option<ContextStateEvent>> {
        self.append_event(
            session_id,
            ContextStateEventSource::Command {
                execution_id: execution_id.clone(),
                sequence,
                invocation_id: invocation_id.clone(),
                command_id: command_id.to_string(),
            },
            mutations,
        )
        .await
    }

    async fn append_runtime(
        &self,
        session_id: &SessionId,
        component: &str,
        mutations: Vec<ContextStateMutation>,
    ) -> Result<Option<ContextStateEvent>> {
        self.append_event(
            session_id,
            ContextStateEventSource::Runtime {
                component: component.to_string(),
            },
            mutations,
        )
        .await
    }

    async fn save_refresh(
        &self,
        session_id: &SessionId,
        generation: u64,
        refresh: ContextRefresh,
        revertible: &HashSet<MessageId>,
    ) -> Result<Option<SavedRefresh>> {
        let revertible = revertible.clone();
        self.update_at_generation(
            session_id.clone(),
            generation,
            move |transaction, session, mut document| {
                let entries =
                    replace_entries(transaction, session, &mut document, refresh.entries)?;
                document.sequence = refresh.sequence;
                drops::append(transaction, session, refresh.dropped)?;
                if !refresh.mutations.is_empty() {
                    document.push_event(ContextStateEvent {
                        id: Ulid::generate().to_string(),
                        source: ContextStateEventSource::Runtime {
                            component: "file-context-refresh".into(),
                        },
                        mutations: refresh.mutations,
                        message_id: None,
                    });
                }
                document.fold(&revertible);
                let generation = write_stored(transaction, session, &mut document)?;
                Ok(SavedRefresh {
                    entries,
                    generation,
                })
            },
        )
        .await
    }

    async fn save_compacted(
        &self,
        session_id: &SessionId,
        generation: u64,
        entries: Vec<ContextEntry>,
    ) -> Result<Option<u64>> {
        self.update_at_generation(
            session_id.clone(),
            generation,
            move |transaction, session, mut document| {
                replace_entries(transaction, session, &mut document, entries)?;
                write_stored(transaction, session, &mut document)
            },
        )
        .await
    }

    async fn record_sent(
        &self,
        session_id: &SessionId,
        generation: u64,
        layout: ModelLayout,
    ) -> Result<bool> {
        let session = session_id.clone();
        if self.database.leases().exclusive {
            return self
                .update_at_generation(session, generation, move |transaction, session, _| {
                    let layouts = layout::read_layouts(transaction, session)?;
                    layout::record_sent(transaction, session, layout, layouts)
                })
                .await
                .map(|saved| saved.is_some());
        }
        self.database
            .run(move |connection, leases| {
                let read_generation = prepare_record(connection, DOCUMENT, &session, |json| {
                    Ok(serde_json::from_str::<StoredDocument>(json)?.generation)
                });
                let read_layouts = layout::prepare_layouts(connection, &session);
                write_transaction(connection, "record_sent", |transaction| {
                    assert_owner(transaction, leases, &session)?;
                    let current =
                        ensure_migrated(transaction, &session, read_generation(transaction)?)?;
                    if current.unwrap_or_default() != generation {
                        return Ok(false);
                    }
                    let layouts = read_layouts(transaction)?.unwrap_or_default();
                    layout::record_sent(transaction, &session, layout, layouts)?;
                    Ok(true)
                })
            })
            .await
    }

    async fn cache_observation(
        &self,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> Result<Option<CacheObservation>> {
        let (provider_id, model_id) = (provider_id.clone(), model_id.clone());
        self.database
            .read(move |connection, _| {
                layout::read_observation(connection, &provider_id, &model_id)
            })
            .await
    }

    async fn record_reply(
        &self,
        session_id: &SessionId,
        reply: &ReplyUsage,
    ) -> Result<Option<CacheObservation>> {
        let session = session_id.clone();
        let reply = reply.clone();
        if self.database.leases().exclusive {
            return self
                .database
                .transaction(move |transaction, leases| {
                    assert_owner(transaction, leases, &session)?;
                    layout::record_reply(transaction, &session, &reply, |connection| {
                        layout::read_layouts(connection, &session).map(Some)
                    })
                })
                .await;
        }
        self.database
            .run(move |connection, leases| {
                let read_layouts = layout::prepare_layouts(connection, &session);
                write_transaction(connection, "record_reply", |transaction| {
                    assert_owner(transaction, leases, &session)?;
                    layout::record_reply(transaction, &session, &reply, read_layouts)
                })
            })
            .await
    }

    async fn revert_messages(&self, session_id: &SessionId, messages: &[MessageId]) -> Result<()> {
        let session = session_id.clone();
        let messages: HashSet<_> = messages.iter().cloned().collect();
        self.database
            .transaction(move |transaction, leases| {
                assert_owner(transaction, leases, &session)?;
                drops::revert(transaction, &session, &messages)?;
                let Some(mut document) = read_existing(transaction, &session)? else {
                    return Ok(());
                };
                let Some(removed) = document.revert(&messages) else {
                    return Ok(());
                };
                texts::delete(transaction, &session, removed)?;
                write_stored(transaction, &session, &mut document)?;
                Ok(())
            })
            .await
    }

    async fn delete(&self, session_id: &SessionId) -> Result<()> {
        let session = session_id.clone();
        self.database
            .transaction(move |transaction, leases| {
                assert_owner(transaction, leases, &session)?;
                let generation = stored_generation(transaction, &session)?;
                transaction.execute(
                    "DELETE FROM records WHERE kind IN ('context', 'context_layouts', ?2, ?3)
                     AND id = ?1",
                    [session.as_str(), migration::UNMIGRATED, drops::DROPS],
                )?;
                texts::delete_session(transaction, &session)?;
                if !session_exists(transaction, &session)? {
                    return Ok(());
                }
                let mut emptied = StoredDocument {
                    generation,
                    ..StoredDocument::default()
                };
                write_stored(transaction, &session, &mut emptied).map(drop)
            })
            .await
    }
}

pub(crate) fn fork(connection: &Connection, source: &SessionId, fork: &SessionId) -> Result<()> {
    if read_existing(connection, source)?.is_none() {
        return Ok(());
    }
    connection.execute(
        "INSERT INTO records(kind, id, session_id, data)
         SELECT kind, ?2, ?2, data FROM records WHERE kind IN (?3, ?4, ?5) AND id = ?1",
        [
            source.as_str(),
            fork.as_str(),
            DOCUMENT,
            layout::LAYOUTS,
            drops::DROPS,
        ],
    )?;
    texts::fork(connection, source, fork)
}

/// The generation of the stored document, or 0 when there is none or it cannot be read, as
/// nothing could have loaded it then.
fn stored_generation(connection: &Connection, session: &SessionId) -> Result<u64> {
    #[derive(Deserialize)]
    struct Generation {
        #[serde(default)]
        generation: u64,
    }
    let data: Option<Vec<u8>> = connection
        .query_row(
            "SELECT CAST(data AS BLOB) FROM records WHERE kind = ?1 AND id = ?2",
            [DOCUMENT, session.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(data
        .and_then(|data| serde_json::from_slice::<Generation>(&data).ok())
        .map_or(0, |document| document.generation))
}

fn session_exists(connection: &Connection, session: &SessionId) -> Result<bool> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM sessions WHERE id = ?1",
            [session.as_str()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

#[cfg(test)]
mod tests;
