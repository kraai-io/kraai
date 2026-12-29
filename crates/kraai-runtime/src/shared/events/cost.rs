use crate::{ContextCompactionState, McpAuthState, ProviderLoginState};
use kraai_types::{
    AssistantItem, ContentPart, ConversationItem, Message, MessageContent, ModelOptionValue,
};
use serde_json::Value;

use super::{Event, FRAME_COST, Outgoing, Queued, RuntimeEvent};

pub(super) fn queue_cost(message: &Outgoing) -> usize {
    let Outgoing::Event(event) = message else {
        return FRAME_COST;
    };
    event_cost(event)
}

pub(super) fn event_cost(event: &RuntimeEvent) -> usize {
    let payload = match &event.event {
        Event::ItemDelta {
            message_id, delta, ..
        } => message_id.capacity() + delta.capacity(),
        Event::ItemStarted {
            message_id, item, ..
        } => message_id.capacity() + item_cost(item),
        Event::ReasoningDelta {
            message_id,
            item_id,
            delta,
            ..
        } => message_id.capacity() + item_id.capacity() + delta.capacity(),
        Event::StreamStart { message_id, .. }
        | Event::StreamComplete { message_id, .. }
        | Event::StreamCancelled { message_id, .. } => message_id.capacity(),
        Event::TurnTimingChanged { .. }
        | Event::TurnCompleted { .. }
        | Event::SessionStateChanged { .. }
        | Event::HistoryUpdated { .. }
        | Event::ConfigLoaded
        | Event::ModelsUpdated => 0,
        Event::MessageUpserted { message, .. } => message_cost(message),
        Event::MessagesRemoved { message_ids, .. } => vector(message_ids, |id| id.as_str().len()),
        Event::ContextStateChanged { notifications, .. } => vector(notifications, String::capacity),
        Event::ScriptPrepared {
            execution_id,
            call_id,
            source,
            ..
        } => execution_id.capacity() + call_id.capacity() + source.capacity(),
        Event::ScriptApprovalRequested { script, .. } => {
            script.execution_id.capacity()
                + script.call_id.capacity()
                + script.source.capacity()
                + vector(&script.requested_capabilities, String::capacity)
                + vector(&script.capability_additions, String::capacity)
        }
        Event::ScriptOutputTail { call_id, lines, .. } => {
            call_id.capacity() + vector(lines, |line| line.text.capacity())
        }
        Event::ScriptResultReady {
            execution_id,
            call_id,
            output,
            ..
        } => execution_id.capacity() + call_id.capacity() + content_cost(output),
        Event::StreamRestarted {
            message_id, reason, ..
        } => message_id.capacity() + reason.capacity(),
        Event::StreamError {
            message_id, error, ..
        } => message_id.capacity() + error.capacity(),
        Event::ContextCompactionChanged {
            compaction_id,
            state,
            ..
        } => {
            compaction_id.capacity()
                + match state {
                    ContextCompactionState::Failed { error } => error.capacity(),
                    ContextCompactionState::Running
                    | ContextCompactionState::Completed { .. }
                    | ContextCompactionState::Cancelled => 0,
                }
        }
        Event::ContinuationFailed { error, .. } => error.capacity(),
        Event::SessionError { error, .. } | Event::ServiceError { error } => {
            error.message.capacity()
                + vector(&error.violations, |violation| {
                    violation.field.capacity() + violation.message.capacity()
                })
        }
        Event::RequestUsageUpdated { request, .. } => {
            size_of::<kraai_types::RequestUsage>()
                + request.message_id.as_str().len()
                + request.provider_id.as_str().len()
                + request.model_id.as_str().len()
                + usage_cost(request.usage.as_ref())
        }
        Event::ScriptStarted { call_id, .. } => call_id.capacity(),
        Event::ProviderRetryScheduled {
            provider_id,
            model_id,
            operation,
            reason,
            ..
        } => {
            provider_id.capacity() + model_id.capacity() + operation.capacity() + reason.capacity()
        }
        Event::ProviderAuthUpdated { status } => {
            status.provider_type.capacity()
                + status.account.as_ref().map_or(0, String::capacity)
                + status.plan.as_ref().map_or(0, String::capacity)
                + status.error.as_ref().map_or(0, String::capacity)
                + match &status.state {
                    ProviderLoginState::BrowserPending(login) => login.auth_url.capacity(),
                    ProviderLoginState::DeviceCodePending(login) => {
                        login.verification_url.capacity() + login.user_code.capacity()
                    }
                    ProviderLoginState::Authenticated | ProviderLoginState::SignedOut => 0,
                }
        }
        Event::McpAuthUpdated { status } => {
            status.server.capacity()
                + status.error.as_ref().map_or(0, String::capacity)
                + match &status.state {
                    McpAuthState::Pending { auth_url } => auth_url.capacity(),
                    McpAuthState::Unavailable
                    | McpAuthState::SignedOut
                    | McpAuthState::Starting
                    | McpAuthState::Authenticated => 0,
                }
        }
    };
    let session = event.event.session_id().map_or(0, |id| id.as_str().len());
    size_of::<Queued>() + size_of::<RuntimeEvent>() + session + payload
}

