use super::*;
use crate::terminal_cursor::CursorStyle;

#[test]
fn idle_composer_has_no_deadline_even_after_streaming_stops_mid_blink() {
    let start = Instant::now();
    let at = |millis| start + Duration::from_millis(millis);
    for code in 0..=6 {
        let mut state = AppState::default();
        state.cursor_preferences.style = CursorStyle::from_report(code);
        let mut frames = frame_pacer::FramePacer::default();
        let mut cursor = cursor::CursorBlink::default();
        let cursor_override = CursorOverride::default();
        let mut output = Vec::new();
        let mut update = |state: &AppState, cursor: &mut cursor::CursorBlink, now| {
            state
                .update_cursor(cursor, &cursor_override, &mut output, now, false)
                .unwrap()
        };

        assert!(!update(&state, &mut cursor, start));
        frames.drawn(start);
        assert_eq!(state.event_timeout(start, &cursor, &frames), None);

        state.turn.is_streaming = true;
        assert!(!update(&state, &mut cursor, at(100)));
        assert!(state.event_timeout(at(100), &cursor, &frames).is_some());
        let blinking = matches!(code, 0 | 3 | 5);
        assert_eq!(update(&state, &mut cursor, at(600)), blinking);
        assert_eq!(cursor.hidden, blinking);

        state.turn.is_streaming = false;
        assert_eq!(update(&state, &mut cursor, at(650)), blinking);
        assert!(!cursor.hidden);
        frames.drawn(at(650));
        for millis in [650, 1100, 1600, 60_000] {
            assert_eq!(state.event_timeout(at(millis), &cursor, &frames), None);
            assert!(!update(&state, &mut cursor, at(millis)));
        }
    }
}
