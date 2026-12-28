use kraai_sandbox::{OutputEvent, OutputStream};

use super::super::OutputValue;
use super::{Limits, Marker, OutputFiles, OutputFrame, RenderTargets, RenderedOutput, render};

fn targets(directory: &std::path::Path) -> RenderTargets {
    RenderTargets {
        files: OutputFiles {
            stdout: directory.join("run.stdout"),
            stderr: directory.join("run.stderr"),
        },
        limits: Limits::default(),
        events: None,
        live_output: None,
        hints: None,
    }
}

fn event(stream: OutputStream, bytes: &[u8]) -> OutputEvent {
    OutputEvent {
        stream,
        bytes: bytes.to_vec(),
    }
}

#[tokio::test]
async fn markers_are_replaced_by_frames_that_arrive_later_even_when_split() {
    let marker = Marker::random();
    let (frames_tx, frames) = tokio::sync::mpsc::channel(8);
    let (raw_tx, raw) = tokio::sync::mpsc::channel(8);
    let (events_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let directory = tempfile::tempdir().unwrap();
    let mut targets = targets(directory.path());
    targets.events = Some(events_tx);
    let task = tokio::spawn(render(marker.clone(), frames, raw, targets));

    let value = marker.encode(1);
    let (head, tail) = value.split_at(5);
    let mut first = b"before\n".to_vec();
    first.extend_from_slice(head);
    raw_tx.send(event(OutputStream::Stdout, &first)).await.ok();
    let mut second = tail.to_vec();
    second.extend_from_slice(b"\n");
    second.extend(marker.encode(3));
    second.extend_from_slice(b"\n\x1eplain\n");
    raw_tx.send(event(OutputStream::Stdout, &second)).await.ok();
    raw_tx
        .send(event(OutputStream::Stderr, &marker.encode(9)))
        .await
        .ok();
    tokio::task::yield_now().await;
    for frame in [
        OutputFrame::Value {
            id: 1,
            value: OutputValue::Int(4),
        },
        OutputFrame::Items {
            list: 2,
            values: vec![OutputValue::Int(5)],
        },
        OutputFrame::Items {
            list: 2,
            values: vec![OutputValue::Int(6)],
        },
        OutputFrame::ListEnd { id: 3, list: 2 },
        OutputFrame::Items {
            list: 4,
            values: vec![OutputValue::Text("cut off".into())],
        },
    ] {
        frames_tx.send(frame).await.ok();
    }
    drop(raw_tx);
    drop(frames_tx);

    let RenderedOutput { stdout, stderr, .. } = task.await.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&stdout),
        "before\n4\n[2]: 5,6\n\x1eplain\n[1]: cut off\n"
    );
    assert!(stderr.is_empty());
    let mut streamed = Vec::new();
    while let Some(event) = events.recv().await {
        if event.stream == OutputStream::Stdout {
            streamed.extend(event.bytes);
        }
    }
    assert_eq!(streamed, stdout);
}

#[tokio::test]
async fn long_streams_report_their_real_size_and_save_every_byte() {
    let directory = tempfile::tempdir().unwrap();
    let (_frames_tx, frames) = tokio::sync::mpsc::channel(1);
    let (raw_tx, raw) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(render(
        Marker::random(),
        frames,
        raw,
        targets(directory.path()),
    ));
    let line = b"0123456789abcdef\n";
    let mut stdout = Vec::new();
    while stdout.len() <= kraai_sandbox::MAX_CAPTURE_BYTES * 3 {
        stdout.extend_from_slice(line);
        raw_tx.send(event(OutputStream::Stdout, line)).await.ok();
    }
    raw_tx
        .send(event(OutputStream::Stderr, b"short\n"))
        .await
        .ok();
    drop(raw_tx);

    let rendered = task.await.unwrap();
    assert!(rendered.stdout.len() < stdout.len());
    assert_eq!(rendered.byte_counts.stdout, stdout.len() as u64);
    assert_eq!(rendered.byte_counts.stderr, 6);
    assert_eq!(
        std::fs::read(directory.path().join("run.stdout")).unwrap(),
        stdout
    );
    assert!(!directory.path().join("run.stderr").exists());
}

#[tokio::test]
async fn long_lists_are_saved_whole_and_leave_no_spool_behind() {
    let directory = tempfile::tempdir().unwrap();
    let marker = Marker::random();
    let (frames_tx, frames) = tokio::sync::mpsc::channel(8);
    let (raw_tx, raw) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(render(
        marker.clone(),
        frames,
        raw,
        targets(directory.path()),
    ));
    let rows = 50_000;
    for start in (0..rows).step_by(1_000) {
        let values = (start..start + 1_000).map(OutputValue::Int).collect();
        frames_tx
            .send(OutputFrame::Items { list: 7, values })
            .await
            .ok();
    }
    frames_tx
        .send(OutputFrame::ListEnd { id: 1, list: 7 })
        .await
        .ok();
    let mut placed = marker.encode(1);
    placed.push(b'\n');
    raw_tx.send(event(OutputStream::Stdout, &placed)).await.ok();
    drop(raw_tx);
    drop(frames_tx);

    let rendered = task.await.unwrap();
    let saved = std::fs::read_to_string(directory.path().join("run.stdout")).unwrap();
    let mut expected = format!("[{rows}]:");
    for index in 0..rows {
        expected.push_str(&format!("\n  - {index}"));
    }
    expected.push('\n');
    assert_eq!(saved, expected);
    assert_eq!(rendered.byte_counts.stdout, expected.len() as u64);
    assert!(rendered.stdout.starts_with(b"[50000]:\n  - 0\n"));
    let left: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["run.stdout"]);
}

#[tokio::test]
async fn a_spilled_list_without_its_marker_is_removed_when_output_closes() {
    let directory = tempfile::tempdir().unwrap();
    let marker = Marker::random();
    let (frames_tx, frames) = tokio::sync::mpsc::channel(3);
    let (raw_tx, raw) = tokio::sync::mpsc::channel(1);
    let (events_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let mut targets = targets(directory.path());
    let spool = super::spool_path(&targets.files.stdout, 7);
    targets.events = Some(events_tx);
    let task = tokio::spawn(render(marker.clone(), frames, raw, targets));
    for frame in [
        OutputFrame::Items {
            list: 7,
            values: vec![OutputValue::Text(
                "x".repeat(super::CHANNEL_DISPLAY_LIMIT + 1),
            )],
        },
        OutputFrame::ListEnd { id: 1, list: 7 },
        OutputFrame::Value {
            id: 2,
            value: OutputValue::Int(42),
        },
    ] {
        frames_tx.send(frame).await.unwrap();
    }
    drop(frames_tx);
    raw_tx
        .send(event(OutputStream::Stdout, &marker.encode(2)))
        .await
        .unwrap();
    assert_eq!(events.recv().await.unwrap().bytes, b"42");
    assert!(spool.exists());
    drop(raw_tx);

    let rendered = task.await.unwrap();
    assert_eq!(rendered.stdout, b"42");
    assert!(!spool.exists());
}
