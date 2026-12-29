use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak, atomic::Ordering};
use std::time::Instant;

use color_eyre::eyre::{Context, Result, ensure, eyre};
use rusqlite::{Connection, Transaction};
use tokio::sync::{mpsc, oneshot};

use super::{Database, LeaseTokens, write_transaction};

const QUEUE_CAPACITY: usize = 256;
pub(super) const MAX_GROUP: usize = 32;

static WRITERS: LazyLock<Mutex<HashMap<PathBuf, Weak<Queue>>>> = LazyLock::new(Default::default);

pub(super) struct Queue {
    sender: mpsc::Sender<Job>,
    idle: Mutex<Option<mpsc::Receiver<Job>>>,
}

fn queued_at() -> Option<Instant> {
    tracing::enabled!(target: "kraai_persistence::writes", tracing::Level::TRACE).then(Instant::now)
}

fn record_wait(queued: Option<Instant>) {
    if let Some(queued) = queued {
        tracing::trace!(target: "kraai_persistence::writes", "queue\t{}", queued.elapsed().as_micros());
    }
}

enum Job {
    Run(Box<dyn FnOnce() + Send>),
    Transaction {
        database: Database,
        name: &'static str,
        write: Box<dyn Write>,
    },
}

impl Queue {
    pub(super) fn shared(path: &Path) -> Arc<Self> {
        let mut writers = WRITERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(queue) = writers.get(path).and_then(Weak::upgrade) {
            return queue;
        }
        writers.retain(|_, writer| writer.strong_count() != 0);
        let (sender, receiver) = mpsc::channel(QUEUE_CAPACITY);
        let queue = Arc::new(Self {
            sender,
            idle: Mutex::new(Some(receiver)),
        });
        writers.insert(path.to_owned(), Arc::downgrade(&queue));
        drop(writers);
        queue
    }

    async fn push(self: &Arc<Self>, job: Job) -> Result<()> {
        self.sender
            .send(job)
            .await
            .map_err(|_closed| eyre!("Database writer stopped"))?;
        let mut idle = self
            .idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let receiver = idle.take_if(|receiver| !receiver.is_empty());
        drop(idle);
        if let Some(receiver) = receiver {
            let queue = Arc::clone(self);
            tokio::task::spawn_blocking(move || queue.drain(receiver));
        }
        Ok(())
    }

    fn drain(&self, mut receiver: mpsc::Receiver<Job>) {
        let mut pending = None;
        let mut group = Vec::new();
        loop {
            let Some(job) = pending.take().or_else(|| receiver.try_recv().ok()) else {
                let mut idle = self
                    .idle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if receiver.is_empty() {
                    *idle = Some(receiver);
                    drop(idle);
                    return;
                }
                drop(idle);
                continue;
            };
            match job {
                Job::Run(run) => run(),
                Job::Transaction {
                    database,
                    name,
                    write,
                } => {
                    group.push((name, write));
                    while group.len() < MAX_GROUP {
                        match receiver.try_recv() {
                            Ok(Job::Transaction {
                                database: next,
                                name,
                                write,
                            }) if Arc::ptr_eq(&database.writer, &next.writer) => {
                                group.push((name, write))
                            }
                            Ok(job) => {
                                pending = Some(job);
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    commit_group(&database, &mut group);
                }
            }
        }
    }
}

impl Database {
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection, &LeaseTokens) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        ensure!(!self.closed.load(Ordering::Acquire), "Database is closed");
        let database = self.clone();
        let queued = queued_at();
        let (reply, result) = oneshot::channel();
        self.queue
            .push(Job::Run(Box::new(move || {
                record_wait(queued);
                let _ = reply.send(database.with_writer(operation));
            })))
            .await?;
        result.await.context("Database task failed")?
    }

    pub(crate) async fn transaction<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Transaction<'_>, &LeaseTokens) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.transaction_with_commit(operation, |_, _| {}).await
    }

    pub(crate) async fn transaction_with_commit<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Transaction<'_>, &LeaseTokens) -> Result<T> + Send + 'static,
        on_commit: impl FnOnce(&LeaseTokens, &T) + Send + 'static,
    ) -> Result<T> {
        ensure!(!self.closed.load(Ordering::Acquire), "Database is closed");
        let (reply, result) = oneshot::channel();
        self.queue
            .push(Job::Transaction {
                database: self.clone(),
                name: std::any::type_name_of_val(&operation),
                write: Box::new(PendingWrite {
                    queued: queued_at(),
                    operation: Some(operation),
                    on_commit: Some(on_commit),
                    result: None,
                    reply,
                }),
            })
            .await?;
        result.await.context("Database task failed")?
    }
}

