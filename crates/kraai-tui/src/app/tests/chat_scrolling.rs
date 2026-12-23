use super::*;

const HEIGHT: u16 = 20;

fn wheel(harness: &mut TestHarness, kind: MouseEventKind) {
    harness.app.handle_mouse_event(MouseEvent {
        kind,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
}

fn append_rows(harness: &mut TestHarness, id: &str, text: &str) {
    let id = MessageId::new(id);
    harness.app.state.chat.history.insert(
        id.clone(),
        Message {
            id,
            parent_id: Some(MessageId::new("numbered")),
            content: kraai_types::ConversationItem::User {
                content: text.to_owned().into(),
            },
            status: MessageStatus::Complete,
            agent_profile_id: None,
            generation: None,
        },
    );
    harness.app.state.chat.invalidate();
}

#[test]
fn wheel_scrolling_moves_three_rows_and_resumes_following_at_the_bottom() {
    let mut harness = test_harness();
    show_numbered_chat(&mut harness, 100);
    assert_eq!(top_row(&harness, HEIGHT), "row 80");

    for (kind, top) in [
        (MouseEventKind::ScrollUp, "row 77"),
        (MouseEventKind::ScrollUp, "row 74"),
        (MouseEventKind::ScrollDown, "row 77"),
    ] {
        wheel(&mut harness, kind);
        assert_eq!(top_row(&harness, HEIGHT), top);
    }
    append_rows(&mut harness, "one", "more");
    assert_eq!(top_row(&harness, HEIGHT), "row 77");
    for _ in 0..3 {
        wheel(&mut harness, MouseEventKind::ScrollDown);
    }
    append_rows(&mut harness, "one", "more\nand more\nlast");
    assert!(chat_rows(&harness, HEIGHT).contains(&String::from("last")));

    key(&mut harness, KeyCode::Home);
    wheel(&mut harness, MouseEventKind::ScrollUp);
    assert_eq!(chat_rows(&harness, HEIGHT).get(1).unwrap(), "row 1");

    harness.app.state.mode = UiMode::Model;
    wheel(&mut harness, MouseEventKind::ScrollDown);
    assert_eq!(chat_rows(&harness, HEIGHT).get(1).unwrap(), "row 1");
}

#[test]
fn page_keys_follow_the_height_of_the_chat() {
    for height in [1_u16, 2, 20, 50] {
        let mut harness = test_harness();
        show_numbered_chat(&mut harness, 200);
        let bottom = 200 - usize::from(height);
        let step = usize::from(height.saturating_sub(2).max(1));
        let bottom_row = top_row(&harness, height);

        key(&mut harness, KeyCode::PageUp);
        assert_eq!(
            top_row(&harness, height),
            format!("row {}", bottom - step),
            "{height} rows"
        );
        key(&mut harness, KeyCode::PageDown);
        assert_eq!(top_row(&harness, height), bottom_row);
        append_rows(&mut harness, "one", "last");
        let rows = chat_rows(&harness, height + 1);
        assert!(rows.contains(&String::from("last")), "{rows:?}");
    }
}

#[test]
fn home_and_end_jump_to_the_ends_of_the_chat() {
    let mut harness = test_harness();
    show_numbered_chat(&mut harness, 100);
    chat_rows(&harness, HEIGHT);
    key(&mut harness, KeyCode::Home);
    append_rows(&mut harness, "one", "last");
    assert_eq!(chat_rows(&harness, HEIGHT).get(1).unwrap(), "row 1");
    key(&mut harness, KeyCode::End);
    assert!(chat_rows(&harness, HEIGHT).contains(&String::from("last")));
}

#[test]
fn scrolling_reaches_rows_beyond_the_u16_range() {
    let mut harness = test_harness();
    show_numbered_chat(&mut harness, 70_000);
    assert_eq!(top_row(&harness, HEIGHT), "row 69980");
    key(&mut harness, KeyCode::PageUp);
    assert_eq!(top_row(&harness, HEIGHT), "row 69962");
}
