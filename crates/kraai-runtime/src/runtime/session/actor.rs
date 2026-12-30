use std::collections::VecDeque;

use kraai_agent::PendingStreamRequest;
use kraai_execution_types::ScriptExecutionId;
use kraai_types::{MessageContent, MessageId, ModelSelection, SessionId};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::super::core::RuntimeCore;
use super::super::script_execution::{CompletedScriptExecution, PendingScriptApproval};
use super::super::stream_driver::StreamDriveResult;
use super::compact::CompactionJob;
use super::stream::StreamEvent;
use crate::api::Event;
use crate::{
    PendingScriptInfo, RuntimeError, RuntimeResult, SessionActivity, SessionSnapshot,
    SubmitMessageOutcome,
};

pub(in crate::runtime) type Responder<T> = oneshot::Sender<RuntimeResult<T>>;

pub(crate) enum SessionMessage {
    Send {
        message: MessageContent,
        selection: ModelSelection,
        queue: bool,
        cancel: CancellationToken,
        response: Responder<SubmitMessageOutcome>,
    },
    Cancel {
        discard_queue: bool,
        expected_lease: Option<i64>,
        response: Option<Responder<bool>>,
    },
    Approve {
        execution_id: ScriptExecutionId,
        response: Responder<()>,
    },
    Deny {
        execution_id: ScriptExecutionId,
        response: Responder<()>,
    },
    PendingScript {
        connection: Option<u64>,
        response: Responder<Option<PendingScriptInfo>>,
    },
    Snapshot {
        connection: Option<u64>,
        response: Responder<SessionSnapshot>,
    },
    SetMcpServers {
        config: kraai_mcp::McpConfig,
        response: Responder<()>,
    },
    Undo {
        response: Responder<Option<MessageContent>>,
    },
    Compact {
        selection: ModelSelection,
        response: Responder<bool>,
    },
    Delete {
        response: Responder<()>,
    },
    Stop {
        response: oneshot::Sender<()>,
    },
    Prepared {
        generation: u64,
        outcome: kraai_agent::AgentResult<Option<Box<PendingStreamRequest>>>,
    },
    Stream {
        generation: u64,
        event: StreamEvent,
    },
    StreamEnded {
        generation: u64,
        result: StreamDriveResult,
    },
    ScriptEnded {
        generation: u64,
        result: color_eyre::Result<Box<CompletedScriptExecution>>,
    },
    CompactionEnded {
        generation: u64,
        result: RuntimeResult<bool>,
    },
    CatalogReady,
    RefreshActivity,
    #[cfg(test)]
    Hook(ActorHook),
}

#[cfg(test)]
pub(in crate::runtime) type ActorHook = Box<
    dyn for<'a> FnOnce(&'a mut SessionActor) -> futures::future::BoxFuture<'a, ()> + Send + Sync,
>;

