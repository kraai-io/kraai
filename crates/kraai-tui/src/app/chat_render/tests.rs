use kraai_types::{
    AssistantPhase, MessageGeneration, ModelId, ProviderId, StreamId, TokenUsage, ToolCallId,
};

use super::*;
use crate::app::state::ChatView;
use crate::app::types::OptimisticMessage;

fn message(id: &str, parent: Option<&str>, content: ConversationItem) -> Message {
    Message {
        id: MessageId::new(id),
        parent_id: parent.map(MessageId::new),
        content,
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    }
}

fn text_item(text: &str) -> AssistantItem {
    AssistantItem::Text {
        phase: AssistantPhase::FinalAnswer,
        text: text.to_string(),
    }
}

fn call_item(id: &str, input: &str) -> AssistantItem {
    AssistantItem::ScriptCall(ScriptCall {
        call_id: ToolCallId::new(id),
        name: String::from("nushell"),
        input: input.to_string(),
        arguments_error: None,
        rewrite: None,
    })
}

fn rendered_lines(state: &AppState) -> Vec<String> {
    state
        .chat
        .render_cache
        .borrow()
        .sections
        .iter()
        .flat_map(|section| section.iter().map(ChatHistory::line_text))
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

    state.refresh_chat_render_cache(100);
    let collapsed = rendered_lines(&state);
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
    state.chat.epoch += 1;
    state.refresh_chat_render_cache(100);
    let expanded = rendered_lines(&state);
    assert!(expanded.iter().any(|line| line.contains("hidden-source")));
    assert!(expanded.iter().any(|line| line.contains("hidden-output")));
    for line in [" • before", "   after", " next question [queued]"] {
        assert!(expanded.iter().any(|expanded| expanded == line));
    }
    assert!(expanded.iter().any(|line| line.contains("pending-source")));

    state.chat.scripts_expanded = false;
    state.chat.epoch += 1;
    state.refresh_chat_render_cache(100);
    assert_eq!(rendered_lines(&state), collapsed);
}

