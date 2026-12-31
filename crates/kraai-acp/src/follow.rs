use std::pin::Pin;
use std::sync::Arc;

use agent_client_protocol::{Error, Result, v1::schema as acp};
use kraai_runtime::{
    Event, PendingScriptInfo, RuntimeErrorKind, RuntimeEvent, RuntimeHandle, RuntimeResult,
    RuntimeStartupState, SessionSnapshot, SubmitMessageOutcome, TurnOutcome,
};
use kraai_types::{ConversationItem, MessageContent, SessionId};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::config_updates::SessionRefresh;
use crate::render::Renderer;
use crate::session::Model;
use crate::{content, error};

#[cfg(test)]
mod tests;

pub(crate) enum Task {
    Message(MessageContent),
    Compact,
}

type PromptDone = oneshot::Sender<Result<acp::PromptResponse>>;

pub(crate) struct Start {
    pub(crate) runtime: RuntimeHandle,
    pub(crate) task: Task,
    pub(crate) model: Model,
    pub(crate) token: CancellationToken,
    pub(crate) done: PromptDone,
}

enum Command {
    Start(Box<Start>),
    Pause(oneshot::Sender<oneshot::Sender<()>>),
}

pub(crate) struct Handle {
    commands: mpsc::UnboundedSender<Command>,
    stop: CancellationToken,
    stopped: oneshot::Receiver<()>,
}

impl Handle {
    pub(crate) fn start(&self, start: Start) -> Result<()> {
        self.commands
            .send(Command::Start(Box::new(start)))
            .map_err(|_closed| error::internal("Session stopped following runtime events"))
    }

    pub(crate) fn pause(&self) -> oneshot::Receiver<oneshot::Sender<()>> {
        let (paused, response) = oneshot::channel();
        let _ = self.commands.send(Command::Pause(paused));
        response
    }

