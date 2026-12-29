use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use kraai_agent::{ContextCompaction, PendingStreamRequest, SavedContext};
use kraai_execution_types::{SandboxCapabilities, ScriptRewrites};
use kraai_provider_core::{
    DEFAULT_HTTP_RETRY_POLICY, ProviderManager, ProviderRequest, ProviderRequestContext,
    ProviderRetryEvent, ProviderStreamEvent, ScriptToolDefinition,
};
use kraai_script_protocol::{InvalidScriptBlock, ProtocolError, ScriptBlock, parse_script_input};
use kraai_types::{ConversationItem, MessageId, ModelId, ProviderId, ScriptCall, SessionId};
use tokio::sync::{RwLock, mpsc};

use super::core::emit_event;
use super::request_usage::RuntimeRetryObserver;
use super::session::{SessionMessage, StreamEvent};
use crate::api::Event;
use crate::handle::RuntimeEventSender;

const MAX_STREAM_REISSUES: u32 = 2;
const MAX_EMPTY_RESPONSE_RETRIES: u32 = 2;
const OVERFLOW_AFTER_COMPACTION: &str =
    "The conversation still exceeds the context window after compaction";
const EMPTY_RESPONSE_NOTICE: &str = "Your previous response was empty. Continue.";
pub(super) const POST_BOUNDARY_DRAIN_YIELD_INTERVAL: usize = 256;

pub(super) struct ScriptInvocation {
    pub(super) block: ScriptBlock,
    pub(super) client_environment: Option<Arc<BTreeMap<String, String>>>,
}

impl std::fmt::Debug for ScriptInvocation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScriptInvocation")
            .field("block", &self.block)
            .finish_non_exhaustive()
    }
}

struct CompletedProtocolBoundary {
    call: ScriptCall,
    script: Option<ScriptInvocation>,
    invalid_script: Option<InvalidScriptBlock>,
    protocol_error: Option<ProtocolError>,
    rewrites: ScriptRewrites,
}

#[derive(Debug)]
pub(super) enum StreamDriveResult {
    Completed(Box<CompletedStreamOutput>),
    FailedToStart { error: String },
    FailedDuringStream { error: String },
    Stopped,
}

#[derive(Debug)]
pub(super) struct CompletedStreamOutput {
    pub(super) call: Option<ScriptCall>,
    pub(super) script: Option<ScriptInvocation>,
    pub(super) invalid_script: Option<InvalidScriptBlock>,
    pub(super) protocol_error: Option<ProtocolError>,
    pub(super) rewrites: ScriptRewrites,
    pub(super) reached_output_limit: bool,
}

pub(super) fn auxiliary_usage_observer(
    event_tx: RuntimeEventSender,
    session_id: SessionId,
    task: super::stream_tasks::SessionTaskToken,
) -> Arc<dyn Fn(kraai_types::RequestUsage) + Send + Sync> {
    Arc::new(move |request| {
        let _task = &task;
        emit_event(
            &event_tx,
            Event::RequestUsageUpdated {
                session_id: session_id.clone(),
                request: Box::new(request),
            },
        );
    })
}

pub(super) struct StreamReader {
    pub(super) session_id: SessionId,
    pub(super) providers: ProviderManager,
    pub(super) agent_manager: Arc<kraai_agent::AgentManager>,
    pub(super) session_store: Arc<kraai_persistence::SqliteSessionStore>,
    pub(super) event_tx: RuntimeEventSender,
    pub(super) barrier: Arc<RwLock<()>>,
    pub(super) auxiliary_usage_task: super::stream_tasks::SessionTaskToken,
    pub(super) mailbox: mpsc::UnboundedSender<SessionMessage>,
    pub(super) generation: u64,
}

struct ResponseRequest {
    message_id: MessageId,
    provider_id: ProviderId,
    model_id: ModelId,
    outgoing: Outgoing,
    context: ProviderRequestContext,
    compaction: Option<ContextCompaction>,
    compacted: bool,
}

