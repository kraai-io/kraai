use std::iter;
use std::path::Path;

use color_eyre::eyre::{Result, eyre};
use kraai_execution_types::{ScriptExecutionOutcome, ScriptExecutionStatus};
use kraai_types::{
    AssistantItem, AssistantPhase, ConversationItem, MessageGeneration, ModelId, ProviderId,
    ScriptCall, SessionId, TokenUsage, ToolCallId,
};
use serde::Deserialize;
use serde_json::Value;

use super::{history, model, text};

pub(crate) const SOURCE: &[u8] = include_bytes!("conversation.rs");
pub(crate) const EXCHANGES: usize = 100;
/// Every reply holds an unbroken run of these that is wider than the terminal, so the longest run
/// drawn shows the width the reply was laid out for.
pub(crate) const RULE: char = '═';

/// In each exchange.
const SCRIPTS: usize = 3;
const CALL_PREFIX: &str = "performance-call-";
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

/// Whether the request holds every prompt, script call, result and final reply once and in order.
pub(crate) fn is_whole_in(request: &str) -> Result<bool> {
    let (_, body) = request
        .split_once("\r\n\r\n")
        .ok_or_else(|| eyre!("The request has no body"))?;
    let Request { messages } = serde_json::from_str(body)?;
    let found = messages.iter().flat_map(markers);
    let expected = (0..EXCHANGES).flat_map(|exchange| {
        let mark = mark(exchange).to_string();
        let scripts = outputs(exchange)
            .into_iter()
            .enumerate()
            .flat_map(move |(step, output)| {
                let id = call_id(exchange, step).to_string();
                [("assistant", id.clone()), ("tool", id), ("tool", output)]
            });
        iter::once(("user", mark.clone()))
            .chain(scripts)
            .chain([("assistant", mark)])
    });
    Ok(found.eq(expected))
}

fn markers(message: &Value) -> Vec<(&str, String)> {
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let text = message.to_string();
    let marks = text
        .chars()
        .filter(|character| (FIRST_MARK..=mark(EXCHANGES - 1)).contains(character))
        .map(String::from);
    let calls: Vec<_> = text
        .split(CALL_PREFIX)
        .skip(1)
        .filter_map(|rest| rest.split_once('"'))
        .map(|(id, _)| format!("{CALL_PREFIX}{id}"))
        .collect();
    let output = message
        .get("content")
        .and_then(Value::as_str)
        .filter(|_| role == "tool" && !calls.is_empty())
        .map(str::to_owned);
    marks
        .chain(calls)
        .chain(output)
        .map(|marker| (role, marker))
        .collect()
}

fn exchange(index: usize) -> Vec<ConversationItem> {
    let module = format!("src/module_{index}.rs");
    let [listing, saved, tests] = outputs(index);
    let read = format!("# timeout=30sec\nopen --raw {module}");
    let edit = format!(
        "# timeout=30sec permissions=workspace-write\nopen --raw {module}\n| str replace 'offset + 1' 'offset + {index}'\n| save --force {module}"
    );
    let test = format!("# timeout=5min permissions=workspace-write\ncargo test module_{index}");
    vec![
        ConversationItem::User {
            content: format!(
                "{} The parser in `{module}` reports the wrong offset for the last token of a line. Find out why, fix it, and tell me what changed.\n\nIt only happens when the line ends with a comment.",
                mark(index)
            )
            .into(),
        },
        call(index, 0, "I'll read the module first.", read),
        result(index, 0, listing),
        call(index, 1, "", edit),
        result(index, 1, saved),
        call(index, 2, "The edit is in place, so I'm running its tests.", test),
        result(index, 2, tests),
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

fn outputs(exchange: usize) -> [String; SCRIPTS] {
    let tests: String = (0..12)
        .map(|test| format!("test module_{exchange}::tests::case_{test} ... ok\n"))
        .collect();
    [
        output(0, &module_source(exchange)),
        output(1, ""),
        output(2, &tests),
    ]
}

fn output(step: usize, stdout: &str) -> String {
    let body = if stdout.is_empty() {
        String::new()
    } else {
        format!("\n<stdout>{stdout}</stdout>\n")
    };
    format!(
        "<tool_call_result status=\"completed\" exit_code=\"0\" elapsed_ms=\"{}\">{body}</tool_call_result>",
        80 + step * 700
    )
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

fn result(exchange: usize, step: usize, output: String) -> ConversationItem {
    ConversationItem::ScriptResult {
        call_id: call_id(exchange, step),
        output: output.into(),
        outcome: ScriptExecutionOutcome {
            status: ScriptExecutionStatus::Completed,
            exit_code: Some(0),
        },
        abridged: None,
    }
}

fn call_id(exchange: usize, step: usize) -> ToolCallId {
    ToolCallId::new(format!("{CALL_PREFIX}{exchange}-{step}"))
}
