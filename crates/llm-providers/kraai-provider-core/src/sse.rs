use std::borrow::Cow;
use std::task::Poll;

use bytes::Buf;
use color_eyre::eyre::{Result, eyre};
use futures::stream::BoxStream;
use futures::{Stream, StreamExt, stream};
use reqwest::Response;

pub const MAX_SSE_EVENT_BYTES: usize = 1024 * 1024;

const DECODE_BUDGET: usize = 64 * 1024;
const MIN_DECODE_COST: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Data(String),
    Done,
}

pub fn stream_sse_data(response: Response) -> BoxStream<'static, Result<SseEvent>> {
    sse_events(response.bytes_stream()).boxed()
}

fn sse_events<S, B>(source: S) -> impl Stream<Item = Result<SseEvent>>
where
    S: Stream<Item = std::result::Result<B, reqwest::Error>> + Unpin,
    B: Buf + Default,
{
    let mut state = Some((source, B::default(), Decoder::default()));
    let mut budget = DECODE_BUDGET;
    stream::poll_fn(move |cx| {
        let Some((source, chunk, decoder)) = &mut state else {
            return Poll::Ready(None);
        };
        let terminal = loop {
            if budget == 0 {
                budget = DECODE_BUDGET;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if !chunk.has_remaining() {
                *chunk = match source.poll_next_unpin(cx) {
                    Poll::Pending => {
                        budget = DECODE_BUDGET;
                        return Poll::Pending;
                    }
                    Poll::Ready(None) => break decoder.finish(),
                    Poll::Ready(Some(Err(error))) => {
                        break Err(
                            eyre!(error).wrap_err(crate::ProviderError::StreamInterrupted(
                                "HTTP response body failed".into(),
                            )),
                        );
                    }
                    Poll::Ready(Some(Ok(chunk))) => chunk,
                };
            }

            match decoder.decode(chunk, &mut budget) {
                Ok(None) => continue,
                Ok(Some(event @ SseEvent::Data(_))) => return Poll::Ready(Some(Ok(event))),
                result => break result,
            }
        };
        state = None;
        Poll::Ready(terminal.transpose())
    })
}

#[derive(Default)]
struct Decoder {
    buffer: Vec<u8>,
    event_data: Option<String>,
    after_cr: bool,
}

impl Decoder {
    fn decode(&mut self, chunk: &mut impl Buf, budget: &mut usize) -> Result<Option<SseEvent>> {
        let bytes = chunk.chunk();
        let input = bytes.get(..*budget).unwrap_or(bytes);
        let mut consumed = 0;
        let mut event = None;
        for part in input.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
            consumed += part.len();
            let follows_cr = self.after_cr;
            self.after_cr = part.ends_with(b"\r");
            if follows_cr && part == b"\n" {
                continue;
            }

            let bytes = part.trim_suffix(b"\n");
            if self.buffer.len().saturating_add(bytes.len()) > MAX_SSE_EVENT_BYTES {
                return Err(eyre!(
                    "SSE line exceeds the {MAX_SSE_EVENT_BYTES}-byte limit"
                ));
            }
            if !self.after_cr && !part.ends_with(b"\n") {
                self.buffer.extend_from_slice(bytes);
                continue;
            }

            let bytes = bytes.trim_suffix(b"\r");
            let line = if self.buffer.is_empty() {
                bytes
            } else {
                self.buffer.extend_from_slice(bytes);
                &self.buffer
            };
            if line.is_empty() {
                event = self.flush_event();
                if event.is_some() {
                    break;
                }
            } else {
                process_line(line, &mut self.event_data)?;
                self.buffer.clear();
            }
        }
        chunk.advance(consumed);
        *budget = budget.saturating_sub(consumed.max(MIN_DECODE_COST));
        Ok(event)
    }

    fn finish(&mut self) -> Result<Option<SseEvent>> {
        if !self.buffer.is_empty() {
            process_line(&self.buffer, &mut self.event_data)?;
        }
        Ok(self.flush_event())
    }

    fn flush_event(&mut self) -> Option<SseEvent> {
        let payload = self.event_data.take()?;
        Some(if payload == "[DONE]" {
            SseEvent::Done
        } else {
            SseEvent::Data(payload)
        })
    }
}

fn process_line(line: &[u8], event_data: &mut Option<String>) -> Result<()> {
    let line = std::str::from_utf8(line)
        .map(Cow::Borrowed)
        .or_else(|_error| String::from_utf8(line.to_vec()).map(Cow::Owned))
        .map_err(|error| eyre!(error))?;
    if let Some(data) = line.strip_prefix("data:") {
        let data = data.trim_start();
        let event_bytes = event_data
            .as_ref()
            .map_or(0, |payload| payload.len().saturating_add(1))
            .saturating_add(data.len());
        if event_bytes > MAX_SSE_EVENT_BYTES {
            return Err(eyre!(
                "SSE event exceeds the {MAX_SSE_EVENT_BYTES}-byte limit"
            ));
        }
        if let Some(payload) = event_data {
            payload.push('\n');
            payload.push_str(data);
        } else {
            *event_data = Some(data.to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
