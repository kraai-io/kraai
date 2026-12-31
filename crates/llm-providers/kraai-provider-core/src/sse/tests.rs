use super::*;
use futures::TryStreamExt;
use std::mem::DropGuard;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

async fn collect_chunks(payload: &[u8], chunk_size: usize) -> Vec<Result<SseEvent>> {
    let chunks = payload.chunks(chunk_size).map(Ok);
    sse_events(stream::iter(chunks)).collect().await
}

#[tokio::test]
async fn fragmented_empty_data_and_whitespace_keep_event_boundaries() {
    let payload = "\n: keepalive\r\ndata:\n\ndata:\ndata:\n\n\
            data: \u{2003}\t hello  \r\nignored: value\n\ndata: final\r";
    for chunk_size in 1..=payload.len() {
        let events = collect_chunks(payload.as_bytes(), chunk_size)
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            events,
            vec![
                SseEvent::Data(String::new()),
                SseEvent::Data(String::from("\n")),
                SseEvent::Data(String::from("hello  ")),
                SseEvent::Data(String::from("final")),
            ],
            "chunk size {chunk_size}",
        );
    }
}

#[tokio::test]
async fn bare_cr_dispatches_without_waiting_for_lf_or_eof() {
    let payload = b"data: first\r\rdata: second\r\ndata: third\n\rdata: [DONE]\r\r";
    for size in 1..=payload.len() {
        let source = stream::iter(payload.chunks(size).map(Ok)).chain(stream::pending());
        let events = kraai_test_support::hang_guard(sse_events(source).try_collect::<Vec<_>>())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            events,
            [
                SseEvent::Data("first".into()),
                SseEvent::Data("second\nthird".into()),
                SseEvent::Done,
            ],
            "chunk size {size}",
        );
    }
}

#[tokio::test]
async fn done_discards_invalid_and_oversized_trailing_data() {
    let mut payload = b"data: first\n\ndata: [DONE]\n\n".to_vec();
    payload.extend(std::iter::repeat_n(0xff, MAX_SSE_EVENT_BYTES + 1));
    for chunk_size in [1, 4096, payload.len()] {
        let events = collect_chunks(&payload, chunk_size)
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            events,
            vec![SseEvent::Data(String::from("first")), SseEvent::Done],
        );
    }
}

#[tokio::test]
async fn invalid_utf8_keeps_original_error_bytes_after_line_ending_removal() {
    for ending in [b"\r\n".as_slice(), b"\r", b""] {
        let mut payload = b": invalid \xff".to_vec();
        payload.extend_from_slice(ending);
        for chunk_size in 1..=payload.len() {
            let events = collect_chunks(&payload, chunk_size).await;
            assert_eq!(events.len(), 1);
            let error = events
                .first()
                .expect("one error")
                .as_ref()
                .expect_err("invalid UTF-8 should fail");
            let error = error
                .downcast_ref::<std::string::FromUtf8Error>()
                .expect("original owned UTF-8 error type");
            assert_eq!(error.as_bytes(), b": invalid \xff");
        }
    }
}

#[tokio::test]
async fn line_limit_counts_carriage_return_and_excludes_newline() {
    let data = "x".repeat(MAX_SSE_EVENT_BYTES - "data:".len());
    for ending in ["", "\n", "\r\n"] {
        let payload = format!("data:{data}{ending}");
        for chunk_size in [7, 4096, payload.len()] {
            let mut events = collect_chunks(payload.as_bytes(), chunk_size).await;
            assert_eq!(events.len(), 1);
            let event = events.pop().expect("one event");
            if ending == "\r\n" {
                assert_eq!(
                    event.expect_err("CR exceeds line limit").to_string(),
                    format!("SSE line exceeds the {MAX_SSE_EVENT_BYTES}-byte limit"),
                );
            } else {
                assert_eq!(event.unwrap(), SseEvent::Data(data.clone()));
            }
        }
    }
}

