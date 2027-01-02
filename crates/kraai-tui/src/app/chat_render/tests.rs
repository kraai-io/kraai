use std::borrow::Cow;

use kraai_types::{
    AssistantItem, AssistantPhase, ConversationItem, Message, MessageGeneration, ModelId,
    ProviderId, ScriptCall, StreamId, TokenUsage, ToolCallId,
};

use super::fingerprint::message_fingerprint;
use super::sections::without_completed_calls;
use super::*;
use crate::app::state::ChatView;
use crate::app::types::OptimisticMessage;

mod reuse;

pub(super) fn message(id: &str, parent: Option<&str>, content: ConversationItem) -> Message {
    Message {
        id: MessageId::new(id),
        parent_id: parent.map(MessageId::new),
        content,
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    }
}

pub(super) fn text_item(text: &str) -> AssistantItem {
    AssistantItem::Text {
        phase: AssistantPhase::FinalAnswer,
        text: text.to_string(),
    }
}

pub(super) fn call_item(id: &str, input: &str) -> AssistantItem {
    AssistantItem::ScriptCall(ScriptCall {
        call_id: ToolCallId::new(id),
        name: String::from("nushell"),
        input: input.to_string(),
        arguments_error: None,
        rewrite: None,
    })
}

pub(super) fn script_result(call: &str, stdout: &str) -> ConversationItem {
    ConversationItem::ScriptResult {
        outcome: kraai_execution_types::ScriptExecutionOutcome {
            status: kraai_execution_types::ScriptExecutionStatus::Completed,
            exit_code: Some(0),
        },
        call_id: ToolCallId::new(call),
        output: format!(
            "<tool_call_result elapsed_ms=\"300\">\n<stdout>{stdout}</stdout>\n</tool_call_result>"
        )
        .into(),
        abridged: None,
    }
}

fn rendered_lines(state: &AppState, width: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, 200);
    state.draw_chat(area, &mut Buffer::empty(area));
    let cache = state.chat.render_cache.borrow();
    assert_eq!(cache.laid_out.len(), cache.sections.len());
    cache
        .laid_out
        .values()
        .flat_map(|section| section.lines.iter().map(ChatHistory::line_text))
        .collect()
}

