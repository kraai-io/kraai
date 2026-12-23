use kraai_types::{ConversationItem, Message, MessageStatus, StreamId};
use ratatui::{buffer::Buffer, layout::Rect};

use crate::app::chat_render::tests::{call_item, message, script_result, text_item};
use crate::app::state::AppState;
use crate::app::types::{OptimisticMessage, RunningScript};
use crate::components::ChatHistory;

use super::*;

const WIDTH: u16 = 60;
const HEIGHT: u16 = 12;

fn id(index: usize) -> String {
    format!("message-{index:04}")
}

fn chained(first: usize, contents: Vec<ConversationItem>) -> Vec<Message> {
    contents
        .into_iter()
        .enumerate()
        .map(|(index, content)| {
            let index = first + index;
            let parent = index.checked_sub(1).map(id);
            message(&id(index), parent.as_deref(), content)
        })
        .collect()
}

fn add(state: &mut AppState, messages: Vec<Message>) {
    for message in messages {
        state.chat.tip_id = Some(message.id.to_string());
        state.chat.history.insert(message.id.clone(), message);
    }
    state.chat.invalidate();
}

fn chat(contents: Vec<ConversationItem>) -> AppState {
    let mut state = AppState::default();
    add(&mut state, chained(0, contents));
    state
}