fn vector<T>(values: &Vec<T>, heap: impl Fn(&T) -> usize) -> usize {
    values.capacity() * size_of::<T>() + values.iter().map(heap).sum::<usize>()
}

fn content_cost(content: &MessageContent) -> usize {
    vector(&content.0, |part| match part {
        ContentPart::Text { text } => text.capacity(),
        ContentPart::Image { image } => image.id.capacity() + image.mime_type.capacity(),
    })
}

fn usage_cost(usage: Option<&kraai_types::TokenUsage>) -> usize {
    usage
        .and_then(|usage| usage.cost.as_ref())
        .map_or(0, |cost| cost.source.capacity())
}

fn message_cost(message: &Message) -> usize {
    let content = match &message.content {
        ConversationItem::System { text } | ConversationItem::FileContext { text } => {
            text.capacity()
        }
        ConversationItem::User { content } => content_cost(content),
        ConversationItem::Assistant { items } => vector(items, item_cost),
        ConversationItem::ScriptResult {
            call_id,
            output,
            abridged,
            ..
        } => {
            call_id.as_str().len()
                + content_cost(output)
                + abridged.as_ref().map_or(0, |summary| {
                    summary.text.capacity() + vector(&summary.references, |id| id.as_str().len())
                })
        }
        ConversationItem::Compaction {
            payload,
            provider_type,
            ..
        } => json_cost(payload) + provider_type.capacity(),
    };
    let metadata = message.generation.as_ref().map_or(0, |generation| {
        generation.provider_id.as_str().len()
            + generation.model_id.as_str().len()
            + usage_cost(generation.usage.as_ref())
            + generation
                .options
                .iter()
                .map(|(key, value)| {
                    size_of::<(String, ModelOptionValue)>()
                        + key.capacity()
                        + match value {
                            ModelOptionValue::Choice(value) => value.capacity(),
                            ModelOptionValue::Boolean(_) | ModelOptionValue::Integer(_) => 0,
                        }
                })
                .sum::<usize>()
    });
    size_of::<Message>()
        + content
        + metadata
        + message.id.as_str().len()
        + message.parent_id.as_ref().map_or(0, |id| id.as_str().len())
        + message
            .agent_profile_id
            .as_ref()
            .map_or(0, String::capacity)
}

fn item_cost(item: &AssistantItem) -> usize {
    match item {
        AssistantItem::Text { text, .. } => text.capacity(),
        AssistantItem::Reasoning {
            provider_type,
            payload,
            ..
        } => provider_type.capacity() + json_cost(payload),
        AssistantItem::ScriptCall(call) => {
            call.call_id.as_str().len()
                + call.input.capacity()
                + call.name.capacity()
                + call.arguments_error.as_ref().map_or(0, String::capacity)
                + call.rewrite.as_ref().map_or(0, |rewrite| {
                    rewrite.original.capacity() + vector(&rewrite.changes, String::capacity)
                })
        }
    }
}

fn json_cost(value: &Value) -> usize {
    match value {
        Value::String(text) => text.capacity(),
        Value::Array(items) => vector(items, json_cost),
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| size_of::<(String, Value)>() + key.capacity() + json_cost(value))
            .sum(),
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}