#[test]
fn completed_calls_preserve_mixed_text_pending_calls_and_queued_messages() {
    let call = message(
        "call",
        None,
        ConversationItem::Assistant {
            items: vec![
                text_item("before"),
                call_item("completed", "echo hidden-source"),
                text_item("after"),
                call_item("pending", "echo pending-source"),
            ],
        },
    );
    let original_content = call.content.clone();
    let result = message(
        "result",
        Some("call"),
        ConversationItem::ScriptResult {
            outcome: kraai_execution_types::ScriptExecutionOutcome {
                status: kraai_execution_types::ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
            call_id: ToolCallId::new("completed"),
            output: String::from(
                "<tool_call_result status=\"completed\" exit_code=\"0\" elapsed_ms=\"125\">\n<stdout>hidden-output</stdout>\n</tool_call_result>",
            ).into(), abridged: None,},
    );
    let mut state = AppState {
        chat: ChatView {
            history: [(call.id.clone(), call), (result.id.clone(), result)]
                .into_iter()
                .collect(),
            tip_id: Some(String::from("result")),
            optimistic_messages: vec![OptimisticMessage {
                local_id: String::from("queued"),
                content: String::from("next question"),
                content_key: String::from("next question"),
                occurrence: 1,
                is_queued: true,
            }],
            ..ChatView::default()
        },
        ..AppState::default()
    };

    let collapsed = rendered_lines(&state, 100);
    assert!(collapsed.iter().any(|line| line == " • before"));
    assert!(collapsed.iter().any(|line| line == "   after"));
    assert!(collapsed.iter().any(|line| line.contains("pending-source")));
    assert!(
        collapsed
            .iter()
            .any(|line| line == " next question [queued]")
    );
    assert!(!collapsed.iter().any(|line| line.contains("hidden-source")));
    assert!(!collapsed.iter().any(|line| line.contains("hidden-output")));
    assert_eq!(
        state
            .chat
            .history
            .get(&MessageId::new("call"))
            .map(|message| &message.content),
        Some(&original_content),
    );

    state.chat.scripts_expanded = true;
    state.chat.invalidate();
    let expanded = rendered_lines(&state, 100);
    assert!(expanded.iter().any(|line| line.contains("hidden-source")));
    assert!(expanded.iter().any(|line| line.contains("hidden-output")));
    for line in [" • before", "   after", " next question [queued]"] {
        assert!(expanded.iter().any(|expanded| expanded == line));
    }
    assert!(expanded.iter().any(|line| line.contains("pending-source")));

    state.chat.scripts_expanded = false;
    state.chat.invalidate();
    assert_eq!(rendered_lines(&state, 100), collapsed);
}

#[test]
fn completed_call_projection_preserves_message_metadata_and_item_order() {
    let mut original = message(
        "assistant",
        Some("parent"),
        ConversationItem::Assistant {
            items: vec![
                text_item("before"),
                call_item("completed", "echo source"),
                text_item(""),
                call_item("pending", "echo pending"),
                text_item("after"),
            ],
        },
    );
    original.agent_profile_id = Some(String::from("profile"));
    original.generation = Some(MessageGeneration {
        options: Default::default(),
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new("model"),
        max_context: Some(4096),
        usage: Some(TokenUsage {
            input_tokens: 123,
            output_tokens: 45,
            ..TokenUsage::default()
        }),
        dropped_reasoning: Vec::new(),
        request_digest: None,
    });
    let completed = HashSet::from([String::from("completed")]);
    for status in [
        MessageStatus::Complete,
        MessageStatus::Streaming {
            stream_id: StreamId::new("stream"),
        },
        MessageStatus::Cancelled,
        MessageStatus::Failed,
    ] {
        original.status = status;
        let projected = without_completed_calls(&original, &completed);
        let mut expected = original.clone();
        expected.content = ConversationItem::Assistant {
            items: vec![
                text_item("before"),
                text_item(""),
                call_item("pending", "echo pending"),
                text_item("after"),
            ],
        };
        assert_eq!(projected.id, expected.id);
        assert_eq!(projected.parent_id, expected.parent_id);
        assert_eq!(projected.content, expected.content);
        assert_eq!(projected.status, expected.status);
        assert_eq!(projected.agent_profile_id, expected.agent_profile_id);
        assert_eq!(projected.generation, expected.generation);
        assert_eq!(
            message_fingerprint(&projected, &HashSet::new()),
            message_fingerprint(&expected, &HashSet::new())
        );
        assert_eq!(
            message_fingerprint(&original, &completed),
            message_fingerprint(&expected, &HashSet::new())
        );
        assert!(matches!(
            without_completed_calls(&original, &HashSet::from([String::from("other")])),
            Cow::Borrowed(_)
        ));
    }
}

#[test]
fn duplicate_completed_call_sources_use_last_item_and_update_cached_result() {
    let first = message(
        "first",
        None,
        ConversationItem::Assistant {
            items: vec![call_item("same-call", "echo first-source")],
        },
    );
    let second = message(
        "second",
        Some("first"),
        ConversationItem::Assistant {
            items: vec![
                call_item("same-call", "echo second-source"),
                call_item("same-call", "echo final-source"),
            ],
        },
    );
    let result = message(
        "result",
        Some("second"),
        ConversationItem::ScriptResult {
            outcome: kraai_execution_types::ScriptExecutionOutcome {
                status: kraai_execution_types::ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
            call_id: ToolCallId::new(String::from("same-call")),
            output: String::from("<tool_call_result status=\"completed\" />").into(),
            abridged: None,
        },
    );
    let mut state = AppState {
        chat: ChatView {
            history: [first, second, result]
                .into_iter()
                .map(|message| (message.id.clone(), message))
                .collect(),
            tip_id: Some(String::from("result")),
            scripts_expanded: true,
            ..ChatView::default()
        },
        ..AppState::default()
    };
    let initial = rendered_lines(&state, 100);
    assert!(initial.iter().any(|line| line.contains("final-source")));
    assert!(!initial.iter().any(|line| line.contains("first-source")));
    assert!(!initial.iter().any(|line| line.contains("second-source")));
    assert_eq!(state.chat.render_cache.borrow().sections.len(), 1);

    state.chat.history.insert(
        MessageId::new("second"),
        message(
            "second",
            Some("first"),
            ConversationItem::Assistant {
                items: vec![call_item("same-call", "echo replaced-source")],
            },
        ),
    );
    state.chat.invalidate();
    let updated = rendered_lines(&state, 100);
    assert!(updated.iter().any(|line| line.contains("replaced-source")));
    assert!(!updated.iter().any(|line| line.contains("final-source")));
}

#[test]
fn consecutive_scripts_group_across_hidden_calls_but_not_visible_messages() {
    let result = |id: &str, parent: Option<&str>, exit: u8| {
        message(id, parent, ConversationItem::ScriptResult {
        outcome: kraai_execution_types::ScriptExecutionOutcome {
            status: kraai_execution_types::ScriptExecutionStatus::Completed,
            exit_code: Some(i32::from(exit)),
        },
        call_id: ToolCallId::new(id),
        output: format!("<tool_call_result status=\"completed\" exit_code=\"{exit}\" elapsed_ms=\"300\">output-{id}</tool_call_result>").into(), abridged: None,})
    };
    let mut state = AppState {
        chat: ChatView {
            history: [
                result("a", None, 0),
                message(
                    "call",
                    Some("a"),
                    ConversationItem::Assistant {
                        items: vec![call_item("b", "source-b")],
                    },
                ),
                result("b", Some("call"), 1),
                message(
                    "text",
                    Some("b"),
                    ConversationItem::Assistant {
                        items: vec![text_item("Next step")],
                    },
                ),
                result("c", Some("text"), 0),
            ]
            .into_iter()
            .map(|message| (message.id.clone(), message))
            .collect(),
            tip_id: Some(String::from("c")),
            ..ChatView::default()
        },
        ..AppState::default()
    };
    let lines = rendered_lines(&state, 100);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("[ctrl+o]"))
            .count(),
        2
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("2 scripts · 1 failed · 0.6s"))
    );
    assert!(lines.iter().any(|line| line.contains("1 script · 0.3s")));
    assert!(lines.iter().any(|line| line.contains("Next step")));
    state
        .chat
        .history
        .insert(MessageId::new("b"), result("b", Some("call"), 0));
    state.chat.invalidate();
    assert!(
        rendered_lines(&state, 100)
            .iter()
            .any(|line| line.contains("2 scripts · 0.6s"))
    );
    assert!(
        !rendered_lines(&state, 100)
            .iter()
            .any(|line| line.contains("failed"))
    );
    state.chat.scripts_expanded = true;
    state.chat.invalidate();
    let lines = rendered_lines(&state, 100);
    assert!(!lines.iter().any(|line| line.contains("[ctrl+o]")));
    assert!(lines.iter().any(|line| line.contains("source-b")));
    for id in ["a", "b", "c"] {
        assert!(
            lines
                .iter()
                .any(|line| line.contains(&format!("output-{id}")))
        );
    }
    assert!(lines.iter().any(|line| line.contains("Next step")));
}