#[test]
fn streaming_refresh_reuses_unchanged_messages_and_rebuilds_after_resize() {
    let user = message(
        "user",
        None,
        ConversationItem::User {
            content: String::from("question").into(),
        },
    );
    let assistant = message(
        "assistant",
        Some("user"),
        ConversationItem::Assistant {
            items: vec![text_item("first")],
        },
    );
    let mut state = AppState {
        chat: ChatView {
            history: [(user.id.clone(), user), (assistant.id.clone(), assistant)]
                .into_iter()
                .collect(),
            tip_id: Some(String::from("assistant")),
            ..ChatView::default()
        },
        ..AppState::default()
    };
    state.refresh_chat_render_cache(80);
    let user_lines = Arc::clone(
        &state
            .chat
            .render_cache
            .borrow()
            .message_cache
            .get("user")
            .expect("user render")
            .lines,
    );

    state
        .chat
        .history
        .get_mut(&MessageId::new("assistant"))
        .expect("assistant message")
        .content = ConversationItem::Assistant {
        items: vec![text_item("first second")],
    };
    state.chat.epoch += 1;
    state.refresh_chat_render_cache(80);
    assert!(Arc::ptr_eq(
        &user_lines,
        &state
            .chat
            .render_cache
            .borrow()
            .message_cache
            .get("user")
            .expect("user render")
            .lines,
    ));
    assert!(
        rendered_lines(&state)
            .iter()
            .any(|line| line == " • first second")
    );

    state.refresh_chat_render_cache(40);
    assert!(!Arc::ptr_eq(
        &user_lines,
        &state
            .chat
            .render_cache
            .borrow()
            .message_cache
            .get("user")
            .expect("resized user render")
            .lines,
    ));
    assert!(
        rendered_lines(&state)
            .iter()
            .any(|line| line == " • first second")
    );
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
    state.refresh_chat_render_cache(100);
    let initial = rendered_lines(&state);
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
    state.chat.epoch += 1;
    state.refresh_chat_render_cache(100);
    let updated = rendered_lines(&state);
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
    state.refresh_chat_render_cache(100);
    let lines = rendered_lines(&state);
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
    state.chat.epoch += 1;
    state.refresh_chat_render_cache(100);
    assert!(
        rendered_lines(&state)
            .iter()
            .any(|line| line.contains("2 scripts · 0.6s"))
    );
    assert!(
        !rendered_lines(&state)
            .iter()
            .any(|line| line.contains("failed"))
    );
    state.chat.scripts_expanded = true;
    state.chat.epoch += 1;
    state.refresh_chat_render_cache(100);
    let lines = rendered_lines(&state);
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
            state.chat.epoch += 1;
            state.refresh_chat_render_cache(80);
            let lines = rendered_lines(&state);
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
    state.refresh_chat_render_cache(80);
    let lines = rendered_lines(&state);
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

#[test]
fn a_changed_card_rebuilds_only_the_messages_with_running_scripts() {
    let user = message(
        "user",
        None,
        ConversationItem::User {
            content: String::from("question").into(),
        },
    );
    let assistant = message(
        "assistant",
        Some("user"),
        ConversationItem::Assistant {
            items: vec![text_item("checking"), call_item("call", "cargo build")],
        },
    );
    let mut state = AppState {
        chat: ChatView {
            history: [(user.id.clone(), user), (assistant.id.clone(), assistant)]
                .into_iter()
                .collect(),
            tip_id: Some(String::from("assistant")),
            ..ChatView::default()
        },
        ..AppState::default()
    };
    let started = std::time::Instant::now();
    state.turn.running_scripts.insert(
        String::from("call"),
        crate::app::types::RunningScript {
            started,
            timeout: std::time::Duration::from_secs(300),
            tail: Vec::new(),
        },
    );
    state.turn.script_clock = Some(started);
    state.refresh_chat_render_cache(80);
    let user_section = state.chat.render_cache.borrow().sections.first().cloned();

    if let Some(script) = state.turn.running_scripts.get_mut("call") {
        script.tail = vec![kraai_runtime::ScriptOutputLine {
            stream: kraai_execution_types::ScriptOutputStream::Stdout,
            text: String::from("Compiling kraai"),
        }];
    }
    if let Some(user) = state.chat.history.get_mut(&MessageId::new("user")) {
        user.content = ConversationItem::User {
            content: String::from("changed without a new epoch").into(),
        };
    }
    state.chat.cards_epoch += 1;
    state.refresh_chat_render_cache(80);

    let lines = rendered_lines(&state);
    assert!(lines.iter().any(|line| line.contains("Compiling kraai")));
    assert!(lines.iter().any(|line| line.contains("question")));
    assert!(!lines.iter().any(|line| line.contains("changed without")));
    let cache = state.chat.render_cache.borrow();
    assert!(matches!(
        (&user_section, cache.sections.first()),
        (Some(before), Some(after)) if Arc::ptr_eq(before, after)
    ));
    assert_eq!(
        cache.total_lines,
        cache
            .sections
            .iter()
            .map(|section| section.len())
            .sum::<usize>()
    );
}

#[test]
fn streamed_text_rerenders_only_its_own_section() {
    let user = message(
        "user",
        None,
        ConversationItem::User {
            content: String::from("question").into(),
        },
    );
    let mut assistant = message(
        "assistant",
        Some("user"),
        ConversationItem::Assistant {
            items: vec![text_item("first"), call_item("call", "cargo test")],
        },
    );
    assistant.status = MessageStatus::Streaming {
        stream_id: StreamId::new("stream"),
    };
    let mut next = message(
        "next",
        Some("assistant"),
        ConversationItem::Assistant {
            items: vec![text_item("")],
        },
    );
    next.status = assistant.status.clone();
    let mut state = AppState {
        chat: ChatView {
            history: [
                (user.id.clone(), user),
                (assistant.id.clone(), assistant),
                (next.id.clone(), next),
            ]
            .into_iter()
            .collect(),
            tip_id: Some(String::from("next")),
            ..ChatView::default()
        },
        ..AppState::default()
    };
    state.refresh_chat_render_cache(80);
    let user_section = state.chat.render_cache.borrow().sections.first().cloned();
    let set_text = |state: &mut AppState, id: &str, text: &str| {
        if let Some(ConversationItem::Assistant { items }) = state
            .chat
            .history
            .get_mut(&MessageId::new(id))
            .map(|message| &mut message.content)
            && let Some(AssistantItem::Text { text: current, .. }) = items.first_mut()
        {
            *current = text.to_string();
        }
        state
            .chat
            .render_cache
            .get_mut()
            .mark_streamed(MessageId::new(id));
    };

    set_text(&mut state, "assistant", "first second");
    state.refresh_chat_render_cache(80);
    {
        let cache = state.chat.render_cache.borrow();
        assert!(matches!(
            (&user_section, cache.sections.first()),
            (Some(before), Some(after)) if Arc::ptr_eq(before, after)
        ));
        assert_eq!(cache.sections.len(), 3);
        assert_eq!(
            cache.total_lines,
            cache
                .sections
                .iter()
                .map(|section| section.len())
                .sum::<usize>()
        );
    }
    let lines = rendered_lines(&state);
    assert!(lines.iter().any(|line| line == " • first second"));
    assert!(lines.iter().any(|line| line.contains("cargo test")));

    set_text(&mut state, "next", "later");
    state.refresh_chat_render_cache(80);
    assert_eq!(state.chat.render_cache.borrow().sections.len(), 5);
    assert!(rendered_lines(&state).iter().any(|line| line == " • later"));
}

#[test]
fn a_settled_stream_redraws_with_its_interruption_marker() {
    let user = message(
        "user",
        None,
        ConversationItem::User {
            content: String::from("question").into(),
        },
    );
    let mut assistant = message(
        "assistant",
        Some("user"),
        ConversationItem::Assistant {
            items: vec![text_item("partial")],
        },
    );
    assistant.status = MessageStatus::Streaming {
        stream_id: StreamId::new("stream"),
    };
    let id = assistant.id.clone();
    let mut state = AppState {
        chat: ChatView {
            history: [(user.id.clone(), user), (id.clone(), assistant)]
                .into_iter()
                .collect(),
            tip_id: Some(String::from("assistant")),
            ..ChatView::default()
        },
        ..AppState::default()
    };
    state.refresh_chat_render_cache(80);
    let user_section = state.chat.render_cache.borrow().sections.first().cloned();
    assert!(
        !rendered_lines(&state)
            .iter()
            .any(|line| line.contains("Cancelled"))
    );

    for (status, marker) in [
        (MessageStatus::Cancelled, "   Cancelled"),
        (MessageStatus::Failed, "   Interrupted by an error"),
    ] {
        if let Some(message) = state.chat.history.get_mut(&id) {
            message.status = status;
        }
        state.chat.invalidate();
        state.refresh_chat_render_cache(80);
        let lines = rendered_lines(&state);
        assert_eq!(lines.last().map(String::as_str), Some(marker));
        let cache = state.chat.render_cache.borrow();
        assert!(matches!(
            (&user_section, cache.sections.first()),
            (Some(before), Some(after)) if Arc::ptr_eq(before, after)
        ));
    }
}