    pub(crate) async fn stop(mut self) {
        self.stop.cancel();
        let _ = (&mut self.stopped).await;
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

type PermissionResponse =
    Pin<Box<dyn Future<Output = Result<acp::RequestPermissionResponse>> + Send>>;

struct Permission {
    execution_id: String,
    call_id: String,
    response: Option<PermissionResponse>,
}

type Compaction = Pin<Box<dyn Future<Output = RuntimeResult<bool>> + Send>>;

enum Work {
    Turn { stream: String, started: bool },
    Compaction(Compaction),
}

struct Own {
    work: Work,
    token: CancellationToken,
    done: PromptDone,
    forced: Option<Result<acp::StopReason>>,
}

enum Step {
    Reconnect,
    Cancel,
    Command(Command),
    Compacted(RuntimeResult<bool>),
    Answer(Result<acp::RequestPermissionResponse>),
    Event(std::result::Result<RuntimeEvent, broadcast::error::RecvError>),
}

pub(crate) struct Follower {
    runtime: RuntimeHandle,
    events: kraai_runtime::RuntimeEventReceiver,
    render: Renderer,
    config_refresh: Arc<SessionRefresh>,
    pending: Option<PendingScriptInfo>,
    own: Option<Own>,
    previous: Option<PromptDone>,
    /// Messages the client sent that have not reached the conversation yet. They outlive their
    /// prompt when the runtime stopped working on its queue.
    sent: Vec<MessageContent>,
    permission: Option<Permission>,
    abort: Option<Error>,
}

impl Follower {
    pub(crate) fn new(
        runtime: RuntimeHandle,
        events: kraai_runtime::RuntimeEventReceiver,
        render: Renderer,
        config_refresh: Arc<SessionRefresh>,
        pending: Option<PendingScriptInfo>,
    ) -> Self {
        Self {
            runtime,
            events,
            render,
            config_refresh,
            pending,
            own: None,
            previous: None,
            sent: Vec::new(),
            permission: None,
            abort: None,
        }
    }

    pub(crate) fn spawn(
        self,
        release: oneshot::Receiver<()>,
        updates: watch::Receiver<RuntimeHandle>,
    ) -> Result<Handle> {
        let (commands, receiver) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();
        let (stopped_tx, stopped) = oneshot::channel();
        let connection = self.render.connection.clone();
        let token = stop.clone();
        connection.spawn(async move {
            let released = tokio::select! {
                biased;
                () = token.cancelled() => false,
                released = release => released.is_ok(),
            };
            if released {
                self.run(receiver, token, updates).await;
            }
            drop(stopped_tx);
            Ok(())
        })?;
        Ok(Handle {
            commands,
            stop,
            stopped,
        })
    }

    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        stop: CancellationToken,
        mut updates: watch::Receiver<RuntimeHandle>,
    ) {
        if !matches!(
            self.runtime.startup_status(),
            RuntimeStartupState::Failed(_)
        ) && let Some(script) = self.pending.take()
            && let Err(error) = self.request(script)
        {
            self.fail(error).await;
        }
        loop {
            let step = tokio::select! {
                biased;
                () = stop.cancelled() => return,
                Ok(()) = updates.changed() => Step::Reconnect,
                step = progress(self.own.as_mut()) => step,
                Some(command) = commands.recv() => Step::Command(command),
                response = answered(self.permission.as_mut()) => Step::Answer(response),
                received = self.events.recv() => Step::Event(received),
            };
            let result = match step {
                Step::Reconnect => {
                    let runtime = updates.borrow_and_update().clone();
                    self.reconnect(runtime).await
                }
                Step::Cancel => {
                    self.abort_own(Ok(acp::StopReason::Cancelled)).await;
                    Ok(())
                }
                Step::Command(Command::Pause(paused)) => {
                    let (resume, resumed) = oneshot::channel();
                    let _ = paused.send(resume);
                    tokio::select! {
                        () = stop.cancelled() => return,
                        _ = resumed => {}
                    }
                    Ok(())
                }
                Step::Command(Command::Start(start)) => {
                    if updates.has_changed().unwrap_or(false) {
                        let runtime = updates.borrow_and_update().clone();
                        if let Err(error) = self.reconnect(runtime).await {
                            let _ = start.done.send(Err(error));
                            continue;
                        }
                    }
                    self.start(*start).await;
                    Ok(())
                }
                Step::Compacted(result) => self.compacted(result).await,
                Step::Answer(response) => self.answer(response).await,
                Step::Event(Ok(event)) => self.event(event).await,
                Step::Event(Err(broadcast::error::RecvError::Lagged(_))) => self.sync().await,
                Step::Event(Err(broadcast::error::RecvError::Closed)) => {
                    self.finish_own(Err(closed()));
                    return;
                }
            };
            if let Err(error) = result {
                self.fail(error).await;
            }
            if let Some(error) = self.abort.take() {
                self.abort_own(Err(error)).await;
            }
        }
    }

    async fn reconnect(&mut self, runtime: RuntimeHandle) -> Result<()> {
        let interrupted = match self.drain().await {
            Err(error) => error,
            Ok(()) => closed(),
        };
        let settled = self.end(true, Err(interrupted), true);
        self.abort = None;
        self.events = runtime.subscribe_session(&self.render.session_id);
        self.runtime = runtime;
        self.render.reset_sequence();
        settled.and(self.sync().await)
    }

    async fn fail(&mut self, error: Error) {
        if self.own.is_some() {
            let error = if self.previous.is_some() && self.render.needs_sync {
                match self.sync().await {
                    Ok(()) => return,
                    Err(error) => error,
                }
            } else {
                error
            };
            self.abort_own(Err(error)).await;
        } else {
            tracing::warn!(%error, session_id = %self.render.session_id, "Could not forward ACP session updates");
        }
    }

    async fn start(&mut self, start: Start) {
        let Start {
            runtime,
            task,
            model,
            token,
            done,
        } = start;
        if let RuntimeStartupState::Failed(message) = runtime.startup_status() {
            let _ = done.send(Err(error::internal(message)));
            return;
        }
        if token.is_cancelled() {
            let _ = done.send(Ok(acp::PromptResponse::new(acp::StopReason::Cancelled)));
            return;
        }
        let mut current = self.drain().await;
        if current.is_ok()
            && (self.render.needs_sync
                || self.previous.is_some()
                || (self.own.is_none() && !self.sent.is_empty()))
        {
            current = self.sync().await;
        }
        if let Err(error) = current {
            let _ = done.send(Err(error));
            return;
        }
        let steerable = self
            .own
            .as_ref()
            .map(|own| matches!(own.work, Work::Turn { .. }));
        let started = match (task, steerable) {
            (Task::Message(message), None) if self.sent.is_empty() => {
                self.begin_turn(message, model, &token).await
            }
            (Task::Message(message), None | Some(true)) => self.steer(message, model, &token).await,
            (Task::Compact, None) if !self.sent.is_empty() => Err(error::invalid(
                "Cannot compact while earlier messages are waiting. Send another message to continue them",
            )),
            (Task::Compact, None) => {
                let (runtime, id) = (self.runtime.clone(), self.render.session_id.clone());
                Ok(Work::Compaction(Box::pin(async move {
                    runtime
                        .compact_session(id, model.model, model.provider, model.options)
                        .await
                })))
            }
            (Task::Compact, Some(_)) | (Task::Message(_), Some(false)) => {
                Err(error::invalid("A prompt is already active in this session"))
            }
        };
        match started {
            Ok(work) => {
                let new_turn = matches!(work, Work::Turn { started: false, .. });
                let previous = self.own.replace(Own {
                    work,
                    token,
                    done,
                    forced: None,
                });
                self.previous = previous.map(|own| own.done);
                if self.previous.is_none() {
                    self.render.usage.begin_turn();
                } else if !new_turn {
                    self.finish_previous(Ok(acp::StopReason::EndTurn));
                }
            }
            Err(_) if token.is_cancelled() => {
                let _ = done.send(Ok(acp::PromptResponse::new(acp::StopReason::Cancelled)));
            }
            Err(error) => {
                let _ = done.send(Err(error));
            }
        }
    }

    async fn begin_turn(
        &mut self,
        message: MessageContent,
        model: Model,
        token: &CancellationToken,
    ) -> Result<Work> {
        let started = self
            .runtime
            .start_content_cancellable(
                self.render.session_id.clone(),
                message.clone(),
                model.model.clone(),
                model.provider.clone(),
                model.options.clone(),
                token.clone(),
            )
            .await;
        let stream = match started {
            Ok(stream) => stream,
            Err(error)
                if error.kind == RuntimeErrorKind::Conflict
                    && queue_stopped(&self.runtime, &self.render.session_id).await? =>
            {
                return self.steer(message, model, token).await;
            }
            Err(error) => return Err(error::runtime(error)),
        };
        self.sent.push(message);
        Ok(Work::Turn {
            stream,
            started: false,
        })
    }

    async fn steer(
        &mut self,
        message: MessageContent,
        model: Model,
        token: &CancellationToken,
    ) -> Result<Work> {
        let outcome = self
            .runtime
            .send_content_cancellable(
                self.render.session_id.clone(),
                message.clone(),
                model.model,
                model.provider,
                model.options,
                token.clone(),
            )
            .await
            .map_err(error::runtime)?;
        self.sent.push(message);
        Ok(match outcome {
            SubmitMessageOutcome::Queued { .. } => Work::Turn {
                stream: String::new(),
                started: true,
            },
            SubmitMessageOutcome::Started { message_id } => Work::Turn {
                stream: message_id,
                started: false,
            },
        })
    }

    async fn compacted(&mut self, result: RuntimeResult<bool>) -> Result<()> {
        if let Err(error) = self.drain().await {
            self.finish_own(Err(error));
            return Ok(());
        }
        let result = match result {
            Ok(true) => Ok(acp::StopReason::EndTurn),
            Ok(false) => self
                .render
                .reply("Nothing to compact yet.")
                .map(|()| acp::StopReason::EndTurn),
            Err(error) => Err(error::runtime(error)),
        };
        self.finish_own(result);
        Ok(())
    }

    fn respond(&mut self, done: PromptDone, result: Result<acp::StopReason>) {
        let response =
            result.map(|reason| acp::PromptResponse::new(reason).usage(self.render.usage.turn()));
        self.render.usage.end_turn();
        let _ = done.send(response);
    }

    fn finish_previous(&mut self, result: Result<acp::StopReason>) {
        if let Some(done) = self.previous.take() {
            self.respond(done, result);
            self.render.usage.begin_turn();
        }
    }

    fn finish_own(&mut self, result: Result<acp::StopReason>) {
        if !self.render.needs_sync {
            self.sent = Vec::new();
        }
        self.finish_previous(Ok(acp::StopReason::EndTurn));
        if let Some(own) = self.own.take() {
            self.respond(own.done, own.forced.unwrap_or(result));
        }
    }

    async fn abort_own(&mut self, result: Result<acp::StopReason>) {
        let Some(own) = &mut self.own else {
            return;
        };
        own.forced = Some(result);
        self.permission = None;
        let cancelled = async {
            self.drain().await?;
            if self.own.is_some() {
                let session_id = self.render.session_id.clone();
                let cancelled = if self.sent.is_empty() {
                    self.runtime.cancel_stream(session_id).await
                } else {
                    self.runtime.cancel_turn(session_id).await
                };
                cancelled.map_err(error::runtime)?;
                self.drain().await?;
                self.render
                    .settle_compaction(acp::CompactionStatus::Cancelled)?;
            }
            Ok::<_, Error>(())
        }
        .await;
        if let Err(error) = cancelled {
            tracing::warn!(%error, session_id = %self.render.session_id, "Could not cancel the ACP prompt's turn");
        }
        self.finish_own(Ok(acp::StopReason::Cancelled));
    }

    async fn drain(&mut self) -> Result<()> {
        loop {
            match self.events.try_recv() {
                Ok(event) => self.event(event).await?,
                Err(broadcast::error::TryRecvError::Lagged(_)) => self.sync().await?,
                Err(broadcast::error::TryRecvError::Empty) => return Ok(()),
                Err(broadcast::error::TryRecvError::Closed) => return Err(closed()),
            }
        }
    }

    async fn event(&mut self, event: RuntimeEvent) -> Result<()> {
        if let Event::ServiceError { error } = &event.event {
            if matches!(
                self.runtime.startup_status(),
                RuntimeStartupState::Failed(_)
            ) {
                return self.end(true, Err(error::runtime(error.clone())), true);
            }
            if self.own.is_some() {
                self.abort = Some(error::runtime(error.clone()));
            }
            return Ok(());
        }
        if !self.render.accepts(&event) {
            return Ok(());
        }
        if let Some(Own {
            work: Work::Turn { stream, started },
            ..
        }) = &mut self.own
            && !*started
        {
            *started = matches!(
                &event.event,
                Event::StreamStart { message_id, .. } if message_id == stream
            );
        }
        let own = matches!(
            &self.own,
            Some(Own {
                work: Work::Turn { started: true, .. },
                ..
            })
        );
        match event.event {
            Event::TurnCompleted { .. } => {
                self.render.finish_stream(None);
                self.end(own, Ok(acp::StopReason::EndTurn), false)
            }
            Event::StreamCancelled { message_id, .. } => {
                self.render.finish_stream(Some(&message_id));
                self.end(own, Ok(acp::StopReason::Cancelled), false)
            }
            Event::StreamError {
                message_id, error, ..
            } => {
                self.render.finish_stream(Some(&message_id));
                self.end(own, Err(error::internal(error)), false)
            }
            Event::ContinuationFailed { error, .. } => {
                self.render.finish_stream(None);
                let stopped = own
                    && !self.sent.is_empty()
                    && queue_stopped(&self.runtime, &self.render.session_id).await?;
                self.end(own, Err(error::internal(error)), stopped)
            }
            Event::SessionError { error, .. } => {
                if !own {
                    return Ok(());
                }
                let error = error::runtime(error);
                if !self.sent.is_empty()
                    && queue_stopped(&self.runtime, &self.render.session_id).await?
                {
                    return self.end(own, Err(error), true);
                }
                self.abort = Some(error);
                Ok(())
            }
            Event::HistoryUpdated { .. } => self.sync().await,
            Event::StreamStart { .. } if own && self.previous.is_some() => self.sync().await,
            Event::StreamStart { .. }
            | Event::SessionStateChanged {
                is_running: false, ..
            } if self.render.needs_sync => self.sync().await,
            Event::StreamStart { .. } if !own => {
                self.config_refresh.request();
                Ok(())
            }
            Event::ScriptApprovalRequested { script, .. } => self.request(script),
            Event::MessageUpserted { ref message, .. }
                if matches!(message.content, ConversationItem::User { .. }) =>
            {
                if self.render.needs_sync {
                    return self.sync().await;
                }
                self.render
                    .user(&self.runtime, message, &mut self.sent)
                    .await
            }
            event @ (Event::ScriptStarted { .. } | Event::ScriptResultReady { .. }) => {
                if let Event::ScriptStarted { call_id, .. }
                | Event::ScriptResultReady { call_id, .. } = &event
                    && self
                        .permission
                        .as_ref()
                        .is_some_and(|permission| &permission.call_id == call_id)
                {
                    self.permission = None;
                }
                self.render.event(&self.runtime, event).await
            }
            event @ (Event::ScriptPrepared { .. }
            | Event::ScriptOutputTail { .. }
            | Event::RequestUsageUpdated { .. }
            | Event::TurnTimingChanged { .. }
            | Event::ConfigLoaded
            | Event::ModelsUpdated
            | Event::ServiceError { .. }
            | Event::StreamStart { .. }
            | Event::ItemStarted { .. }
            | Event::ItemDelta { .. }
            | Event::ReasoningDelta { .. }
            | Event::StreamComplete { .. }
            | Event::ProviderRetryScheduled { .. }
            | Event::StreamRestarted { .. }
            | Event::ContextStateChanged { .. }
            | Event::ContextCompactionChanged { .. }
            | Event::SessionStateChanged { .. }
            | Event::MessageUpserted { .. }
            | Event::MessagesRemoved { .. }
            | Event::ProviderAuthUpdated { .. }
            | Event::McpAuthUpdated { .. }) => self.render.event(&self.runtime, event).await,
        }
    }

    /// `stopped` is whether the runtime leaves the messages still queued alone.
    fn end(&mut self, own: bool, result: Result<acp::StopReason>, stopped: bool) -> Result<()> {
        self.permission = None;
        let (retry, compaction) = match &result {
            Ok(acp::StopReason::Cancelled) => (
                acp::ToolCallStatus::Failed,
                acp::CompactionStatus::Cancelled,
            ),
            Ok(_) => (
                acp::ToolCallStatus::Completed,
                acp::CompactionStatus::Completed,
            ),
            Err(_) => (acp::ToolCallStatus::Failed, acp::CompactionStatus::Failed),
        };
        let settled = self
            .render
            .settle_retry(retry)
            .and(self.render.settle_compaction(compaction));
        if !own {
            self.finish_previous(result);
            return settled;
        }
        if self.sent.is_empty() {
            self.finish_own(result);
            return settled;
        }
        if stopped {
            let sent = std::mem::take(&mut self.sent);
            self.finish_own(result);
            self.sent = sent;
            return settled;
        }
        match result {
            Ok(_) => settled,
            Err(error) => settled.and(
                self.render
                    .notice(acp::NoticeSeverity::Error, error.message),
            ),
        }
    }

    async fn sync(&mut self) -> Result<()> {
        self.render.needs_sync = true;
        let snapshot = snapshot(&self.runtime, &self.render.session_id).await?;
        self.apply(snapshot).await
    }

    async fn apply(&mut self, mut snapshot: SessionSnapshot) -> Result<()> {
        self.config_refresh.request();
        if self.previous.is_some()
            && let Some(Own {
                work: Work::Turn { stream, .. },
                ..
            }) = &self.own
        {
            let reply =
                Ulid::from_string(stream).map_err(|error| error::internal(error.to_string()))?;
            self.render.usage.restore_before(&snapshot.requests, reply);
            self.finish_previous(Ok(acp::StopReason::EndTurn));
        }
        self.render
            .sync(&self.runtime, &mut snapshot, &mut self.sent)
            .await?;
        if snapshot.queued_messages == 0 {
            self.sent = Vec::new();
        }
        match (&snapshot.pending_script, &self.permission) {
            (Some(script), Some(permission)) if permission.execution_id == script.execution_id => {}
            (Some(script), _) => self.request(script.clone())?,
            (None, _) => self.permission = None,
        }
        let Some(Own {
            work: Work::Turn { started, .. },
            ..
        }) = &mut self.own
        else {
            return Ok(());
        };
        *started = true;
        if snapshot.session.is_running {
            return Ok(());
        }
        let result = match snapshot.turn_outcome {
            Some(TurnOutcome::Failed { error }) => Err(error::runtime(error)),
            Some(TurnOutcome::Cancelled) => Ok(acp::StopReason::Cancelled),
            Some(TurnOutcome::Completed) | None => Ok(acp::StopReason::EndTurn),
        };
        self.end(true, result, true)
    }

    fn request(&mut self, script: PendingScriptInfo) -> Result<()> {
        if self
            .permission
            .as_ref()
            .is_some_and(|permission| permission.execution_id == script.execution_id)
        {
            return Ok(());
        }
        self.render
            .announce(script.call_id.clone(), script.source.clone())?;
        let call = acp::ToolCallUpdate::new(
            script.call_id.clone(),
            acp::ToolCallUpdateFields::new()
                .title(format!(
                    "Allow Nushell capabilities: {}",
                    script.capability_additions.join(", ")
                ))
                .kind(acp::ToolKind::Execute)
                .raw_input(content::script_input(script.source)),
        );
        let request = acp::RequestPermissionRequest::new(
            self.render.id.clone(),
            call,
            vec![
                acp::PermissionOption::new(
                    "allow",
                    "Allow once",
                    acp::PermissionOptionKind::AllowOnce,
                ),
                acp::PermissionOption::new("deny", "Reject", acp::PermissionOptionKind::RejectOnce),
            ],
        );
        let response = self.render.connection.send_request(request).block_task();
        self.permission = Some(Permission {
            execution_id: script.execution_id,
            call_id: script.call_id,
            response: Some(Box::pin(response)),
        });
        Ok(())
    }

    async fn answer(&mut self, response: Result<acp::RequestPermissionResponse>) -> Result<()> {
        let Some(permission) = &mut self.permission else {
            return Ok(());
        };
        permission.response = None;
        let execution_id = permission.execution_id.clone();
        let session_id = self.render.session_id.clone();
        let decision = match response?.outcome {
            acp::RequestPermissionOutcome::Selected(selected)
                if selected.option_id.0.as_ref() == "allow" =>
            {
                self.runtime.approve_script(session_id, execution_id).await
            }
            acp::RequestPermissionOutcome::Selected(selected)
                if selected.option_id.0.as_ref() == "deny" =>
            {
                self.runtime.deny_script(session_id, execution_id).await
            }
            acp::RequestPermissionOutcome::Cancelled => {
                if let Some(own) = &self.own {
                    own.token.cancel();
                    return Ok(());
                }
                self.runtime.deny_script(session_id, execution_id).await
            }
            acp::RequestPermissionOutcome::Selected(_) | _ => {
                return Err(error::invalid("Unknown permission option"));
            }
        };
        match decision {
            Ok(()) => {
                self.permission = None;
                Ok(())
            }
            Err(error)
                if matches!(
                    error.kind,
                    RuntimeErrorKind::NotFound | RuntimeErrorKind::Conflict
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error::runtime(error)),
        }
    }
}

async fn snapshot(runtime: &RuntimeHandle, id: &SessionId) -> Result<SessionSnapshot> {
    runtime
        .get_session_snapshot(id.clone())
        .await
        .map_err(error::runtime)
}

async fn queue_stopped(runtime: &RuntimeHandle, id: &SessionId) -> Result<bool> {
    let snapshot = snapshot(runtime, id).await?;
    Ok(snapshot.queued_messages > 0 && !snapshot.session.is_running)
}

fn closed() -> Error {
    error::internal("Runtime event stream interrupted: closed")
}

async fn progress(own: Option<&mut Own>) -> Step {
    let Some(own) = own.filter(|own| own.forced.is_none()) else {
        return std::future::pending().await;
    };
    match &mut own.work {
        Work::Turn { .. } => {
            own.token.cancelled().await;
            Step::Cancel
        }
        Work::Compaction(compaction) => tokio::select! {
            biased;
            () = own.token.cancelled() => Step::Cancel,
            result = compaction => Step::Compacted(result),
        },
    }
}

async fn answered(permission: Option<&mut Permission>) -> Result<acp::RequestPermissionResponse> {
    match permission.and_then(|permission| permission.response.as_mut()) {
        Some(response) => response.as_mut().await,
        None => std::future::pending().await,
    }
}