#[tokio::test]
async fn multiline_limit_counts_separators_and_resets_after_dispatch() {
    let first = "x".repeat(MAX_SSE_EVENT_BYTES / 2);
    let second = "y".repeat(MAX_SSE_EVENT_BYTES - first.len() - 1);
    for extra in ["", "z"] {
        let payload = format!("data:{first}\ndata:{second}{extra}\n\ndata:\n\n");
        for chunk_size in [31, 4096, payload.len()] {
            let events = collect_chunks(payload.as_bytes(), chunk_size).await;
            if extra.is_empty() {
                let events = events.into_iter().collect::<Result<Vec<_>>>().unwrap();
                assert_eq!(
                    events,
                    vec![
                        SseEvent::Data(format!("{first}\n{second}")),
                        SseEvent::Data(String::new()),
                    ],
                );
            } else {
                assert_eq!(events.len(), 1);
                assert_eq!(
                    events
                        .into_iter()
                        .next()
                        .expect("one error")
                        .expect_err("separator exceeds event limit")
                        .to_string(),
                    format!("SSE event exceeds the {MAX_SSE_EVENT_BYTES}-byte limit"),
                );
            }
        }
    }
}

#[tokio::test]
async fn dropping_stream_releases_pending_transport() {
    let dropped = AtomicBool::new(false);
    let signal = DropGuard::new(&dropped, |dropped| dropped.store(true, Ordering::Release));
    let source = stream::poll_fn(move |_| {
        let _ = &signal;
        Poll::<Option<std::result::Result<bytes::Bytes, reqwest::Error>>>::Pending
    });
    let mut events = sse_events(source);

    assert!(futures::poll!(events.next()).is_pending());
    assert!(!dropped.load(Ordering::Acquire));
    drop(events);
    assert!(dropped.load(Ordering::Acquire));
}

#[tokio::test]
async fn reads_on_demand_and_drops_transport_before_returning_terminal_item() {
    for (tail, expected) in [
        (b"data: [DONE]\n\n".as_slice(), Some(SseEvent::Done)),
        (b"data: last", Some(SseEvent::Data("last".into()))),
        (b"data: \xff\n", None),
    ] {
        let polls = &AtomicUsize::new(0);
        let dropped = AtomicBool::new(false);
        let signal = DropGuard::new(&dropped, |dropped| dropped.store(true, Ordering::Release));
        let payload = [b"data: second\n\n".as_slice(), tail].concat();
        let mut chunks = [b"data: first\n\n".as_slice(), payload.as_slice()].into_iter();
        let source = stream::poll_fn(move |_| {
            let _ = &signal;
            polls.fetch_add(1, Ordering::Relaxed);
            Poll::Ready(chunks.next().map(Ok))
        });
        let mut events = sse_events(source);
        assert_eq!(polls.load(Ordering::Relaxed), 0);
        for (count, value) in [(1, "first"), (2, "second")] {
            assert_eq!(
                events.next().await.unwrap().unwrap(),
                SseEvent::Data(value.into())
            );
            assert_eq!(polls.load(Ordering::Relaxed), count);
            assert!(!dropped.load(Ordering::Acquire));
        }

        let item = events.next().await.unwrap();
        assert!(dropped.load(Ordering::Acquire));
        if let Some(event) = expected {
            assert_eq!(item.unwrap(), event);
        } else {
            let error = item.unwrap_err();
            let utf8 = error.downcast_ref::<std::string::FromUtf8Error>().unwrap();
            assert_eq!(utf8.as_bytes(), b"data: \xff");
        }
        assert!(events.next().await.is_none());
    }
}

