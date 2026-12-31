use std::collections::{BTreeMap, HashSet};

use agent_client_protocol::{Result, v1::schema as acp};
use kraai_runtime::{ContextCompactionState, Event, RuntimeEvent, RuntimeHandle, SessionSnapshot};
use kraai_types::{
    AssistantItem, ConversationItem, Message, MessageContent, MessageId, MessageStatus, ScriptCall,
};

use crate::content;
use crate::transport::Connection;
use crate::usage::Usage;

const DISCARDED: &str = "The partial response was discarded";

#[derive(Default)]
struct Streamed {
    message_id: String,
    texts: BTreeMap<usize, String>,
    shown: bool,
}

impl Streamed {
    fn record(&mut self, index: usize, text: &str) {
        self.texts.entry(index).or_default().push_str(text);
        self.shown |= !text.is_empty();
    }

    fn text(&self, message_id: &str, index: usize) -> &str {
        if self.message_id != message_id {
            return "";
        }
        self.texts.get(&index).map_or("", String::as_str)
    }

    fn continues_in(&self, message_id: &str, items: &[AssistantItem]) -> bool {
        if self.message_id != message_id {
            return true;
        }
        let Some((last, tail)) = self.texts.last_key_value() else {
            return true;
        };
        let text = |index: usize| match items.get(index) {
            Some(AssistantItem::Text { text, .. }) => Some(text.as_str()),
            Some(AssistantItem::ScriptCall(_) | AssistantItem::Reasoning { .. }) | None => None,
        };
        text(*last).is_some_and(|text| text.starts_with(tail.as_str()))
            && (0..*last).all(|index| text(index) == self.texts.get(&index).map(String::as_str))
    }
}

pub(crate) struct Renderer {
    pub(crate) id: acp::SessionId,
    pub(crate) session_id: kraai_types::SessionId,
    pub(crate) connection: Connection,
    streamed: Streamed,
    rendered: HashSet<String>,
    announced: HashSet<String>,
    open: HashSet<String>,
    settled: HashSet<MessageId>,
    covered: u64,
    pub(crate) needs_sync: bool,
    retry: Option<String>,
    compaction: Option<String>,
    pub(crate) usage: Usage,
}

impl Renderer {
    pub(crate) fn new(
        session_id: kraai_types::SessionId,
        connection: Connection,
        covered: u64,
    ) -> Self {
        Self {
            id: acp::SessionId::new(session_id.to_string()),
            session_id,
            connection,
            streamed: Streamed::default(),
            rendered: HashSet::new(),
            announced: HashSet::new(),
            open: HashSet::new(),
            settled: HashSet::new(),
            covered,
            needs_sync: false,
            retry: None,
            compaction: None,
            usage: Usage::default(),
        }
    }

    pub(crate) fn reset_sequence(&mut self) {
        self.covered = 0;
        self.needs_sync = true;
    }

    pub(crate) fn accepts(&self, event: &RuntimeEvent) -> bool {
        event.sequence > self.covered && event.event.session_id() == Some(&self.session_id)
    }

    pub(crate) fn absorb(&mut self, message: &Message) {
        let id = message.id.as_str();
        let streaming = matches!(message.status, MessageStatus::Streaming { .. });
        match &message.content {
            ConversationItem::Assistant { items } => {
                for (index, item) in items.iter().enumerate() {
                    match item {
                        AssistantItem::Text { text, .. } => {
                            if streaming {
                                self.stream(id).record(index, text);
                            }
                        }
                        AssistantItem::ScriptCall(ScriptCall { call_id, .. }) => {
                            if streaming {
                                self.stream(id).shown = true;
                            }
                            self.announced.insert(call_id.to_string());
                            self.open.insert(call_id.to_string());
                        }
                        AssistantItem::Reasoning { .. } => {}
                    }
                }
            }
            ConversationItem::ScriptResult { call_id, .. } => {
                self.announced.insert(call_id.to_string());
                self.open.remove(call_id.as_str());
            }
            ConversationItem::FileContext { .. }
            | ConversationItem::Compaction { .. }
            | ConversationItem::System { .. }
            | ConversationItem::User { .. } => {}
        }
        self.settle(message);
    }

    fn settle(&mut self, message: &Message) {
        if !matches!(message.status, MessageStatus::Streaming { .. }) {
            self.settled.insert(message.id.clone());
            self.forget_stream(message.id.as_str());
        }
    }

    fn forget_stream(&mut self, id: &str) {
        self.rendered.remove(id);
        if self.streamed.message_id == id {
            self.streamed = Streamed::default();
        }
    }

    pub(crate) fn finish_stream(&mut self, message_id: Option<&str>) {
        if self.needs_sync || message_id.is_some_and(|id| id != self.streamed.message_id) {
            return;
        }
        let previous = std::mem::take(&mut self.streamed);
        if !previous.texts.is_empty() {
            self.rendered.insert(previous.message_id);
        }
    }