impl StreamReader {
    pub(super) async fn drive(self, request: PendingStreamRequest) -> StreamDriveResult {
        let PendingStreamRequest {
            message_id,
            providers: _,
            provider_id,
            model_id,
            provider_request,
            context_notifications: _,
            context_compaction,
            compact_first,
            saved_context,
        } = request;
        let on_auxiliary_usage = auxiliary_usage_observer(
            self.event_tx.clone(),
            self.session_id.clone(),
            self.auxiliary_usage_task.clone(),
        );
        let mut compaction = context_compaction.map(|compaction| {
            compaction
                .observe_usage(self.barrier.clone(), on_auxiliary_usage)
                .with_image_resolver(self.image_resolver())
        });
        let compacted = compact_first && compaction.is_some();
        let mut outgoing = Outgoing {
            request: provider_request,
            saved: Some(saved_context),
        };
        if let Some(compaction) = compaction.take_if(|_| compact_first)
            && let Err(error) = self
                .compact(&compaction, &mut outgoing, &provider_id, &model_id)
                .await
        {
            return StreamDriveResult::FailedToStart { error };
        }
        log_file_contexts(&self.session_id, &message_id, &outgoing.request);
        if let Err(error) = self.record_request_started(&message_id).await {
            return StreamDriveResult::FailedToStart { error };
        }
        let context = ProviderRequestContext::with_retry_observer_and_prompt_cache_key(
            Arc::new(RuntimeRetryObserver {
                session_id: self.session_id.clone(),
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                event_tx: self.event_tx.clone(),
                message_id: message_id.clone(),
                agent_manager: Arc::clone(&self.agent_manager),
                session_state_barrier: Arc::clone(&self.barrier),
            }),
            self.session_id.to_string(),
        )
        .with_image_resolver(self.image_resolver());
        self.read(ResponseRequest {
            message_id,
            provider_id,
            model_id,
            outgoing,
            context,
            compaction,
            compacted,
        })
        .await
    }

    fn image_resolver(&self) -> Arc<super::images::StoredImageResolver> {
        Arc::new(super::images::StoredImageResolver(
            self.agent_manager.image_store(),
        ))
    }

    fn notify(&self, notification: String) {
        emit_event(
            &self.event_tx,
            Event::ContextStateChanged {
                session_id: self.session_id.clone(),
                notifications: vec![notification],
            },
        );
    }

    fn forward(&self, event: StreamEvent) -> bool {
        self.mailbox
            .send(SessionMessage::Stream {
                generation: self.generation,
                event,
            })
            .is_ok()
    }

