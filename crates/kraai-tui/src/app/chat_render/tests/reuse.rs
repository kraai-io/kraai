use kraai_execution_types::ScriptOutputStream;
use kraai_runtime::ScriptOutputLine;

use super::*;
use crate::app::types::RunningScript;

fn question_and(answer: Message) -> AppState {
    let user = message(
        "user",
        None,
        ConversationItem::User {
            content: String::from("question").into(),
        },
    );
    AppState {
        chat: ChatView {
            tip_id: Some(answer.id.to_string()),
            history: [(user.id.clone(), user), (answer.id.clone(), answer)]
                .into_iter()
                .collect(),
            ..ChatView::default()
        },
        ..AppState::default()
    }
}

fn answer(items: Vec<AssistantItem>) -> Message {
    message(
        "assistant",
        Some("user"),
        ConversationItem::Assistant { items },
    )
}

fn streaming(mut message: Message) -> Message {
    message.status = MessageStatus::Streaming {
        stream_id: StreamId::new("stream"),
    };
    message
}

fn laid_out(state: &AppState, section: usize) -> RenderedLines {
    state
        .chat
        .render_cache
        .borrow()
        .laid_out
        .get(&section)
        .expect("a laid out section")
        .lines
        .clone()
}

fn is_same_layout(before: &RenderedLines, after: &RenderedLines) -> bool {
    matches!(
        (before.iter().next(), after.iter().next()),
        (Some(before), Some(after)) if std::ptr::eq(before, after)
    )
}

fn set_text(state: &mut AppState, id: &str, text: &str) {
    if let Some(ConversationItem::Assistant { items }) = state
        .chat
        .history
        .get_mut(&MessageId::new(id))
        .map(|message| &mut message.content)
        && let Some(AssistantItem::Text { text: current, .. }) = items.first_mut()
    {
        *current = text.to_string();
    }
}

#[test]
fn changed_messages_leave_the_layout_of_others_alone_until_a_resize() {
    let mut state = question_and(answer(vec![text_item("first")]));
    rendered_lines(&state, 80);
    let user = laid_out(&state, 0);

    set_text(&mut state, "assistant", "first second");
    state.chat.invalidate();
    let lines = rendered_lines(&state, 80);
    assert!(is_same_layout(&user, &laid_out(&state, 0)));
    assert!(lines.iter().any(|line| line == " • first second"));

    let lines = rendered_lines(&state, 40);
    assert!(!is_same_layout(&user, &laid_out(&state, 0)));
    assert!(lines.iter().any(|line| line == " • first second"));
}

#[test]
fn a_changed_card_lays_out_only_the_messages_with_running_scripts() {
    let mut state = question_and(answer(vec![
        text_item("checking"),
        call_item("call", "cargo build"),
    ]));
    let started = std::time::Instant::now();
    state.turn.running_scripts.insert(
        String::from("call"),
        RunningScript {
            started,
            timeout: std::time::Duration::from_secs(300),
            tail: Vec::new(),
        },
    );
    state.turn.script_clock = Some(started);
    rendered_lines(&state, 80);
    let user = laid_out(&state, 0);

    if let Some(script) = state.turn.running_scripts.get_mut("call") {
        script.tail = vec![ScriptOutputLine {
            stream: ScriptOutputStream::Stdout,
            text: String::from("Compiling kraai"),
        }];
    }
    state.chat.invalidate_cards();
    let lines = rendered_lines(&state, 80);
    assert!(lines.iter().any(|line| line.contains("Compiling kraai")));
    assert!(is_same_layout(&user, &laid_out(&state, 0)));

    let card = laid_out(&state, 1);
    state.chat.invalidate_cards();
    rendered_lines(&state, 80);
    assert!(is_same_layout(&card, &laid_out(&state, 1)));
}

#[test]
fn streamed_text_lays_out_only_its_own_section() {
    let mut state = question_and(streaming(answer(vec![
        text_item("first"),
        call_item("call", "cargo test"),
    ])));
    let next = streaming(message(
        "next",
        Some("assistant"),
        ConversationItem::Assistant {
            items: vec![text_item("")],
        },
    ));
    state.chat.tip_id = Some(next.id.to_string());
    state.chat.history.insert(next.id.clone(), next);
    rendered_lines(&state, 80);
    let user = laid_out(&state, 0);

    for (id, text, sections) in [("assistant", "first second", 2), ("next", "later", 3)] {
        set_text(&mut state, id, text);
        state
            .chat
            .render_cache
            .get_mut()
            .mark_streamed(MessageId::new(id));
        let lines = rendered_lines(&state, 80);
        assert!(lines.iter().any(|line| *line == format!(" • {text}")));
        assert!(lines.iter().any(|line| line.contains("cargo test")));
        assert!(is_same_layout(&user, &laid_out(&state, 0)));
        assert_eq!(state.chat.render_cache.borrow().sections.len(), sections);
    }
}

#[test]
fn a_settled_stream_redraws_with_its_interruption_marker() {
    let mut state = question_and(streaming(answer(vec![text_item("partial")])));
    let lines = rendered_lines(&state, 80);
    let user = laid_out(&state, 0);
    assert!(!lines.iter().any(|line| line.contains("Cancelled")));

    for (status, marker) in [
        (MessageStatus::Cancelled, "   Cancelled"),
        (MessageStatus::Failed, "   Interrupted by an error"),
    ] {
        if let Some(message) = state.chat.history.get_mut(&MessageId::new("assistant")) {
            message.status = status;
        }
        state.chat.invalidate();
        let lines = rendered_lines(&state, 80);
        assert_eq!(lines.last().map(String::as_str), Some(marker));
        assert!(is_same_layout(&user, &laid_out(&state, 0)));
    }
}