    #[cfg(test)]
    pub(crate) fn buffered_text_capacity(&self) -> usize {
        self.streamed.texts.values().map(String::capacity).sum()
    }

    fn stream(&mut self, message_id: &str) -> &mut Streamed {
        if self.streamed.message_id != message_id {
            self.finish_stream(None);
            self.streamed.message_id = message_id.to_string();
        }
        &mut self.streamed
    }

    fn restart(&mut self, message_id: &str, reason: &str) -> Result<()> {
        if self.streamed.message_id != message_id {
            return Ok(());
        }
        if self.streamed.shown {
            self.notice(
                acp::NoticeSeverity::Warning,
                format!("{reason}; retrying the response."),
            )?;
        }
        self.streamed = Streamed::default();
        Ok(())
    }

    pub(crate) async fn user(
        &mut self,
        runtime: &RuntimeHandle,
        message: &Message,
        own: &mut Vec<MessageContent>,
    ) -> Result<()> {
        let ConversationItem::User { content } = &message.content else {
            return Ok(());
        };
        if self.settled.contains(&message.id) {
            return Ok(());
        }
        if let Some(index) = own.iter().position(|sent| sent == content) {
            own.remove(index);
        } else {
            for block in content::blocks(runtime, content).await? {
                self.update(acp::SessionUpdate::UserMessageChunk(
                    acp::ContentChunk::new(block)
                        .message_id(acp::MessageId::new(message.id.to_string())),
                ))?;
            }
        }
        self.settled.insert(message.id.clone());
        Ok(())
    }

    fn update(&mut self, update: acp::SessionUpdate) -> Result<()> {
        self.connection
            .send_notification(acp::SessionNotification::new(self.id.clone(), update))
    }