    async fn compact(
        &self,
        compaction: &ContextCompaction,
        outgoing: &mut Outgoing,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> Result<(), String> {
        self.notify(String::from("Compacting conversation context."));
        match compaction
            .run(&outgoing.request, &self.providers, provider_id, model_id)
            .await
        {
            Ok(outcome) => {
                self.notify(outcome.notification);
                *outgoing = Outgoing {
                    request: outcome.request,
                    saved: outcome.saved,
                };
                Ok(())
            }
            Err(error) => {
                self.notify(String::from("Conversation context compaction failed."));
                Err(format!("{error:#}"))
            }
        }
    }

    async fn record_request_started(&self, message_id: &MessageId) -> Result<(), String> {
        let _state_guard = self.barrier.read().await;
        match self.agent_manager.record_request_started(message_id).await {
            Ok(Some(request)) => {
                emit_event(
                    &self.event_tx,
                    Event::RequestUsageUpdated {
                        session_id: self.session_id.clone(),
                        request: Box::new(request),
                    },
                );
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(error) => Err(format!("{error:#}")),
        }
    }

    async fn read(&self, request: ResponseRequest) -> StreamDriveResult {
        let ResponseRequest {
            message_id,
            provider_id,
            model_id,
            mut outgoing,
            context,
            mut compaction,
            compacted,
        } = request;
        let mut response = ResponseState::default();
        let mut reissues = 0_u32;
        let mut waited = Duration::ZERO;
        let mut waits = 0_u32;
        let mut warned_about_output_limit = false;
        let mut empty_retries = 0_u32;
        let could_compact = compacted || compaction.is_some();
        loop {
            let started = Instant::now();
            let (stream, request_digest) = match self
                .providers
                .generate_reply_stream(
                    provider_id.clone(),
                    &model_id,
                    outgoing.request.clone(),
                    context.clone(),
                )
                .await
            {
                Ok(stream) => {
                    let digest = self
                        .agent_manager
                        .record_request_sent(
                            &self.session_id,
                            &provider_id,
                            &model_id,
                            outgoing.saved.as_ref(),
                            &outgoing.request,
                        )
                        .await;
                    (stream, digest)
                }
                Err(error) => {
                    if kraai_provider_core::is_context_overflow_error(&error)
                        && let Some(compaction) = compaction.take()
                    {
                        match self
                            .restart(
                                None,
                                Some(&compaction),
                                &mut outgoing,
                                &provider_id,
                                &model_id,
                            )
                            .await
                        {
                            Ok(()) => continue,
                            Err(
                                RestartFailure::Ownership(error)
                                | RestartFailure::Compaction(error),
                            ) => return StreamDriveResult::FailedToStart { error },
                            Err(RestartFailure::Stopped) => return StreamDriveResult::Stopped,
                        }
                    }
                    let error = if could_compact
                        && kraai_provider_core::is_context_overflow_error(&error)
                    {
                        format!("{OVERFLOW_AFTER_COMPACTION}: {error:#}")
                    } else {
                        format!(
                            "Provider request {message_id} failed to start after {} ms: {error:#}",
                            started.elapsed().as_millis()
                        )
                    };
                    tracing::error!(request_id = %message_id, provider_id = %provider_id, model_id = %model_id,
                        elapsed_ms = started.elapsed().as_millis(), error = %error,
                        "Provider request failed to start");
                    return StreamDriveResult::FailedToStart { error };
                }
            };
            let end = self
                .read_response(stream, &provider_id, request_digest, &mut response)
                .await;
            if matches!(end, ResponseEnd::Finished | ResponseEnd::Interrupted { .. }) {
                self.settle_calls(&mut response).await;
            }
            match end {
                // A response cut off before it ran a script would leave the turn with nothing done.
                // When the context left in the window set the limit, compacting makes room for
                // a retry. A response with neither a call nor text means the provider dropped the
                // cut off call, so it is retried once with a notice. Otherwise the model sees the cut
                // off call as an invalid call, or the cut off text stands.
                ResponseEnd::Finished
                    if response.reached_output_limit && !response.ran_script() =>
                {
                    let model = match self.providers.get_provider(&provider_id) {
                        Some(provider) => provider.get_model(&model_id).await,
                        None => None,
                    };
                    let context_bound = model.as_ref().is_some_and(|model| {
                        model.output_limited_by_context(outgoing.request.input_tokens())
                    });
                    let compaction = match compaction.take_if(|_| context_bound) {
                        Some(compaction) => Some(compaction),
                        None if !warned_about_output_limit && response.is_empty() => {
                            warned_about_output_limit = true;
                            let limit = model.and_then(|model| {
                                model.output_limit(outgoing.request.input_tokens())
                            });
                            outgoing.request.messages.push(
                                ConversationItem::FileContext {
                                    text: output_limit_notice(limit),
                                }
                                .into(),
                            );
                            None
                        }
                        None if response.is_empty() => {
                            if let Some(result) = self
                                .retry_empty_response(
                                    &mut empty_retries,
                                    &mut outgoing,
                                    &provider_id,
                                    &model_id,
                                )
                                .await
                            {
                                return result;
                            }
                            response = ResponseState::default();
                            continue;
                        }
                        None => return response.finish(),
                    };
                    match self
                        .restart(
                            Some(String::from("The response reached the output token limit")),
                            compaction.as_ref(),
                            &mut outgoing,
                            &provider_id,
                            &model_id,
                        )
                        .await
                    {
                        Ok(()) => response = ResponseState::default(),
                        Err(RestartFailure::Compaction(error)) if response.is_empty() => {
                            return StreamDriveResult::FailedDuringStream { error };
                        }
                        Err(RestartFailure::Compaction(error)) => {
                            tracing::warn!(%error, "Compaction after a cut off response failed; keeping the response");
                            return response.finish();
                        }
                        Err(failure) => return failure.during_stream(),
                    }
                }
                ResponseEnd::Finished if response.is_empty() => {
                    if let Some(result) = self
                        .retry_empty_response(
                            &mut empty_retries,
                            &mut outgoing,
                            &provider_id,
                            &model_id,
                        )
                        .await
                    {
                        return result;
                    }
                    response = ResponseState::default();
                }
                ResponseEnd::Finished => return response.finish(),
                ResponseEnd::Stopped => return StreamDriveResult::Stopped,
                ResponseEnd::Failed(error) => {
                    return StreamDriveResult::FailedDuringStream { error };
                }
                ResponseEnd::Interrupted {
                    error,
                    transient,
                    overflow,
                    retry_after,
                    overloaded,
                } => {
                    let error = format!(
                        "Provider request {message_id} stream failed after {} ms: {error}",
                        started.elapsed().as_millis()
                    );
                    tracing::warn!(request_id = %message_id, provider_id = %provider_id, model_id = %model_id,
                        elapsed_ms = started.elapsed().as_millis(), error = %error,
                        completed_script = response.boundary.is_some(), "Provider stream failed");
                    if response.boundary.is_some() {
                        return response.finish();
                    }
                    let compaction = compaction.take_if(|_| overflow);
                    if compaction.is_none() {
                        if overflow && could_compact {
                            return StreamDriveResult::FailedDuringStream {
                                error: format!("{OVERFLOW_AFTER_COMPACTION}: {error}"),
                            };
                        }
                        match retry_after.filter(|delay| !delay.is_zero()) {
                            Some(delay)
                                if waited.saturating_add(delay)
                                    <= DEFAULT_HTTP_RETRY_POLICY.max_rate_limit_wait =>
                            {
                                waited += delay;
                                waits += 1;
                                if let Some(observer) = context.retry_observer() {
                                    observer.on_retry_scheduled(&ProviderRetryEvent {
                                        operation: "stream",
                                        retry_number: waits,
                                        delay,
                                        reason: String::from(if overloaded {
                                            "Provider overloaded mid-response"
                                        } else {
                                            "Provider rate limited mid-response"
                                        }),
                                    });
                                }
                                tokio::time::sleep(delay).await;
                            }
                            Some(_) => return StreamDriveResult::FailedDuringStream { error },
                            None if !transient || reissues >= MAX_STREAM_REISSUES => {
                                return StreamDriveResult::FailedDuringStream { error };
                            }
                            None => reissues += 1,
                        }
                    }
                    if let Err(failure) = self
                        .restart(
                            Some(error),
                            compaction.as_ref(),
                            &mut outgoing,
                            &provider_id,
                            &model_id,
                        )
                        .await
                    {
                        return failure.during_stream();
                    }
                    response = ResponseState::default();
                }
            }
        }
    }

    async fn retry_empty_response(
        &self,
        retries: &mut u32,
        outgoing: &mut Outgoing,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> Option<StreamDriveResult> {
        if *retries == MAX_EMPTY_RESPONSE_RETRIES {
            return Some(StreamDriveResult::FailedDuringStream {
                error: format!(
                    "The model sent {} empty responses in a row",
                    MAX_EMPTY_RESPONSE_RETRIES + 1
                ),
            });
        }
        if *retries == 0 {
            outgoing.request.messages.push(
                ConversationItem::FileContext {
                    text: String::from(EMPTY_RESPONSE_NOTICE),
                }
                .into(),
            );
        }
        *retries += 1;
        self.restart(
            Some(String::from("The response was empty")),
            None,
            outgoing,
            provider_id,
            model_id,
        )
        .await
        .err()
        .map(RestartFailure::during_stream)
    }

    async fn restart(
        &self,
        reason: Option<String>,
        compaction: Option<&ContextCompaction>,
        outgoing: &mut Outgoing,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> Result<(), RestartFailure> {
        self.ensure_turn_owned()
            .await
            .map_err(RestartFailure::Ownership)?;
        if let Some(compaction) = compaction {
            self.compact(compaction, outgoing, provider_id, model_id)
                .await
                .map_err(RestartFailure::Compaction)?;
        }
        if let Some(reason) = reason
            && !self.forward(StreamEvent::Restart { reason })
        {
            return Err(RestartFailure::Stopped);
        }
        Ok(())
    }

    async fn settle_calls(&self, response: &mut ResponseState) {
        let calls = std::mem::take(&mut response.calls);
        let Some((call, rewrites)) = super::merged_calls::merge_response_calls(calls) else {
            return;
        };
        let profile = self
            .agent_manager
            .script_turn_context(&self.session_id)
            .ok()
            .map(|turn| turn.profile);
        let environment = self.event_tx.client_environment(&self.session_id);
        let call =
            super::bash_habits::rewrite_script_call(call, profile, environment.as_deref()).await;
        response.boundary = Some(protocol_boundary(call, rewrites, environment));
    }

    /// A runtime that lost the session to another instance must not issue model requests for it.
    async fn ensure_turn_owned(&self) -> Result<(), String> {
        match self.session_store.owns_turn(&self.session_id).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "Session {} is owned by another instance; not reissuing the model request",
                self.session_id
            )),
            Err(error) => Err(format!(
                "Could not confirm ownership of session {} before reissuing the model request: {error:#}",
                self.session_id
            )),
        }
    }

    async fn read_response(
        &self,
        stream: BoxStream<'static, color_eyre::Result<ProviderStreamEvent>>,
        provider_id: &ProviderId,
        request_digest: u64,
        response: &mut ResponseState,
    ) -> ResponseEnd {
        let provider_type = match self.providers.provider_type(provider_id) {
            Ok(provider_type) => provider_type,
            Err(error) => return ResponseEnd::Failed(error.to_string()),
        };
        let mut stream = stream.peekable();
        let mut previous_text = None;
        let mut drained_events = 0_usize;
        loop {
            let Some(event) = stream.next().await else {
                return ResponseEnd::Finished;
            };
            let draining = !response.calls.is_empty();
            if draining {
                drained_events = drained_events.saturating_add(1);
                if drained_events.is_multiple_of(POST_BOUNDARY_DRAIN_YIELD_INTERVAL) {
                    tokio::task::yield_now().await;
                }
            }
            let forwarded = match event {
                Err(error) => {
                    return ResponseEnd::Interrupted {
                        transient: kraai_provider_core::is_transient_error(&error),
                        overflow: kraai_provider_core::is_context_overflow_error(&error),
                        retry_after: kraai_provider_core::retry_delay(&error),
                        overloaded: kraai_provider_core::is_overload_error(&error),
                        error: format!("{error:#}"),
                    };
                }
                Ok(ProviderStreamEvent::Compaction { .. }) => {
                    return ResponseEnd::Failed(
                        "Unexpected compaction item in a conversation response".into(),
                    );
                }
                Ok(ProviderStreamEvent::ReasoningDelta { item_id, delta }) => {
                    if draining {
                        continue;
                    }
                    self.forward(StreamEvent::ReasoningDelta { item_id, delta })
                }
                Ok(ProviderStreamEvent::Reasoning { payload }) => {
                    self.forward(StreamEvent::Reasoning {
                        provider_id: provider_id.clone(),
                        provider_type,
                        payload,
                    })
                }
                Ok(ProviderStreamEvent::TextDelta {
                    item_id,
                    phase,
                    mut delta,
                }) => {
                    if draining {
                        tracing::trace!(
                            discarded_bytes = delta.len(),
                            "Discarding text after script protocol boundary"
                        );
                        continue;
                    }
                    if previous_text.as_ref() == Some(&item_id) {
                        append_ready_text(&mut stream, &item_id, phase, &mut delta);
                    } else {
                        previous_text = Some(item_id.clone());
                    }
                    response.answered |= !delta.trim().is_empty();
                    self.forward(StreamEvent::Text {
                        item_id,
                        phase,
                        delta,
                    })
                }
                Ok(ProviderStreamEvent::ScriptCall(call)) => {
                    if !draining
                        && call.arguments_error.is_none()
                        && call.name != ScriptToolDefinition::NAME
                    {
                        return ResponseEnd::Failed(format!(
                            "provider called unexpected tool '{}'",
                            call.name
                        ));
                    }
                    response.calls.push(call);
                    true
                }
                Ok(ProviderStreamEvent::Finished { stop_reason }) => {
                    response.reached_output_limit =
                        stop_reason == kraai_provider_core::StopReason::MaxOutputTokens;
                    true
                }
                Ok(ProviderStreamEvent::Usage(usage)) => {
                    if !self.forward(StreamEvent::Usage {
                        usage,
                        request_digest,
                    }) {
                        return ResponseEnd::Stopped;
                    }
                    if draining {
                        tracing::debug!(
                            drained_events,
                            "Provider usage received after script protocol boundary"
                        );
                        return ResponseEnd::Finished;
                    }
                    true
                }
            };
            if !forwarded {
                return ResponseEnd::Stopped;
            }
        }
    }
}

fn append_ready_text(
    stream: &mut futures::stream::Peekable<
        BoxStream<'static, color_eyre::Result<ProviderStreamEvent>>,
    >,
    item: &str,
    phase: kraai_types::AssistantPhase,
    text: &mut String,
) {
    const MAX_BYTES: usize = 16 * 1024;
    const MAX_CHUNKS: usize = 32;
    for _ in 1..MAX_CHUNKS {
        let Some(remaining) = MAX_BYTES.checked_sub(text.len()) else {
            break;
        };
        let next = std::pin::Pin::new(&mut *stream).next_if(|event| {
            matches!(event, Ok(ProviderStreamEvent::TextDelta { item_id, phase: next_phase, delta })
                if item_id == item && *next_phase == phase && delta.len() <= remaining)
        });
        let Some(Some(Ok(ProviderStreamEvent::TextDelta { delta, .. }))) = next.now_or_never()
        else {
            break;
        };
        text.push_str(&delta);
    }
}

/// The request to send, and the saved context it was built from when its layout can be recorded
/// once it is sent.
struct Outgoing {
    request: ProviderRequest,
    saved: Option<SavedContext>,
}

#[derive(Default)]
struct ResponseState {
    calls: Vec<ScriptCall>,
    boundary: Option<CompletedProtocolBoundary>,
    reached_output_limit: bool,
    answered: bool,
}

impl ResponseState {
    fn ran_script(&self) -> bool {
        self.boundary
            .as_ref()
            .is_some_and(|boundary| boundary.protocol_error.is_none())
    }

