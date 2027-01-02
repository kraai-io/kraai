use std::collections::HashSet;
use std::path::Path;

use color_eyre::eyre::{Result, eyre};
use kraai_execution_types::{ScriptExecutionOutcome, ScriptExecutionStatus};
use kraai_types::{
    AssistantItem, AssistantPhase, ConversationItem, MessageGeneration, ModelId, ProviderId,
    ScriptCall, SessionId, TokenUsage, ToolCallId,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{history, model, text};

pub(crate) const EXCHANGES: usize = 100;
/// Every reply holds an unbroken run of these that is wider than the terminal, so the longest run
/// drawn shows the width the reply was laid out for.
pub(crate) const RULE: char = '═';

const FIRST_MARK: char = '\u{2801}';
const RULE_LENGTH: usize = 200;
const REPLY_BYTES: usize = 1536;
const LISTING_BYTES: usize = 4 * 1024;

pub(crate) async fn store(directory: &Path) -> Result<SessionId> {
    let contents = (0..EXCHANGES).flat_map(exchange).collect();
    let generation = MessageGeneration {
        provider_id: ProviderId::new(model::PROVIDER),
        model_id: ModelId::new(model::MODEL),
        options: Default::default(),
        max_context: None,
        usage: Some(TokenUsage {
            total_tokens: 90_600,
            input_tokens: 2_000,
            output_tokens: 600,
            cache_read_tokens: 88_000,
            ..TokenUsage::default()
        }),
        dropped_reasoning: Vec::new(),
        request_digest: None,
    };
    history::store(directory, contents, Some(&generation)).await
}

/// A single character, because the TUI may draw only the changed part of a longer marker.
pub(crate) fn mark(exchange: usize) -> char {
    (FIRST_MARK..).nth(exchange).unwrap_or(FIRST_MARK)
}

#[derive(Deserialize)]
struct Request {
    messages: Vec<Value>,
}

/// Whether the request holds every stored message once, unchanged and in order.
pub(crate) fn is_whole_in(request: &str) -> Result<bool> {
    contains_messages(request, (0..EXCHANGES).flat_map(exchange))
}

pub(crate) fn contains_messages(
    request: &str,
    expected: impl Iterator<Item = ConversationItem>,
) -> Result<bool> {
    let (_, body) = request
        .split_once("\r\n\r\n")
        .ok_or_else(|| eyre!("The request has no body"))?;
    let Request { messages } = serde_json::from_str(body)?;
    let stored: Vec<_> = expected.map(request_message).collect();
    let known: HashSet<_> = stored.iter().collect();
    Ok(messages
        .iter()
        .filter(|message| known.contains(message))
        .eq(&stored))
}

fn request_message(item: ConversationItem) -> Value {
    match item {
        ConversationItem::User { content } => {
            json!({"role": "user", "content": content.display_text()})
        }
        ConversationItem::Assistant { items } => {
            let mut message = Map::from_iter([
                ("role".into(), "assistant".into()),
                ("content".into(), Value::Null),
            ]);
            for item in items {
                let (field, value) = match item {
                    AssistantItem::Text { text, .. } => ("content", text.into()),
                    AssistantItem::ScriptCall(call) => {
                        let arguments = json!({"input": call.input}).to_string();
                        let function = json!({"name": call.name, "arguments": arguments});
                        let call =
                            json!({"id": call.call_id, "type": "function", "function": function});
                        ("tool_calls", json!([call]))
                    }
                    AssistantItem::Reasoning { .. } => return Value::Null,
                };
                message.insert(field.into(), value);
            }
            message.into()
        }
        ConversationItem::ScriptResult {
            call_id, output, ..
        } => {
            json!({"role": "tool", "tool_call_id": call_id, "content": output.display_text()})
        }
        ConversationItem::System { .. }
        | ConversationItem::FileContext { .. }
        | ConversationItem::Compaction { .. } => Value::Null,
    }
}

fn exchange(index: usize) -> Vec<ConversationItem> {
    let module = format!("src/module_{index}.rs");
    let listing = module_source(index);
    let read = format!("# timeout=30sec\nopen --raw {module}");
    let edit = format!(
        "# timeout=30sec permissions=workspace-write\nopen --raw {module}\n| str replace 'offset + 1' 'offset + {index}'\n| save --force {module}"
    );
    let test = format!("# timeout=5min permissions=workspace-write\ncargo test module_{index}");
    let tests: String = (0..12)
        .map(|test| format!("test module_{index}::tests::case_{test} ... ok\n"))
        .collect();
    vec![
        ConversationItem::User {
            content: format!(
                "{} The parser in `{module}` reports the wrong offset for the last token of a line. Find out why, fix it, and tell me what changed.\n\nIt only happens when the line ends with a comment.",
                mark(index)
            )
            .into(),
        },
        call(index, 0, "I'll read the module first.", read),
        result(index, 0, &listing),
        call(index, 1, "", edit),
        result(index, 1, ""),
        call(index, 2, "The edit is in place, so I'm running its tests.", test),
        result(index, 2, &tests),
        ConversationItem::Assistant {
            items: vec![AssistantItem::Text {
                phase: AssistantPhase::FinalAnswer,
                text: format!(
                    "{}{}\n\n{}\n",
                    text::markdown(REPLY_BYTES + index % 5 * 256),
                    String::from(RULE).repeat(RULE_LENGTH),
                    mark(index)
                ),
            }],
        },
    ]
}

pub(crate) fn module_source(index: usize) -> String {
    let mut source = String::new();
    for line in 0_usize.. {
        if source.len() >= LISTING_BYTES {
            break;
        }
        source.push_str(&format!(
            "pub fn token_{index}_{line}(input: &str, offset: usize) -> Option<usize> {{\n    input.get(offset..)?.find('#').map(|end| end + offset + 1)\n}}\n\n"
        ));
    }
    source
}

fn call(exchange: usize, step: usize, commentary: &str, input: String) -> ConversationItem {
    let script = AssistantItem::ScriptCall(ScriptCall {
        call_id: call_id(exchange, step),
        name: "kraai_nushell".into(),
        input,
        arguments_error: None,
        rewrite: None,
    });
    let text = (!commentary.is_empty()).then(|| AssistantItem::Text {
        phase: AssistantPhase::Commentary,
        text: commentary.into(),
    });
    ConversationItem::Assistant {
        items: text.into_iter().chain([script]).collect(),
    }
}

fn result(exchange: usize, step: usize, stdout: &str) -> ConversationItem {
    let body = if stdout.is_empty() {
        String::new()
    } else {
        format!("\n<stdout>{stdout}</stdout>\n")
    };
    ConversationItem::ScriptResult {
        call_id: call_id(exchange, step),
        output: format!(
            "<tool_call_result status=\"completed\" exit_code=\"0\" elapsed_ms=\"{}\">{body}</tool_call_result>",
            80 + step * 700
        )
        .into(),
        outcome: ScriptExecutionOutcome {
            status: ScriptExecutionStatus::Completed,
            exit_code: Some(0),
        },
        abridged: None,
    }
}

fn call_id(exchange: usize, step: usize) -> ToolCallId {
    ToolCallId::new(format!("performance-call-{exchange}-{step}"))
}