fn words(name: &str, count: usize) -> String {
    (0..count)
        .map(|word| format!("{name}{word}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn prompt(text: String) -> ConversationItem {
    ConversationItem::User {
        content: text.into(),
    }
}

fn reply(text: &str) -> ConversationItem {
    ConversationItem::Assistant {
        items: vec![text_item(text)],
    }
}

fn exchange(index: usize) -> Vec<ConversationItem> {
    let name = format!("e{index}");
    let call = format!("call-{index}");
    vec![
        prompt(words(&format!("{name}p"), 10 + index % 3 * 9)),
        ConversationItem::Assistant {
            items: vec![
                text_item(&words(&format!("{name}c"), 7)),
                call_item(&call, &format!("echo {name}s0\necho {name}s1")),
            ],
        },
        script_result(&call, &words(&format!("{name}o"), 30)),
        ConversationItem::Assistant {
            items: vec![call_item(&format!("{call}b"), "ls")],
        },
        script_result(&format!("{call}b"), "done"),
        reply(&format!(
            "# {name}h0\n\n{}\n\n- {}\n- {}\n\n```rust\n{}\n```\n\n{}",
            words(&format!("{name}t"), 40),
            words(&format!("{name}l"), 12),
            words(&format!("{name}m"), 3),
            words(&format!("{name}k"), 20),
            words(&format!("{name}u"), 25),
        )),
    ]
}

fn long_chat(exchanges: usize) -> AppState {
    chat((0..exchanges).flat_map(exchange).collect())
}

fn drawn(state: &AppState, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    state.draw_chat(area, &mut buffer);
    buffer
}

fn texts(buffer: &Buffer) -> Vec<String> {
    buffer
        .content()
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

fn screen(state: &AppState) -> Vec<String> {
    texts(&drawn(state, WIDTH, HEIGHT))
}

fn view_of_every_row(state: &AppState, width: u16, height: u16, top: Option<usize>) -> Buffer {
    let mut cache = ChatRenderCache::default();
    let mut layout = ChatLayout::refreshed(state, &mut cache, width);
    let mut rows = Vec::new();
    for section in 0..layout.cache.sections.len() {
        if section > 0 {
            rows.push(ChatHistory::separator_line());
        }
        rows.extend(layout.lines(section).iter().cloned());
    }
    let top = top.unwrap_or_else(|| rows.len().saturating_sub(usize::from(height)));
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    ChatHistory::render_rows(rows.iter().skip(top), area, &mut buffer);
    buffer
}

fn row_count(state: &AppState, width: u16) -> usize {
    let mut cache = ChatRenderCache::default();
    let mut layout = ChatLayout::refreshed(state, &mut cache, width);
    let start = Position::default();
    layout.rows_from(start, usize::MAX)
}

fn follows_end(state: &AppState) -> bool {
    matches!(state.chat.render_cache.borrow().scroll, ChatScroll::End)
}

fn first_word(buffer: &Buffer) -> Option<String> {
    texts(buffer)
        .first()?
        .split_whitespace()
        .find(|word| word.contains(char::is_alphanumeric))
        .map(str::to_owned)
}

fn starts_on_the_top_row(buffer: &Buffer, word: &str) -> bool {
    let rows = texts(buffer);
    let mut rows = rows
        .iter()
        .map(|row| row.trim_matches(|character: char| !character.is_alphanumeric()));
    let top = rows.next().unwrap_or_default();
    format!("{top}{}", rows.next().unwrap_or_default())
        .find(word)
        .is_some_and(|start| start < top.len())
}

fn scroll_to_text(state: &AppState, width: u16, height: u16) {
    for _ in 0..height {
        if first_word(&drawn(state, width, height)).is_some() {
            return;
        }
        state.scroll_chat(-1);
    }
}

fn stream(state: &mut AppState, id: &str, text: &str) {
    if let Some(message) = state.chat.history.get_mut(&MessageId::new(id))
        && let ConversationItem::Assistant { items } = &mut message.content
    {
        *items = vec![text_item(text)];
    }
    state
        .chat
        .render_cache
        .get_mut()
        .mark_streamed(MessageId::new(id));
}

fn streaming(mut message: Message) -> Message {
    message.status = MessageStatus::Streaming {
        stream_id: StreamId::new("stream"),
    };
    message
}

#[test]
fn scrolling_shows_what_a_layout_of_every_row_would() {
    let mut state = long_chat(8);
    for expanded in [false, true] {
        state.chat.scripts_expanded = expanded;
        state.chat.invalidate();
        for (width, height) in [(80, 20), (31, 7), (120, 60), (12, 3), (60, 1)] {
            state.chat.render_cache.replace(ChatRenderCache::default());
            let last = row_count(&state, width).saturating_sub(usize::from(height));
            let mut top = last;
            assert_eq!(
                drawn(&state, width, height),
                view_of_every_row(&state, width, height, None)
            );
            for rows in [
                -1, -3, -3, 3, -18, -58, 1, 7, -200, 58, -1, 400, -90, 1, 10_000, -10_000, -5, 2,
                18, 36, 10_000, 1, -40, 39, 1,
            ] {
                state.scroll_chat(rows);
                top = top.saturating_add_signed(rows).min(last);
                assert_eq!(
                    drawn(&state, width, height),
                    view_of_every_row(&state, width, height, Some(top)),
                    "{rows} rows to row {top} of a {width}x{height} view"
                );
                assert_eq!(follows_end(&state), rows > 0 && top == last);
            }
        }
    }
}

#[test]
fn several_scrolls_between_frames_add_up() {
    let state = long_chat(8);
    drawn(&state, WIDTH, HEIGHT);
    let last = row_count(&state, WIDTH) - usize::from(HEIGHT);
    for _ in 0..20 {
        state.scroll_chat(-3);
    }
    state.scroll_chat(7);
    assert_eq!(
        drawn(&state, WIDTH, HEIGHT),
        view_of_every_row(&state, WIDTH, HEIGHT, Some(last - 53))
    );
}

#[test]
fn drawing_and_resizing_lay_out_only_the_sections_on_screen() {
    let state = long_chat(60);
    let laid_out = |state: &AppState| {
        let cache = state.chat.render_cache.borrow();
        (cache.laid_out.len(), cache.sections.len())
    };
    for width in [80, 79, 78] {
        drawn(&state, width, HEIGHT);
        let (laid_out, sections) = laid_out(&state);
        assert!(laid_out <= usize::from(HEIGHT) / 2, "{laid_out}");
        assert!(sections >= 60 * 4, "{sections}");
    }
    for _ in 0..40 {
        state.scroll_chat(-10);
        drawn(&state, 78, HEIGHT);
        assert!(laid_out(&state).0 <= usize::from(HEIGHT) / 2);
    }
}

#[test]
fn resizing_keeps_the_text_at_the_top_of_a_scrolled_view() {
    let state = long_chat(12);
    drawn(&state, 80, HEIGHT);
    for _ in 0..12 {
        state.scroll_chat(-23);
        scroll_to_text(&state, 80, HEIGHT);
        let before = drawn(&state, 80, HEIGHT);
        let word = first_word(&before).expect("a word on the top row");
        for width in (24..80).rev().chain(24..100) {
            let view = drawn(&state, width, HEIGHT);
            assert!(
                starts_on_the_top_row(&view, &word),
                "{word} at {width} columns: {:?}",
                texts(&view)
            );
        }
        assert_eq!(drawn(&state, 80, HEIGHT), before);
        assert!(!follows_end(&state));
    }
}

#[test]
fn a_table_above_the_top_row_does_not_shift_it_on_a_resize() {
    let table: String = (0..12)
        .map(|row| {
            let cells = [0, 1, 2].map(|cell| words(&format!("r{row}c{cell}w"), 4));
            format!("| {} |\n", cells.join(" | "))
        })
        .collect();
    let state = chat(vec![reply(&format!(
        "| one | two | three |\n|---|---|---|\n{table}\n{}",
        words("after", 200)
    ))]);
    drawn(&state, 80, HEIGHT);
    while !first_word(&drawn(&state, 80, HEIGHT)).is_some_and(|word| word == "after0") {
        state.scroll_chat(-1);
    }
    for width in (12..80).rev().chain(12..120) {
        let view = drawn(&state, width, HEIGHT);
        assert!(
            starts_on_the_top_row(&view, "after0"),
            "{width} columns: {:?}",
            texts(&view)
        );
    }
}

#[test]
fn resizing_at_the_end_keeps_showing_the_end() {
    let state = long_chat(6);
    for (width, height) in [(80, 20), (79, 20), (40, 9), (41, 30), (120, 60), (80, 20)] {
        assert_eq!(
            drawn(&state, width, height),
            view_of_every_row(&state, width, height, None)
        );
        assert!(follows_end(&state));
    }
}

#[test]
fn a_view_near_the_end_fills_the_screen_and_returns_when_resized_back() {
    let state = long_chat(6);
    drawn(&state, WIDTH, HEIGHT);
    state.scroll_chat(-2);
    let before = screen(&state);
    for (width, height) in [(WIDTH, 30), (100, HEIGHT), (WIDTH + 1, 14)] {
        assert_eq!(
            drawn(&state, width, height),
            view_of_every_row(&state, width, height, None)
        );
    }
    assert_eq!(screen(&state), before);
    assert!(!follows_end(&state));
}

#[test]
fn a_view_pushed_up_by_the_end_stays_put_as_the_chat_grows() {
    let mut state = long_chat(6);
    drawn(&state, WIDTH, HEIGHT);
    state.scroll_chat(-2);
    let before = drawn(&state, WIDTH, 30);
    add(&mut state, chained(36, exchange(6)));
    assert_eq!(drawn(&state, WIDTH, 30), before);
}

#[test]
fn a_short_chat_scrolled_up_stays_at_its_first_row_as_it_grows() {
    let mut state = chat(vec![prompt(words("first", 3))]);
    drawn(&state, WIDTH, HEIGHT);
    state.scroll_chat(-3);
    add(&mut state, chained(1, (0..3).flat_map(exchange).collect()));
    assert_eq!(
        drawn(&state, WIDTH, HEIGHT),
        view_of_every_row(&state, WIDTH, HEIGHT, Some(0))
    );
}

#[test]
fn older_messages_load_without_moving_the_view() {
    let messages = chained(0, (0..10).flat_map(exchange).collect());
    for first in [30, 32, 33, 34] {
        for rows in [0, -5, -30, -10_000] {
            let (older, latest) = messages.split_at(first);
            let mut state = AppState::default();
            add(&mut state, latest.to_vec());
            let tip = state.chat.tip_id.clone();
            drawn(&state, WIDTH, HEIGHT);
            state.scroll_chat(rows);
            let before = screen(&state);
            for page in older.rchunks(7) {
                add(&mut state, page.to_vec());
                state.chat.tip_id.clone_from(&tip);
                let after = screen(&state);
                if rows == -10_000 && first > 32 {
                    assert!(after.first().is_some_and(|row| row.contains("2 scripts")));
                    assert_eq!(after.get(1..), before.get(1..));
                } else {
                    assert_eq!(after, before, "from {first} after {rows}");
                }
            }
        }
    }
}

#[test]
fn the_top_of_the_chat_stays_on_screen_as_older_messages_load() {
    let messages = chained(0, (0..10).flat_map(exchange).collect());
    let (older, latest) = messages.split_at(30);
    let mut state = AppState::default();
    add(&mut state, latest.to_vec());
    let tip = state.chat.tip_id.clone();
    drawn(&state, WIDTH, HEIGHT);
    state.chat.render_cache.get_mut().scroll_to(ChatScroll::Top);
    for page in older.rchunks(7) {
        add(&mut state, page.to_vec());
        state.chat.tip_id.clone_from(&tip);
        assert_eq!(
            drawn(&state, WIDTH, HEIGHT),
            view_of_every_row(&state, WIDTH, HEIGHT, Some(0))
        );
    }
    state.scroll_chat(4);
    assert_eq!(
        drawn(&state, WIDTH, HEIGHT),
        view_of_every_row(&state, WIDTH, HEIGHT, Some(4))
    );
}

#[test]
fn a_streaming_reply_moves_only_a_view_at_the_end() {
    let mut state = long_chat(4);
    add(
        &mut state,
        chained(24, vec![reply("start")])
            .into_iter()
            .map(streaming)
            .collect(),
    );
    drawn(&state, WIDTH, HEIGHT);
    let mut text = String::from("start");
    for step in 0..10 {
        text.push_str(&format!("\n\n{}", words(&format!("s{step}w"), 9)));
        stream(&mut state, &id(24), &text);
        assert_eq!(
            drawn(&state, WIDTH, HEIGHT),
            view_of_every_row(&state, WIDTH, HEIGHT, None)
        );
    }
    for rows in [-4, -20] {
        state.scroll_chat(rows);
        let before = screen(&state);
        for step in 0..10 {
            text.push_str(&format!(" r{step}"));
            stream(&mut state, &id(24), &text);
            assert_eq!(screen(&state), before);
        }
        let narrow = drawn(&state, WIDTH - 7, HEIGHT);
        text.push_str(&format!("\n\n{}", words("late", 30)));
        stream(&mut state, &id(24), &text);
        assert_eq!(drawn(&state, WIDTH - 7, HEIGHT), narrow);
        assert_eq!(screen(&state), before);
    }
    state.scroll_chat(10_000);
    if let Some(message) = state.chat.history.get_mut(&MessageId::new(id(24))) {
        message.status = MessageStatus::Complete;
    }
    state.chat.invalidate();
    assert_eq!(
        drawn(&state, WIDTH, HEIGHT),
        view_of_every_row(&state, WIDTH, HEIGHT, None)
    );
    assert!(state.chat.render_cache.borrow().streams.is_empty());
}

#[test]
fn a_streamed_link_target_does_not_move_the_view_on_a_resize() {
    let mut text = format!("{}\n\n{}", "[docs] ".repeat(12), words("after", 200));
    let mut state = AppState::default();
    add(
        &mut state,
        chained(0, vec![reply(&text)])
            .into_iter()
            .map(streaming)
            .collect(),
    );
    drawn(&state, WIDTH, HEIGHT);
    state.scroll_chat(-8);
    drawn(&state, WIDTH - 7, HEIGHT);
    text.push_str("\n\n[docs]: https://example.com/a\n");
    stream(&mut state, &id(0), &text);
    let word = first_word(&drawn(&state, WIDTH - 7, HEIGHT)).expect("a word on the top row");
    assert!(word.starts_with("after"), "{word}");
    for width in [WIDTH - 8, WIDTH, WIDTH + 20, WIDTH - 7] {
        let view = drawn(&state, width, HEIGHT);
        assert!(
            starts_on_the_top_row(&view, &word),
            "{word} at {width} columns: {:?}",
            texts(&view)
        );
    }
}

#[test]
fn resizing_back_while_a_reply_streams_returns_to_the_same_row() {
    let mut text = words("start", 200);
    let mut state = AppState::default();
    add(
        &mut state,
        chained(0, vec![reply(&text)])
            .into_iter()
            .map(streaming)
            .collect(),
    );
    drawn(&state, WIDTH, HEIGHT);
    for step in 0..6 {
        state.scroll_chat(-1);
        let before = screen(&state);
        for width in [WIDTH - 7, WIDTH - 19, WIDTH + 11] {
            drawn(&state, width, HEIGHT);
            text.push_str(&format!(" r{step}w{width}"));
            stream(&mut state, &id(0), &text);
            drawn(&state, width, HEIGHT);
        }
        assert_eq!(screen(&state), before);
    }
}

#[test]
fn a_script_card_above_the_view_changes_without_moving_it() {
    let mut contents: Vec<_> = (0..2).flat_map(exchange).collect();
    contents.push(ConversationItem::Assistant {
        items: vec![call_item("live", "cargo build")],
    });
    contents.push(prompt(words("later", 200)));
    let mut state = chat(contents);
    let started = std::time::Instant::now();
    state.turn.script_clock = Some(started);
    drawn(&state, WIDTH, HEIGHT);
    state.scroll_chat(-3);
    let before = screen(&state);

    for tail in 1..=3 {
        state.turn.running_scripts.insert(
            String::from("live"),
            RunningScript {
                started,
                timeout: std::time::Duration::from_secs(300),
                tail: (0..tail)
                    .map(|line| kraai_runtime::ScriptOutputLine {
                        stream: kraai_execution_types::ScriptOutputStream::Stdout,
                        text: format!("line {line}"),
                    })
                    .collect(),
            },
        );
        state.chat.invalidate_cards();
        assert_eq!(screen(&state), before);
    }
    state.scroll_chat(-20);
    assert!(screen(&state).iter().any(|row| row.contains("line 2")));
}

#[test]
fn a_growing_run_time_does_not_shift_the_source_of_a_running_script_on_a_resize() {
    let source: Vec<_> = (0..40).map(|line| format!("echo line{line}")).collect();
    let mut state = chat(vec![ConversationItem::Assistant {
        items: vec![call_item("live", &source.join("\n"))],
    }]);
    let started = std::time::Instant::now();
    state.turn.running_scripts.insert(
        String::from("live"),
        RunningScript {
            started,
            timeout: std::time::Duration::from_secs(300),
            tail: Vec::new(),
        },
    );
    state.turn.script_clock = Some(started);
    drawn(&state, WIDTH, HEIGHT);
    state.scroll_chat(-15);
    let top = screen(&state).first().cloned();
    for (seconds, width) in [
        (9, WIDTH - 1),
        (10, WIDTH - 1),
        (10, WIDTH),
        (100, WIDTH - 2),
    ] {
        state.turn.script_clock = Some(started + std::time::Duration::from_secs(seconds));
        state.chat.invalidate_cards();
        let view = texts(&drawn(&state, width, HEIGHT));
        assert_eq!(
            view.first().map(|row| row.trim_end()),
            top.as_deref().map(str::trim_end),
            "{width} columns after {seconds} seconds"
        );
    }
}

#[test]
fn a_finished_script_leaves_the_next_section_at_the_top() {
    let mut contents: Vec<_> = (0..2).flat_map(exchange).collect();
    contents.push(ConversationItem::Assistant {
        items: vec![call_item("live", "cargo build")],
    });
    let mut state = chat(contents);
    add(
        &mut state,
        chained(13, vec![prompt(words("later", 200)), reply("end")]),
    );
    drawn(&state, WIDTH, HEIGHT);
    while !screen(&state)
        .first()
        .is_some_and(|row| row.contains("not started"))
    {
        state.scroll_chat(-1);
    }
    let result = message("message-0012-result", Some(&id(12)), {
        script_result("live", "built")
    });
    if let Some(later) = state.chat.history.get_mut(&MessageId::new(id(13))) {
        later.parent_id = Some(result.id.clone());
    }
    state.chat.history.insert(result.id.clone(), result);
    state.chat.invalidate();
    let after = screen(&state);
    assert!(
        after.first().is_some_and(|row| row.contains("1 script")),
        "{after:?}"
    );
    assert!(after.iter().any(|row| row.contains("later0")));
}

#[test]
fn expanding_and_collapsing_scripts_keeps_the_section_at_the_top() {
    let mut state = long_chat(8);
    drawn(&state, WIDTH, HEIGHT);
    state.scroll_chat(-40);
    while !screen(&state)
        .first()
        .is_some_and(|row| row.contains("2 scripts"))
    {
        state.scroll_chat(-1);
    }
    let collapsed = screen(&state);
    let toggle = |state: &mut AppState| {
        state.chat.scripts_expanded = !state.chat.scripts_expanded;
        state.chat.invalidate();
    };

    toggle(&mut state);
    let expanded = screen(&state);
    assert!(
        expanded.first().is_some_and(|row| row.contains("exit 0")),
        "{expanded:?}"
    );
    state.scroll_chat(6);
    toggle(&mut state);
    assert_eq!(screen(&state), collapsed);

    state.scroll_chat(10_000);
    for _ in 0..2 {
        toggle(&mut state);
        assert_eq!(
            drawn(&state, WIDTH, HEIGHT),
            view_of_every_row(&state, WIDTH, HEIGHT, None)
        );
        assert!(follows_end(&state));
    }
}

#[test]
fn a_queued_message_that_is_sent_keeps_its_place() {
    let mut state = long_chat(2);
    let queued = words("queued", 200);
    state.chat.optimistic_messages.push(OptimisticMessage {
        local_id: String::from("local-user-1"),
        content: queued.clone(),
        content_key: queued.clone(),
        occurrence: 1,
        is_queued: true,
    });
    state.chat.invalidate();
    drawn(&state, WIDTH, HEIGHT);
    assert!(screen(&state).iter().any(|row| row.contains("[queued]")));
    state.scroll_chat(-4);
    let before = screen(&state);

    state.chat.optimistic_messages.clear();
    add(
        &mut state,
        chained(12, vec![prompt(queued), reply("answer")]),
    );
    assert_eq!(screen(&state), before);
}

#[test]
fn removing_the_messages_on_screen_shows_the_end_of_the_rest() {
    let mut state = long_chat(4);
    drawn(&state, WIDTH, HEIGHT);
    state.scroll_chat(-5);
    drawn(&state, WIDTH, HEIGHT);
    for index in 12..24 {
        state.chat.history.remove(&MessageId::new(id(index)));
    }
    state.chat.tip_id = Some(id(11));
    state.chat.invalidate();
    assert_eq!(
        drawn(&state, WIDTH, HEIGHT),
        view_of_every_row(&state, WIDTH, HEIGHT, None)
    );

    state.chat.history.clear();
    state.chat.tip_id = None;
    state.chat.invalidate();
    assert_eq!(
        drawn(&state, WIDTH, HEIGHT),
        Buffer::empty(Rect::new(0, 0, WIDTH, HEIGHT))
    );
    state.scroll_chat(-3);
    state.scroll_chat(3);
    assert!(follows_end(&state));
}

#[test]
fn a_view_without_rows_or_columns_can_still_scroll() {
    let state = long_chat(3);
    for (width, height) in [(0, 0), (0, 5), (5, 0), (1, 1), (2, 5)] {
        drawn(&state, width, height);
        for rows in [-3, -10_000, 1, 10_000] {
            state.scroll_chat(rows);
            drawn(&state, width, height);
        }
    }
    assert_eq!(
        drawn(&state, WIDTH, HEIGHT),
        view_of_every_row(&state, WIDTH, HEIGHT, None)
    );
}
