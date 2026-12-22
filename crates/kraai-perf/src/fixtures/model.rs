use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use color_eyre::eyre::Result;
use kraai_test_support::http::{Listener, PATH, read_request};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinSet;
use tokio_util::task::AbortOnDropHandle;

pub(crate) const SOURCE: &[u8] = include_bytes!("model.rs");
pub(crate) const PROVIDER: &str = "performance-offline";
pub(crate) const MODEL: &str = "performance-fixture";
pub(crate) const DELTA_BYTES: usize = 128;

const WORD_INTERVAL: Duration = Duration::from_millis(1);

pub(crate) enum Reply {
    Text(String),
    Script(&'static str),
    Unfinished {
        text: String,
        next_word: fn(usize) -> String,
    },
}

pub(crate) struct ModelServer {
    pub url: String,
    words_sent: Arc<AtomicUsize>,
    resume: Arc<Notify>,
    _task: AbortOnDropHandle<()>,
}

impl ModelServer {
    pub(crate) async fn start(replies: Vec<Reply>) -> Result<Self> {
        let mut listener = Listener::bind(PATH).await?;
        let url = listener.url()?;
        let replies: VecDeque<_> = replies.into_iter().map(Rendered::new).collect();
        let replies = Arc::new(Mutex::new(replies));
        let words_sent = Arc::new(AtomicUsize::new(0));
        let sent = words_sent.clone();
        let resume = Arc::new(Notify::new());
        let resumed = resume.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                connections.spawn(serve(
                    stream,
                    replies.clone(),
                    sent.clone(),
                    resumed.clone(),
                ));
            }
        });
        Ok(Self {
            url,
            words_sent,
            resume,
            _task: AbortOnDropHandle::new(task),
        })
    }

    pub(crate) fn resume(&self) {
        self.resume.notify_one();
    }

    pub(crate) fn words_sent(&self) -> usize {
        self.words_sent.load(Ordering::Relaxed)
    }
}

struct Rendered {
    events: String,
    next_word: Option<fn(usize) -> String>,
}

impl Rendered {
    fn new(reply: Reply) -> Self {
        let mut next_word = None;
        let mut events = headers("200 OK", "text/event-stream");
        match reply {
            Reply::Text(text) => {
                push_text(&mut events, &text);
                push_end(&mut events, "stop");
            }
            Reply::Script(input) => {
                let arguments = json!({"input": input}).to_string();
                push_event(
                    &mut events,
                    &json!({"tool_calls": [{
                        "index": 0,
                        "id": "performance-call",
                        "type": "function",
                        "function": {"name": "kraai_nushell", "arguments": arguments},
                    }]}),
                    None,
                );
                push_end(&mut events, "tool_calls");
            }
            Reply::Unfinished {
                text,
                next_word: words,
            } => {
                push_text(&mut events, &text);
                next_word = Some(words);
            }
        }
        Self { events, next_word }
    }
}

async fn serve(
    mut stream: TcpStream,
    replies: Arc<Mutex<VecDeque<Rendered>>>,
    words_sent: Arc<AtomicUsize>,
    resume: Arc<Notify>,
) -> Result<()> {
    let request = read_request(&mut stream).await?;
    if request.starts_with("GET ") {
        let models = json!({"data": [{"id": MODEL}]});
        stream
            .write_all(format!("{}{models}", headers("200 OK", "application/json")).as_bytes())
            .await?;
        return Ok(stream.shutdown().await?);
    }
    let reply = replies.lock().await.pop_front();
    let Some(Rendered { events, next_word }) = reply else {
        stream
            .write_all(headers("400 Bad Request", "text/plain").as_bytes())
            .await?;
        return Ok(stream.shutdown().await?);
    };
    stream.write_all(events.as_bytes()).await?;
    if let Some(next_word) = next_word {
        resume.notified().await;
        for index in 0.. {
            tokio::time::sleep(WORD_INTERVAL).await;
            let mut event = String::new();
            push_text(&mut event, &next_word(index));
            stream.write_all(event.as_bytes()).await?;
            words_sent.fetch_add(1, Ordering::Relaxed);
        }
    }
    Ok(stream.shutdown().await?)
}

fn headers(status: &str, content_type: &str) -> String {
    format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n")
}

fn push_text(events: &mut String, text: &str) {
    let mut rest = text;
    while !rest.is_empty() {
        let (delta, remaining) = rest.split_at(rest.floor_char_boundary(DELTA_BYTES));
        push_event(events, &json!({"content": delta}), None);
        rest = remaining;
    }
}

fn push_end(events: &mut String, finish_reason: &str) {
    push_event(events, &json!({}), Some(finish_reason));
    events.push_str("data: [DONE]\n\n");
}

fn push_event(events: &mut String, delta: &Value, finish_reason: Option<&str>) {
    let event = json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]});
    events.push_str(&format!("data: {event}\n\n"));
}
