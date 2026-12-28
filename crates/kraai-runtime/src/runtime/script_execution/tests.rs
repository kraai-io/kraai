use super::*;
use color_eyre::eyre::ensure;
use tokio::time::Instant;

#[tokio::test(start_paused = true)]
async fn output_reaches_clients_as_a_tail_at_most_ten_times_a_second() {
    let events = RuntimeEventSender::new(16);
    let mut received = events.subscribe();
    let (output, tail) = live_output_channel();
    let sink = TailSink {
        events,
        session_id: SessionId::new("session"),
        call_id: String::from("call"),
    };
    let task = tokio::spawn(sink.forward(tail));
    let mut next_tail = async || -> Result<(Vec<String>, Instant)> {
        let event = received.recv().await?.event;
        let crate::Event::ScriptOutputTail {
            session_id,
            call_id,
            lines,
        } = event
        else {
            return Err(eyre!("unexpected event {event:?}"));
        };
        ensure!(session_id.as_str() == "session" && call_id == "call");
        Ok((
            lines.into_iter().map(|line| line.text).collect(),
            Instant::now(),
        ))
    };

    let start = Instant::now();
    output(OutputStream::Stdout, b"one\n");
    assert!(next_tail().await.unwrap() == (vec![String::from("one")], start));
    output(OutputStream::Stdout, b"two\n");
    output(OutputStream::Stderr, b"three\n");
    let (lines, at) = next_tail().await.unwrap();
    assert!(lines == ["one", "two", "three"], "{lines:?}");
    assert!(at == start + TAIL_INTERVAL);

    for n in 0..10_000 {
        output(OutputStream::Stdout, format!("item {n}\n").as_bytes());
    }
    output(OutputStream::Stderr, b"working\rstill working");
    let (lines, at) = next_tail().await.unwrap();
    assert_eq!(at, start + TAIL_INTERVAL * 2);
    assert_eq!(lines.len(), 8);
    assert_eq!(lines.first().unwrap(), "item 9993");
    assert_eq!(lines.last().unwrap(), "still working");

    drop(output);
    task.await.unwrap();
    assert!(received.try_recv().is_err());
}