#[test]
fn a_changed_outcome_redraws_a_script_whose_text_stayed_the_same() {
    let result = |exit_code| {
        message(
            "result",
            None,
            ConversationItem::ScriptResult {
                outcome: kraai_execution_types::ScriptExecutionOutcome {
                    status: kraai_execution_types::ScriptExecutionStatus::Completed,
                    exit_code: Some(exit_code),
                },
                call_id: ToolCallId::new("call"),
                output: String::from("<tool_call_result elapsed_ms=\"300\"></tool_call_result>")
                    .into(),
                abridged: None,
            },
        )
    };
    let mut state = AppState {
        chat: ChatView {
            history: [(MessageId::new("result"), result(0))]
                .into_iter()
                .collect(),
            tip_id: Some(String::from("result")),
            ..ChatView::default()
        },
        ..AppState::default()
    };
    for expanded in [false, true] {
        state.chat.scripts_expanded = expanded;
        for (exit_code, expected) in [
            (0, "0.3s"),
            (3, if expanded { "exit 3" } else { "1 failed" }),
        ] {
            state
                .chat
                .history
                .insert(MessageId::new("result"), result(exit_code));
            state.chat.invalidate();
            let lines = rendered_lines(&state, 80);
            assert!(
                lines.iter().any(|line| line.contains(expected)),
                "{lines:?}"
            );
            assert_eq!(
                lines
                    .iter()
                    .any(|line| line.contains("failed") || line.contains("exit 3")),
                exit_code != 0,
                "{lines:?}"
            );
        }
    }
}

#[test]
fn a_result_with_images_reads_its_sections_and_lists_the_images_after_them() {
    let image = kraai_execution_types::ImageAttachment {
        id: String::from("img"),
        mime_type: String::from("image/png"),
        width: 4,
        height: 3,
        byte_length: 10,
    };
    let result = message(
        "result",
        None,
        ConversationItem::ScriptResult {
            outcome: kraai_execution_types::ScriptExecutionOutcome {
                status: kraai_execution_types::ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
            call_id: ToolCallId::new("call"),
            output: kraai_types::MessageContent(vec![
                kraai_types::ContentPart::Text {
                    text: String::from(
                        "<tool_call_result elapsed_ms=\"300\">\n<stdout>drew a chart\n</stdout>\n</tool_call_result>",
                    ),
                },
                kraai_types::ContentPart::Image { image },
            ]),
            abridged: None,
        },
    );
    let state = AppState {
        chat: ChatView {
            history: [(MessageId::new("result"), result)].into_iter().collect(),
            tip_id: Some(String::from("result")),
            scripts_expanded: true,
            ..ChatView::default()
        },
        ..AppState::default()
    };
    let lines = rendered_lines(&state, 80);
    assert!(lines.iter().any(|line| line.contains("0.3s")), "{lines:?}");
    assert!(
        lines.iter().any(|line| line.contains("drew a chart")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("[Image img: 4×3]")),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.contains("tool_call_result")),
        "{lines:?}"
    );
}