trait Write: Send {
    fn execute(
        &mut self,
        transaction: &Transaction<'_>,
        leases: &LeaseTokens,
        grouped: bool,
    ) -> Result<()>;
    fn queued_at(&self) -> Option<Instant>;
    fn committed(&mut self, leases: &LeaseTokens);
    fn finish(self: Box<Self>, commit: Result<()>);
}

struct PendingWrite<F, T, C> {
    queued: Option<Instant>,
    operation: Option<F>,
    on_commit: Option<C>,
    result: Option<Result<T>>,
    reply: oneshot::Sender<Result<T>>,
}

impl<F, T, C> Write for PendingWrite<F, T, C>
where
    F: FnOnce(&Transaction<'_>, &LeaseTokens) -> Result<T> + Send,
    T: Send,
    C: FnOnce(&LeaseTokens, &T) + Send,
{
    fn execute(
        &mut self,
        transaction: &Transaction<'_>,
        leases: &LeaseTokens,
        grouped: bool,
    ) -> Result<()> {
        let operation = self
            .operation
            .take()
            .ok_or_else(|| eyre!("Write already executed"))?;
        if !grouped {
            self.result = Some(Ok(operation(transaction, leases)?));
            return Ok(());
        }
        transaction
            .prepare_cached("SAVEPOINT kraai_write")?
            .execute([])?;
        let result = operation(transaction, leases);
        if result.is_err() {
            transaction.execute_batch("ROLLBACK TO kraai_write")?;
        }
        transaction
            .prepare_cached("RELEASE kraai_write")?
            .execute([])?;
        self.result = Some(result);
        Ok(())
    }

    fn queued_at(&self) -> Option<Instant> {
        self.queued
    }

    fn committed(&mut self, leases: &LeaseTokens) {
        if let (Some(Ok(result)), Some(on_commit)) = (&self.result, self.on_commit.take()) {
            on_commit(leases, result);
        }
    }

    fn finish(self: Box<Self>, commit: Result<()>) {
        let Self { result, reply, .. } = *self;
        let result =
            commit.and_then(|()| result.unwrap_or_else(|| Err(eyre!("Write was not executed"))));
        let _ = reply.send(result);
    }
}

fn commit_group(database: &Database, group: &mut Vec<(&'static str, Box<dyn Write>)>) {
    let grouped = group.len() > 1;
    let name = match group.as_slice() {
        [(name, _)] => *name,
        _ => "group_commit",
    };
    let dequeue = queued_at();
    let mut timings = Vec::new();
    let commit = database.with_writer(|connection, leases| {
        write_transaction(connection, name, |transaction| {
            for (_, write) in &mut *group {
                let start = dequeue.map(|_| Instant::now());
                write.execute(transaction, leases, grouped)?;
                if let Some(start) = start {
                    timings.push(start.elapsed());
                }
            }
            Ok(())
        })?;
        for (_, write) in &mut *group {
            write.committed(leases);
        }
        Ok(())
    });
    if let Some(dequeue) = dequeue {
        for ((operation, write), duration) in group.iter().zip(timings) {
            if let Some(queued) = write.queued_at() {
                tracing::trace!(
                    target: "kraai_persistence::writes",
                    "queue\t{}\t{}\t{}\t{operation}",
                    dequeue.duration_since(queued).as_micros(),
                    duration.as_nanos(),
                    group.len(),
                );
            }
        }
    }
    let mut writes = group.drain(..).map(|(_, write)| write);
    if let Some(last) = writes.next_back() {
        for write in writes {
            write.finish(commit.as_ref().copied().map_err(copy_error));
        }
        last.finish(commit);
    }
}

fn copy_error(error: &color_eyre::Report) -> color_eyre::Report {
    if let Some(rusqlite::Error::SqliteFailure(code, message)) = error.downcast_ref() {
        rusqlite::Error::SqliteFailure(*code, message.clone()).into()
    } else {
        eyre!("{error:#}")
    }
}