    fn text(&mut self, message_id: &str, text: String) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.settle_retry(acp::ToolCallStatus::Completed)?;
        self.update(acp::SessionUpdate::AgentMessageChunk(
            acp::ContentChunk::new(content::text(text)).message_id(acp::MessageId::new(message_id)),
        ))
    }

    pub(crate) fn reply(&mut self, text: &str) -> Result<()> {
        self.update(acp::SessionUpdate::AgentMessageChunk(
            acp::ContentChunk::new(content::text(text)),
        ))
    }

    fn item_text(&mut self, message_id: &str, index: usize, text: &str) -> Result<()> {
        let stream = self.stream(message_id);
        let paragraph =
            stream.shown && !text.is_empty() && stream.text(message_id, index).is_empty();
        let chunk = if paragraph {
            format!("\n\n{text}")
        } else {
            text.to_string()
        };
        self.text(message_id, chunk)?;
        self.streamed.record(index, text);
        Ok(())
    }

    pub(crate) fn notice(
        &mut self,
        severity: acp::NoticeSeverity,
        notice: impl Into<String>,
    ) -> Result<()> {
        self.settle_retry(acp::ToolCallStatus::Completed)?;
        self.update(if self.connection.client.notices {
            acp::SessionUpdate::Notice(acp::Notice::new(severity, notice))
        } else {
            acp::SessionUpdate::ToolCall(content::notice(notice.into()))
        })
    }

    fn compaction(&mut self, id: String, state: ContextCompactionState) -> Result<()> {
        if !self.connection.client.compaction {
            return match state {
                ContextCompactionState::Running => self.notice(
                    acp::NoticeSeverity::Info,
                    "Compacting conversation context.",
                ),
                ContextCompactionState::Completed => {
                    self.notice(acp::NoticeSeverity::Info, "Conversation context compacted.")
                }
                ContextCompactionState::Failed { .. } => self.notice(
                    acp::NoticeSeverity::Error,
                    "Conversation context compaction failed.",
                ),
                ContextCompactionState::Cancelled => self.notice(
                    acp::NoticeSeverity::Info,
                    "Conversation context compaction cancelled.",
                ),
            };
        }
        self.compaction = matches!(state, ContextCompactionState::Running).then(|| id.clone());
        self.update(acp::SessionUpdate::CompactionUpdate(match state {
            ContextCompactionState::Running => {
                acp::CompactionUpdate::new(id, acp::CompactionStatus::InProgress)
            }
            ContextCompactionState::Completed => {
                acp::CompactionUpdate::new(id, acp::CompactionStatus::Completed)
            }
            ContextCompactionState::Failed { error } => {
                acp::CompactionUpdate::new(id, acp::CompactionStatus::Failed).error(error)
            }
            ContextCompactionState::Cancelled => {
                acp::CompactionUpdate::new(id, acp::CompactionStatus::Cancelled)
            }
        }))
    }

    pub(crate) fn settle_compaction(&mut self, status: acp::CompactionStatus) -> Result<()> {
        let Some(id) = self.compaction.take() else {
            return Ok(());
        };
        self.update(acp::SessionUpdate::CompactionUpdate(
            acp::CompactionUpdate::new(id, status),
        ))
    }

    pub(crate) fn send_usage(&mut self, usage: Option<acp::UsageUpdate>) -> Result<()> {
        match usage {
            Some(usage) => self.update(acp::SessionUpdate::UsageUpdate(usage)),
            None => Ok(()),
        }
    }

    async fn refresh_usage(&mut self, runtime: &RuntimeHandle) -> Result<()> {
        match runtime
            .get_session_context_usage(self.session_id.clone())
            .await
        {
            Ok(context) => {
                let usage = self.usage.context(context);
                self.send_usage(usage)
            }
            Err(error) => {
                tracing::warn!(%error, session_id = %self.session_id, "Could not refresh ACP context usage");
                Ok(())
            }
        }
    }

    fn retry(&mut self, title: String) -> Result<()> {
        match &self.retry {
            Some(id) => self.update(acp::SessionUpdate::ToolCallUpdate(
                acp::ToolCallUpdate::new(id.clone(), acp::ToolCallUpdateFields::new().title(title)),
            )),
            None => {
                let call = content::retry(title);
                self.retry = Some(call.tool_call_id.to_string());
                self.update(acp::SessionUpdate::ToolCall(call))
            }
        }
    }

    pub(crate) fn settle_retry(&mut self, status: acp::ToolCallStatus) -> Result<()> {
        let Some(id) = self.retry.take() else {
            return Ok(());
        };
        self.update(acp::SessionUpdate::ToolCallUpdate(
            acp::ToolCallUpdate::new(id, acp::ToolCallUpdateFields::new().status(status)),
        ))
    }

    pub(crate) fn announce(&mut self, call_id: String, input: String) -> Result<()> {
        if !self.announced.insert(call_id.clone()) {
            return Ok(());
        }
        self.settle_retry(acp::ToolCallStatus::Completed)?;
        self.open.insert(call_id.clone());
        self.update(acp::SessionUpdate::ToolCall(content::script_call(
            call_id, input,
        )))
    }

    async fn result(
        &mut self,
        runtime: &RuntimeHandle,
        call_id: String,
        output: &kraai_types::MessageContent,
        outcome: kraai_execution_types::ScriptExecutionOutcome,
    ) -> Result<()> {
        if self.open.contains(&call_id) || !self.announced.contains(&call_id) {
            self.update(content::tool_result(runtime, call_id.clone(), output, outcome).await?)?;
            self.open.remove(&call_id);
            self.announced.insert(call_id);
        }
        Ok(())
    }

    pub(crate) async fn event(&mut self, runtime: &RuntimeHandle, event: Event) -> Result<()> {
        match event {
            Event::ItemStarted { .. } | Event::ItemDelta { .. } if self.needs_sync => {}
            Event::ItemStarted {
                message_id,
                item_index,
                item,
                ..
            } => match item {
                AssistantItem::Text { text, .. } => {
                    self.item_text(&message_id, item_index, &text)?;
                }
                AssistantItem::ScriptCall(_) => {
                    self.stream(&message_id).shown = true;
                }
                AssistantItem::Reasoning { .. } => {}
            },
            Event::ItemDelta {
                message_id,
                item_index,
                delta,
                ..
            } => self.item_text(&message_id, item_index, &delta)?,
            Event::ReasoningDelta {
                message_id, delta, ..
            } => {
                self.settle_retry(acp::ToolCallStatus::Completed)?;
                self.update(acp::SessionUpdate::AgentThoughtChunk(
                    acp::ContentChunk::new(content::text(delta))
                        .message_id(acp::MessageId::new(message_id)),
                ))?;
            }
            Event::StreamRestarted {
                message_id, reason, ..
            } => self.restart(&message_id, &reason)?,
            Event::ContextStateChanged { notifications, .. } => {
                for notification in notifications {
                    self.notice(acp::NoticeSeverity::Info, notification)?;
                }
            }
            Event::ContextCompactionChanged {
                compaction_id,
                state,
                ..
            } => {
                let ended = !matches!(state, ContextCompactionState::Running);
                self.compaction(compaction_id, state)?;
                if ended {
                    self.refresh_usage(runtime).await?;
                }
            }
            Event::RequestUsageUpdated { request, .. } => self.usage.record(*request),
            Event::StreamComplete { message_id, .. } => self.finish_stream(Some(&message_id)),
            Event::MessageUpserted { message, .. } => {
                if !matches!(message.status, MessageStatus::Streaming { .. }) {
                    self.finish_stream(Some(message.id.as_str()));
                }
                let usage = self.usage.message(&message);
                self.send_usage(usage)?;
            }
            Event::MessagesRemoved { message_ids, .. } => {
                for id in message_ids {
                    self.settled.remove(&id);
                    self.forget_stream(id.as_str());
                }
                self.refresh_usage(runtime).await?;
            }
            Event::ProviderRetryScheduled {
                retry_number,
                delay_seconds,
                reason,
                ..
            } => self.retry(format!(
                "{reason}, retrying in {delay_seconds} s (retry {retry_number})"
            ))?,
            Event::ScriptPrepared {
                call_id, source, ..
            } => {
                self.announce(call_id, source)?;
            }
            Event::ScriptStarted { call_id, .. } => {
                self.update(acp::SessionUpdate::ToolCallUpdate(
                    acp::ToolCallUpdate::new(
                        call_id,
                        acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::InProgress),
                    ),
                ))?;
            }
            Event::ScriptResultReady {
                call_id,
                output,
                outcome,
                ..
            } => {
                self.result(runtime, call_id, &output, outcome).await?;
            }
            Event::ScriptOutputTail { call_id, lines, .. } => {
                if self.open.contains(&call_id) {
                    let text = lines
                        .iter()
                        .map(|line| line.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    self.update(acp::SessionUpdate::ToolCallUpdate(
                        acp::ToolCallUpdate::new(
                            call_id,
                            acp::ToolCallUpdateFields::new().content(vec![
                                acp::ToolCallContent::Content(acp::Content::new(content::text(
                                    text,
                                ))),
                            ]),
                        ),
                    ))?;
                }
            }
            Event::TurnCompleted { .. }
            | Event::TurnTimingChanged { .. }
            | Event::ConfigLoaded
            | Event::ModelsUpdated
            | Event::ServiceError { .. }
            | Event::SessionError { .. }
            | Event::StreamStart { .. }
            | Event::StreamError { .. }
            | Event::StreamCancelled { .. }
            | Event::ScriptApprovalRequested { .. }
            | Event::ContinuationFailed { .. }
            | Event::SessionStateChanged { .. }
            | Event::HistoryUpdated { .. }
            | Event::ProviderAuthUpdated { .. }
            | Event::McpAuthUpdated { .. } => {}
        }
        Ok(())
    }

    pub(crate) async fn sync(
        &mut self,
        runtime: &RuntimeHandle,
        snapshot: &mut SessionSnapshot,
        own: &mut Vec<MessageContent>,
    ) -> Result<()> {
        self.needs_sync = true;
        let messages = crate::history::read(runtime, snapshot, &self.settled).await?;
        let mut live = std::mem::take(&mut self.streamed);
        for message in &messages {
            if live.message_id == message.id.as_str() {
                self.streamed = std::mem::take(&mut live);
            }
            if let Err(error) = self.replay(runtime, message, own).await {
                if !live.message_id.is_empty() {
                    self.streamed = live;
                }
                return Err(error);
            }
            self.settle(message);
        }
        let usage = self.usage.restore(snapshot);
        self.send_usage(usage)?;
        self.covered = self.covered.max(snapshot.event_sequence);
        self.needs_sync = false;
        Ok(())
    }

    async fn replay(
        &mut self,
        runtime: &RuntimeHandle,
        message: &Message,
        own: &mut Vec<MessageContent>,
    ) -> Result<()> {
        let id = message.id.as_str();
        match &message.content {
            ConversationItem::Assistant { items } => {
                if !self.streamed.continues_in(id, items) {
                    self.restart(id, DISCARDED)?;
                }
                let rendered = self.rendered.contains(id);
                for (index, item) in items.iter().enumerate() {
                    match item {
                        AssistantItem::Text { .. } if rendered => {}
                        AssistantItem::Text { text, .. } => {
                            let sent = self.streamed.text(id, index);
                            let missing = text.strip_prefix(sent).unwrap_or(text);
                            self.item_text(id, index, missing)?;
                        }
                        AssistantItem::ScriptCall(ScriptCall { call_id, input, .. }) => {
                            self.stream(id).shown = true;
                            self.announce(call_id.to_string(), input.clone())?;
                        }
                        AssistantItem::Reasoning { .. } => {}
                    }
                }
            }
            ConversationItem::ScriptResult {
                call_id,
                output,
                outcome,
                ..
            } => {
                self.result(runtime, call_id.to_string(), output, *outcome)
                    .await?;
            }
            ConversationItem::User { .. } => self.user(runtime, message, own).await?,
            ConversationItem::FileContext { .. }
            | ConversationItem::Compaction { .. }
            | ConversationItem::System { .. } => {}
        }
        Ok(())
    }
}