    fn is_empty(&self) -> bool {
        self.boundary.is_none() && !self.answered
    }

    fn finish(self) -> StreamDriveResult {
        let (call, script, invalid_script, protocol_error, rewrites) = match self.boundary {
            Some(boundary) => (
                Some(boundary.call),
                boundary.script,
                boundary.invalid_script,
                boundary.protocol_error,
                boundary.rewrites,
            ),
            None => (None, None, None, None, ScriptRewrites::default()),
        };
        StreamDriveResult::Completed(Box::new(CompletedStreamOutput {
            call,
            script,
            invalid_script,
            protocol_error,
            rewrites,
            reached_output_limit: self.reached_output_limit,
        }))
    }
}

enum ResponseEnd {
    Finished,
    Stopped,
    Failed(String),
    Interrupted {
        error: String,
        transient: bool,
        overflow: bool,
        retry_after: Option<Duration>,
        overloaded: bool,
    },
}

enum RestartFailure {
    Ownership(String),
    Compaction(String),
    Stopped,
}

impl RestartFailure {
    fn during_stream(self) -> StreamDriveResult {
        match self {
            Self::Ownership(error) | Self::Compaction(error) => {
                StreamDriveResult::FailedDuringStream { error }
            }
            Self::Stopped => StreamDriveResult::Stopped,
        }
    }
}

fn output_limit_notice(limit: Option<usize>) -> String {
    let limit = limit.map_or_else(String::new, |tokens| format!(" of {tokens} tokens"));
    format!(
        "Your previous response reached the output limit{limit} before its script call finished, so it was discarded. Respond again within that limit, and split a large file edit into several smaller kraai-edit-file calls."
    )
}

fn protocol_boundary(
    call: ScriptCall,
    mut rewrites: ScriptRewrites,
    client_environment: Option<Arc<BTreeMap<String, String>>>,
) -> CompletedProtocolBoundary {
    if let Some(rewrite) = &call.rewrite {
        rewrites.bash.clone_from(&rewrite.changes);
    }
    let parsed = match &call.arguments_error {
        Some(error) => Err(ProtocolError::InvalidToolCall(error.clone())),
        None => parse_script_input(&call.input),
    };
    match parsed {
        Ok(script) => CompletedProtocolBoundary {
            call,
            script: Some(ScriptInvocation {
                block: script,
                client_environment,
            }),
            invalid_script: None,
            protocol_error: None,
            rewrites,
        },
        Err(error) => CompletedProtocolBoundary {
            script: None,
            invalid_script: Some(InvalidScriptBlock {
                input: call.input.clone(),
                source: call.input.as_bytes().to_vec(),
                timeout: None,
                requested_capabilities: SandboxCapabilities::default(),
            }),
            protocol_error: Some(error),
            rewrites,
            call,
        },
    }
}

#[cfg(debug_assertions)]
fn log_file_contexts(session_id: &SessionId, message_id: &MessageId, request: &ProviderRequest) {
    for (position, item) in request.messages.iter().enumerate() {
        if let ConversationItem::FileContext { text } = &**item {
            tracing::info!(
                session_id = %session_id,
                request_id = %message_id,
                position,
                bytes = text.len(),
                "Provider request file context"
            );
        }
    }
}

#[cfg(not(debug_assertions))]
fn log_file_contexts(_: &SessionId, _: &MessageId, _: &ProviderRequest) {}

#[cfg(test)]
mod tests;