#[tokio::test]
async fn yields_for_empty_chunks_and_large_coalesced_input() {
    let empty = std::iter::repeat_n(b"".as_slice(), DECODE_BUDGET / MIN_DECODE_COST);
    let mut bytes = vec![b'\n'];
    bytes.extend(std::iter::repeat_n(b':', DECODE_BUDGET));
    bytes.extend_from_slice(b"\r\ndata: second\n\n");
    let chunks = std::iter::once(b"data: ready\n\ndata: first\r".as_slice())
        .chain(empty)
        .chain([bytes.as_slice()])
        .map(Ok);
    let mut events = sse_events(stream::iter(chunks));
    assert!(matches!(
        futures::poll!(events.next()),
        Poll::Ready(Some(Ok(SseEvent::Data(value)))) if value == "ready"
    ));
    assert!(futures::poll!(events.next()).is_pending());
    assert!(futures::poll!(events.next()).is_pending());
    assert_eq!(
        events.next().await.unwrap().unwrap(),
        SseEvent::Data("first\nsecond".into())
    );
    assert!(events.next().await.is_none());
}

#[tokio::test]
async fn coalesced_and_fragmented_short_lines_emit_the_same_events() {
    let mut payload = String::from(": keepalive\r\n");
    let mut expected = Vec::new();
    for index in 0..128 {
        payload.push_str(&format!("data: {index}\r\ndata: continuation\r\n\r\n"));
        expected.push(SseEvent::Data(format!("{index}\ncontinuation")));
    }
    payload.push_str("data: café");
    expected.push(SseEvent::Data(String::from("café")));

    for chunk_size in [1, 7, payload.len()] {
        let actual = collect_chunks(payload.as_bytes(), chunk_size)
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(actual, expected, "chunk size {chunk_size}");
    }
}

#[tokio::test]
async fn emits_done_and_stops_without_waiting_for_transport_eof() {
    let source = stream::iter([Ok(b"data: [DONE]\n\n".as_slice())]).chain(stream::pending());
    let mut events = sse_events(source);
    let done = kraai_test_support::hang_guard(events.next()).await.unwrap();
    assert!(matches!(done, Some(Ok(SseEvent::Done))));
    assert!(matches!(futures::poll!(events.next()), Poll::Ready(None)));
}

#[tokio::test]
async fn rejects_oversized_sse_lines() {
    let mut line = b"data: ".to_vec();
    line.extend(std::iter::repeat_n(b'x', MAX_SSE_EVENT_BYTES + 1));

    let mut events = sse_events(stream::iter([Ok(bytes::Bytes::from(line))]));
    let error = events.next().await.expect("missing error");
    assert!(
        error
            .expect_err("oversized line should fail")
            .to_string()
            .contains("SSE line exceeds")
    );
    assert!(events.next().await.is_none());
}

#[tokio::test]
async fn streaming_client_times_out_when_body_stalls() {
    use kraai_io::http::{HttpTimeouts, client_builder};
    use kraai_test_support::http;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut listener = http::Listener::bind(http::PATH).await.unwrap();
    let url = listener.url().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = stream.read(&mut request).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\nd\r\ndata: hello\n\n\r\n",
            )
            .await
            .unwrap();
        stream.flush().await.unwrap();
        std::future::pending::<()>().await;
    });
    let client = client_builder(
        HttpTimeouts {
            connect: Some(kraai_test_support::HANG_TIMEOUT),
            read: Some(kraai_test_support::HANG_TIMEOUT),
            request: None,
        },
        reqwest::redirect::Policy::default(),
    )
    .tls_certs_only([])
    .build()
    .unwrap();

    let response = client.get(url).send().await.unwrap();
    tokio::time::pause();
    let mut body = stream_sse_data(response);
    assert_eq!(
        body.next().await.unwrap().unwrap(),
        SseEvent::Data("hello".into())
    );
    let error = body.next().await.unwrap().unwrap_err();

    assert!(matches!(
        error.downcast_ref::<crate::ProviderError>(),
        Some(crate::ProviderError::StreamInterrupted(_))
    ));
    assert!(
        error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_timeout)
    );
    assert!(body.next().await.is_none());
}
