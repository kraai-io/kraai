use super::*;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn answer(text: &str) -> ImageSupport {
    let mut support = ImageSupport::default();
    support.reply.request(b"", 1, &mut Vec::new());
    let alt = |ch| CrosstermEvent::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT));
    let events = std::iter::once(alt('_'))
        .chain(text.chars().map(|ch| {
            let modifiers = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            CrosstermEvent::Key(KeyEvent::new(KeyCode::Char(ch), modifiers))
        }))
        .chain([alt('\\')]);
    for event in events {
        assert!(matches!(support.filter(event), FilteredEvent::Consumed));
    }
    let typed = CrosstermEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(matches!(support.filter(typed), FilteredEvent::Pass(_)));
    support
}

#[test]
fn only_an_ok_turns_pictures_on() {
    assert!(answer("Gi=31;OK").accepted);
    assert!(!answer("Gi=31;ENOTSUPPORTED:no graphics").accepted);
}

#[test]
fn terminals_that_take_the_query_for_a_title_are_not_asked() {
    for (term, skipped) in [
        (None, false),
        (Some("xterm-ghostty"), false),
        (Some("xterm-256color"), false),
        (Some("tmux-256color"), true),
        (Some("screen.xterm-256color"), true),
    ] {
        assert_eq!(titles_windows(term), skipped, "{term:?}");
    }
}