impl SessionMessage {
    pub(crate) fn reject(self) {
        let error = || RuntimeError::unavailable("Session actor stopped");
        match self {
            Self::Send { response, .. } => drop(response.send(Err(error()))),
            Self::Cancel {
                response: Some(response),
                ..
            } => drop(response.send(Err(error()))),
            Self::Approve { response, .. } | Self::Deny { response, .. } => {
                drop(response.send(Err(error())));
            }
            Self::PendingScript { response, .. } => drop(response.send(Err(error()))),
            Self::Snapshot { response, .. } => drop(response.send(Err(error()))),
            Self::SetMcpServers { response, .. } => drop(response.send(Err(error()))),
            Self::Undo { response } => drop(response.send(Err(error()))),
            Self::Compact { response, .. } => drop(response.send(Err(error()))),
            Self::Delete { response } => drop(response.send(Err(error()))),
            Self::Stop { response } => drop(response.send(())),
            Self::Cancel { response: None, .. }
            | Self::Prepared { .. }
            | Self::Stream { .. }
            | Self::StreamEnded { .. }
            | Self::ScriptEnded { .. }
            | Self::CompactionEnded { .. }
            | Self::CatalogReady
            | Self::RefreshActivity => {}
            #[cfg(test)]
            Self::Hook(_) => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActivityKind {
    Idle,
    Preparing,
    Compacting,
    Streaming,
    AwaitingApproval,
    RunningScript,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamKind {
    Initial,
    Continuation,
}

pub(super) enum PreparationOrigin {
    Send(Responder<SubmitMessageOutcome>),
    Continue,
    Queue,
}

pub(super) struct Preparation {
    pub(super) generation: u64,
    pub(super) kind: StreamKind,
    pub(super) origin: PreparationOrigin,
    pub(super) intercepted: bool,
    pub(super) retried: bool,
    pub(super) cancel: Option<CancelRequest>,
}

pub(super) struct CancelRequest {
    pub(super) discarded: bool,
    pub(super) waiters: Vec<Responder<bool>>,
}

pub(super) struct StreamJob {
    pub(super) generation: u64,
    pub(super) kind: StreamKind,
    pub(super) message_id: MessageId,
    pub(super) cancel: CancellationToken,
    pub(super) task: JoinHandle<()>,
}

pub(super) struct CatalogWait {
    pub(super) message: MessageContent,
    pub(super) selection: ModelSelection,
    pub(super) queue: bool,
    pub(super) cancel: CancellationToken,
    pub(super) response: Responder<SubmitMessageOutcome>,
    pub(super) task: JoinHandle<()>,
}

pub(super) fn cancelled_before_start() -> RuntimeError {
    RuntimeError::conflict("Message was cancelled before its turn started")
}

impl CatalogWait {
    pub(super) fn reject(self, error: RuntimeError) {
        self.task.abort();
        let _ = self.response.send(Err(error));
    }
}

pub(super) struct ScriptJob {
    pub(super) generation: u64,
    pub(super) cancel: CancellationToken,
    pub(super) cancel_waiters: Vec<Responder<bool>>,
}

pub(super) enum TurnState {
    Idle,
    Preparing(Preparation),
    Compacting(CompactionJob),
    Streaming(StreamJob),
    AwaitingApproval(Box<PendingScriptApproval>),
    RunningScript(ScriptJob),
}

impl From<ActivityKind> for SessionActivity {
    fn from(activity: ActivityKind) -> Self {
        match activity {
            ActivityKind::Idle | ActivityKind::Preparing | ActivityKind::Compacting => Self::Idle,
            ActivityKind::Streaming => Self::Streaming,
            ActivityKind::AwaitingApproval => Self::AwaitingApproval,
            ActivityKind::RunningScript => Self::ExecutingScript,
        }
    }
}

impl TurnState {
    pub(super) fn kind(&self) -> ActivityKind {
        match self {
            Self::Idle => ActivityKind::Idle,
            Self::Preparing(_) => ActivityKind::Preparing,
            Self::Compacting(_) => ActivityKind::Compacting,
            Self::Streaming(_) => ActivityKind::Streaming,
            Self::AwaitingApproval(_) => ActivityKind::AwaitingApproval,
            Self::RunningScript(_) => ActivityKind::RunningScript,
        }
    }
}

pub(in crate::runtime) struct SessionActor {
    pub(in crate::runtime) runtime: RuntimeCore,
    pub(in crate::runtime) session_id: SessionId,
    pub(super) sender: mpsc::UnboundedSender<SessionMessage>,
    pub(super) state: TurnState,
    pub(super) next_generation: u64,
    pub(super) deferred: VecDeque<SessionMessage>,
    pub(super) catalog_wait: Option<CatalogWait>,
    pub(super) stopping: bool,
    stopped: Vec<oneshot::Sender<()>>,
    published: (ActivityKind, bool),
}

pub(super) fn spawn(
    runtime: RuntimeCore,
    session_id: SessionId,
    tasks: &TaskTracker,
) -> mpsc::UnboundedSender<SessionMessage> {
    let (sender, receiver) = mpsc::unbounded_channel();
    let actor = SessionActor {
        runtime,
        session_id,
        sender: sender.clone(),
        state: TurnState::Idle,
        next_generation: 0,
        deferred: VecDeque::new(),
        catalog_wait: None,
        stopping: false,
        stopped: Vec::new(),
        published: (ActivityKind::Idle, false),
    };
    tasks.spawn(actor.run(receiver));
    sender
}

impl SessionActor {
    async fn run(mut self, mut receiver: mpsc::UnboundedReceiver<SessionMessage>) {
        loop {
            let received = tokio::select! {
                message = receiver.recv() => Some(message),
                () = held_send_cancelled(&self.deferred) => None,
            };
            let message = match received {
                Some(Some(message)) => message,
                Some(None) => break,
                None => {
                    self.reject_cancelled_sends();
                    continue;
                }
            };
            let mut exit = if matches!(message, SessionMessage::Send { .. }) && self.holds_sends() {
                self.deferred.push_back(message);
                false
            } else {
                self.handle(message).await
            };
            while !exit
                && !matches!(self.state, TurnState::Preparing(_))
                && self.catalog_wait.is_none()
                && let Some(message) = self.deferred.pop_front()
            {
                exit = self.handle(message).await;
            }
            // After the message's events, so clients that stop at idle already saw how a turn ended.
            let was_running = self.published.1;
            self.publish_state();
            if was_running && !self.published.1 && !self.stopping {
                self.runtime.release_closed_session(&self.session_id).await;
            }
            if exit || (self.stopping && !self.has_child()) {
                break;
            }
            if !self.published.1
                && self.catalog_wait.is_none()
                && self.deferred.is_empty()
                && self
                    .runtime
                    .sessions
                    .remove(&self.session_id, &self.sender, Some(&receiver))
            {
                return;
            }
        }
        if let Some(wait) = self.catalog_wait.take() {
            wait.reject(RuntimeError::unavailable("Session actor stopped"));
        }
        for message in self.deferred.drain(..) {
            message.reject();
        }
        self.runtime
            .sessions
            .remove(&self.session_id, &self.sender, None);
        receiver.close();
        for stopped in self.stopped.drain(..) {
            let _ = stopped.send(());
        }
        while let Ok(message) = receiver.try_recv() {
            message.reject();
        }
    }

    async fn handle(&mut self, message: SessionMessage) -> bool {
        match message {
            SessionMessage::Send {
                message,
                selection,
                queue,
                cancel,
                response,
            } => self.send(message, selection, queue, cancel, response).await,
            SessionMessage::Cancel {
                discard_queue,
                expected_lease,
                response,
            } => self.cancel(discard_queue, expected_lease, response).await,
            SessionMessage::Approve {
                execution_id,
                response,
            } => {
                let result = self.approve(&execution_id);
                let _ = response.send(result.map_err(RuntimeError::from));
            }
            SessionMessage::Deny {
                execution_id,
                response,
            } => {
                let result = self.deny(&execution_id).await;
                let _ = response.send(result.map_err(RuntimeError::from));
            }
            SessionMessage::PendingScript {
                response,
                connection,
            } => {
                let _ = response.send(Ok(
                    if !self
                        .runtime
                        .event_tx
                        .read_only(&self.session_id, connection)
                    {
                        self.pending_script_info()
                    } else {
                        None
                    },
                ));
            }
            SessionMessage::Snapshot {
                response,
                connection,
            } => self.snapshot(response, connection).await,
            SessionMessage::SetMcpServers { config, response } => {
                let result = self.set_mcp_servers(config).await;
                let _ = response.send(result.map_err(RuntimeError::from));
            }
            SessionMessage::Undo { response } => {
                let result = self
                    .runtime
                    .agent_manager
                    .undo_last_user_message(&self.session_id)
                    .await;
                let _ = response.send(result.map_err(RuntimeError::from));
            }
            SessionMessage::Compact {
                selection,
                response,
            } => self.compact(selection, response).await,
            SessionMessage::CompactionEnded { generation, result } => {
                self.compaction_ended(generation, result).await;
            }
            SessionMessage::Delete { response } => return self.delete(response).await,
            SessionMessage::Stop { response } => {
                self.stopped.push(response);
                self.stop();
            }
            SessionMessage::Prepared {
                generation,
                outcome,
            } => self.prepared(generation, outcome).await,
            SessionMessage::Stream { generation, event } => {
                self.stream_event(generation, event).await;
            }
            SessionMessage::StreamEnded { generation, result } => {
                self.stream_ended(generation, result).await;
            }
            SessionMessage::ScriptEnded { generation, result } => {
                self.script_ended(generation, result.map(|completed| *completed))
                    .await;
            }
            SessionMessage::CatalogReady => self.catalog_ready().await,
            SessionMessage::RefreshActivity => {}
            #[cfg(test)]
            SessionMessage::Hook(hook) => hook(self).await,
        }
        false
    }

    pub(super) fn publish_state(&mut self) {
        let activity = self.state.kind();
        let (previous, was_running) = self.published;
        if activity != previous {
            self.runtime
                .sessions
                .publish_activity(&self.session_id, activity);
        } else if activity != ActivityKind::Idle {
            return;
        }
        let running = activity != ActivityKind::Idle
            || self.runtime.agent_manager.is_turn_active(&self.session_id);
        self.published = (activity, running);
        let activity = SessionActivity::from(activity);
        if activity == SessionActivity::from(previous) && running == was_running {
            return;
        }
        self.runtime.send_event(Event::SessionStateChanged {
            session_id: self.session_id.clone(),
            activity,
            is_running: running,
        });
    }

    pub(super) fn generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    pub(super) fn mailbox(&self) -> mpsc::UnboundedSender<SessionMessage> {
        self.sender.clone()
    }

    pub(super) async fn finish_turn(&mut self) {
        self.state = TurnState::Idle;
        self.runtime.finish_turn(&self.session_id).await;
    }

    fn holds_sends(&self) -> bool {
        self.catalog_wait.is_some()
            || self
                .deferred
                .iter()
                .any(|message| matches!(message, SessionMessage::Send { .. }))
    }

    fn reject_cancelled_sends(&mut self) {
        for message in std::mem::take(&mut self.deferred) {
            if matches!(&message, SessionMessage::Send { cancel, .. } if cancel.is_cancelled()) {
                if let SessionMessage::Send { response, .. } = message {
                    let _ = response.send(Err(cancelled_before_start()));
                }
            } else {
                self.deferred.push_back(message);
            }
        }
    }

    fn has_child(&self) -> bool {
        matches!(
            self.state,
            TurnState::Preparing(_)
                | TurnState::Compacting(_)
                | TurnState::Streaming(_)
                | TurnState::RunningScript(_)
        )
    }

    fn stop(&mut self) {
        self.stopping = true;
        if let Some(wait) = self.catalog_wait.take() {
            wait.reject(RuntimeError::unavailable("Runtime is stopping"));
        }
        match &self.state {
            TurnState::Compacting(job) => job.cancel.cancel(),
            TurnState::Streaming(job) => job.cancel.cancel(),
            TurnState::RunningScript(job) => job.cancel.cancel(),
            TurnState::Idle | TurnState::Preparing(_) | TurnState::AwaitingApproval(_) => {}
        }
    }
}

async fn held_send_cancelled(deferred: &VecDeque<SessionMessage>) {
    let cancelled: Vec<_> = deferred
        .iter()
        .filter_map(|message| {
            if let SessionMessage::Send { cancel, .. } = message {
                Some(Box::pin(cancel.cancelled()))
            } else {
                None
            }
        })
        .collect();
    if cancelled.is_empty() {
        std::future::pending::<()>().await;
    }
    futures::future::select_all(cancelled).await;
}
