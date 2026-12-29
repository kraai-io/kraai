use super::*;
use futures::stream;
use kraai_types::AssistantPhase::{Commentary, FinalAnswer};

fn text(item: &str, delta: &str) -> ProviderStreamEvent {
    ProviderStreamEvent::TextDelta {
        item_id: item.to_owned(),
        phase: FinalAnswer,
        delta: delta.to_owned(),
    }
}

#[tokio::test]
async fn ready_text_preserves_boundaries_errors_and_pending_input() {
    let mut events = stream::iter([
        Ok(text("a", "β")),
        Ok(text("a", "😀")),
        Ok(text("b", "next")),
        Ok(ProviderStreamEvent::TextDelta {
            item_id: "b".into(),
            phase: Commentary,
            delta: "note".into(),
        }),
        Err(color_eyre::eyre::eyre!("interrupted")),
        Ok(text("b", "tail")),
    ])
    .chain(stream::pending())
    .boxed()
    .peekable();
    let mut output = String::from("a");
    append_ready_text(&mut events, "a", FinalAnswer, &mut output);
    assert_eq!(output, "aβ😀");
    append_ready_text(&mut events, "b", FinalAnswer, &mut output);
    assert_eq!(output, "aβ😀next");
    append_ready_text(&mut events, "b", Commentary, &mut output);
    assert_eq!(output, "aβ😀nextnote");
    assert_eq!(
        events.next().await.unwrap().unwrap_err().to_string(),
        "interrupted"
    );
    append_ready_text(&mut events, "b", FinalAnswer, &mut output);
    assert_eq!(output, "aβ😀nextnotetail");
}

#[tokio::test]
async fn ready_text_bounds_bytes_and_events_and_preserves_eof() {
    let mut events = stream::iter((0..40).map(|_| Ok(text("a", "x"))))
        .chain(stream::once(async {
            Ok(text("a", &"y".repeat(16 * 1024)))
        }))
        .boxed()
        .peekable();
    let mut output = String::from("x");
    append_ready_text(&mut events, "a", FinalAnswer, &mut output);
    assert_eq!(output, "x".repeat(32));
    append_ready_text(&mut events, "a", FinalAnswer, &mut output);
    assert_eq!(output, "x".repeat(41));
    let mut tail = String::new();
    append_ready_text(&mut events, "a", FinalAnswer, &mut tail);
    assert_eq!(tail, "y".repeat(16 * 1024));
    assert!(events.next().await.is_none());
}
