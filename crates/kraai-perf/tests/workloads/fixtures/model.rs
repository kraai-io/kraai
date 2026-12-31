use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use color_eyre::eyre::Result;
use kraai_test_support::http::{Listener, PATH, read_request};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinSet;
use tokio_util::task::AbortOnDropHandle;

pub(crate) const PROVIDER: &str = "performance-offline";
pub(crate) const MODEL: &str = "performance-fixture";
pub(crate) const DELTA_BYTES: usize = 128;

pub(crate) struct Delta(String);

impl Delta {
    pub(crate) fn finish() -> Self {
        let mut event = String::new();
        push_end(&mut event, "stop");
        Self(event)
    }

    pub(crate) fn new(text: &str) -> Self {
        let mut event = String::new();
        push_text(&mut event, text, DELTA_BYTES);
        Self(event)
    }
}

pub(crate) enum Reply {
    Text(String),
    MeteredText(String),
    Script(String),
    Unfinished {
        text: String,
        deltas: mpsc::Receiver<Delta>,
    },
}

pub(crate) struct ModelServer {
    pub url: String,
    prompts: Arc<Mutex<Vec<(Instant, String)>>>,
    _task: AbortOnDropHandle<()>,
}

impl ModelServer {
    pub(crate) fn start(replies: Vec<Reply>) -> Result<Self> {
        Self::with_chunk_size(replies, DELTA_BYTES)
    }

    pub(crate) fn with_chunk_size(replies: Vec<Reply>, chunk_size: usize) -> Result<Self> {
        color_eyre::eyre::ensure!(
            chunk_size >= 4,
            "Chunks must fit a complete UTF-8 character"
        );
        let mut replies: VecDeque<_> = replies
            .into_iter()
            .map(|reply| Rendered::new(reply, chunk_size))
            .collect();
        Self::listen(move |_| replies.pop_front())
    }

    pub(crate) fn responding(
        mut reply: impl FnMut(&str) -> Option<Reply> + Send + 'static,
    ) -> Result<Self> {
        Self::listen(move |request| reply(request).map(|reply| Rendered::new(reply, DELTA_BYTES)))
    }

    fn listen(replies: impl FnMut(&str) -> Option<Rendered> + Send + 'static) -> Result<Self> {
        let socket = tokio::net::TcpSocket::new_v4()?;
        socket.bind((std::net::Ipv4Addr::LOCALHOST, 0).into())?;
        let mut listener = Listener::from_listener(socket.listen(4096)?, PATH);
        let url = listener.url()?;
        let replies = Arc::new(Mutex::new(replies));
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let received = prompts.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                while connections.try_join_next().is_some() {}
                connections.spawn(serve(stream, replies.clone(), received.clone()));
            }
        });
        Ok(Self {
            url,
            prompts,
            _task: AbortOnDropHandle::new(task),
        })
    }

    pub(crate) async fn prompts(&self) -> Vec<String> {
        self.prompts
            .lock()
            .await
            .iter()
            .map(|(_, request)| request.clone())
            .collect()
    }

    pub(crate) async fn take_prompts(&self) -> Vec<String> {
        self.prompts
            .lock()
            .await
            .drain(..)
            .map(|(_, request)| request)
            .collect()
    }

    pub(crate) async fn arrivals(&self) -> Vec<Instant> {
        self.prompts
            .lock()
            .await
            .iter()
            .map(|(when, _)| *when)
            .collect()
    }
}

struct Rendered {
    events: String,
    deltas: Option<mpsc::Receiver<Delta>>,
}

impl Rendered {
    fn new(reply: Reply, chunk_size: usize) -> Self {
        let mut deltas = None;
        let mut events = headers("200 OK", "text/event-stream");
        match reply {
            Reply::Text(text) => {
                push_text(&mut events, &text, chunk_size);
                push_end(&mut events, "stop");
            }
            Reply::MeteredText(text) => {
                push_text(&mut events, &text, chunk_size);
                push_event(&mut events, &json!({}), Some("stop"));
                let usage = json!({
                    "choices": [],
                    "usage": {"prompt_tokens": 2048, "completion_tokens": 32,
                              "prompt_tokens_details": {"cached_tokens": 1024}}
                });
                events.push_str(&format!("data: {usage}\n\ndata: [DONE]\n\n"));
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
            Reply::Unfinished { text, deltas: rest } => {
                push_text(&mut events, &text, chunk_size);
                deltas = Some(rest);
            }
        }
        Self { events, deltas }
    }
}

async fn serve(
    mut stream: TcpStream,
    replies: Arc<Mutex<impl FnMut(&str) -> Option<Rendered> + Send>>,
    prompts: Arc<Mutex<Vec<(Instant, String)>>>,
) -> Result<()> {
    let request = read_request(&mut stream).await?;
    if request.starts_with("GET ") {
        let models = json!({"data": [{"id": MODEL}]});
        stream
            .write_all(format!("{}{models}", headers("200 OK", "application/json")).as_bytes())
            .await?;
        return Ok(stream.shutdown().await?);
    }
    let arrived = Instant::now();
    let reply = replies.lock().await(&request);
    prompts.lock().await.push((arrived, request));
    let Some(Rendered { events, deltas }) = reply else {
        stream
            .write_all(headers("400 Bad Request", "text/plain").as_bytes())
            .await?;
        return Ok(stream.shutdown().await?);
    };
    stream.write_all(events.as_bytes()).await?;
    if let Some(mut deltas) = deltas {
        stream.set_nodelay(true)?;
        while let Some(Delta(event)) = deltas.recv().await {
            stream.write_all(event.as_bytes()).await?;
        }
    }
    Ok(stream.shutdown().await?)
}

fn headers(status: &str, content_type: &str) -> String {
    format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n")
}

fn push_text(events: &mut String, text: &str, chunk_size: usize) {
    let mut rest = text;
    while !rest.is_empty() {
        let (delta, remaining) = rest.split_at(rest.floor_char_boundary(chunk_size));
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
