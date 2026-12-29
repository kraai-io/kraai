use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use kraai_execution_types::{OutputByteCounts, ScriptExecutionId};
use kraai_sandbox::{OutputCapture, OutputEvent, OutputStream};
use kraai_script_protocol::CHANNEL_DISPLAY_LIMIT;
use tokio::sync::mpsc::{Receiver, UnboundedSender};

use super::full_output::{FullOutput, Limits};
use super::marker::Scan;
use super::rows::{Rows, spool_path, spool_prefix};
use super::{Marker, OutputFrame, segments, toon};
use crate::LiveOutput;
use crate::sandbox_hints::HintScan;

const FRAME_GRACE: std::time::Duration = std::time::Duration::from_millis(100);

pub(crate) struct RenderTargets {
    pub(crate) files: OutputFiles,
    pub(crate) limits: Limits,
    pub(crate) events: Option<UnboundedSender<OutputEvent>>,
    pub(crate) live_output: Option<LiveOutput>,
    pub(crate) hints: Option<HintScan>,
}

pub(crate) async fn render(
    marker: Marker,
    frames: Receiver<OutputFrame>,
    mut raw: Receiver<OutputEvent>,
    targets: RenderTargets,
) -> RenderedOutput {
    let mut splice = Splice {
        marker,
        frames,
        frames_closed: false,
        ready: HashMap::new(),
        lists: BTreeMap::new(),
        saw_list_items: false,
        stdout: Channel::new(targets.files.stdout.clone(), targets.limits),
        stderr: Channel::new(targets.files.stderr.clone(), targets.limits),
        files: targets.files,
        limits: targets.limits,
        events: targets.events,
        live_output: targets.live_output,
        hints: targets.hints,
    };
    loop {
        tokio::select! {
            biased;
            frame = splice.frames.recv(), if !splice.frames_closed => match frame {
                Some(frame) => splice.apply(frame).await,
                None => splice.frames_closed = true,
            },
            event = raw.recv() => match event {
                Some(event) => splice.push(event.stream, &event.bytes).await,
                None => break,
            },
        }
    }
    splice.finish().await
}

#[derive(Debug, Clone)]
pub struct OutputFiles {
    pub stdout: PathBuf,
    pub stderr: PathBuf,
}

impl OutputFiles {
    #[must_use]
    pub fn new(directory: &Path, execution_id: &ScriptExecutionId) -> Self {
        let file = |channel: &str| directory.join(format!("{execution_id}.{channel}"));
        Self {
            stdout: file("stdout"),
            stderr: file("stderr"),
        }
    }
}

pub(crate) struct RenderedOutput {
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
    pub(crate) byte_counts: OutputByteCounts,
    pub(crate) hints: Option<HintScan>,
}

struct Channel {
    pending: Vec<u8>,
    capture: OutputCapture,
    total: u64,
    full_output: FullOutput,
}

impl Channel {
    fn new(path: PathBuf, limits: Limits) -> Self {
        Self {
            pending: Vec::new(),
            capture: OutputCapture::new(CHANNEL_DISPLAY_LIMIT),
            total: 0,
            full_output: FullOutput::new(path, limits),
        }
    }
}

enum Ready {
    Text(String),
    Rows(Rows),
}

struct Splice {
    marker: Marker,
    frames: Receiver<OutputFrame>,
    frames_closed: bool,
    ready: HashMap<u64, Ready>,
    lists: BTreeMap<u64, Rows>,
    saw_list_items: bool,
    stdout: Channel,
    stderr: Channel,
    files: OutputFiles,
    limits: Limits,
    events: Option<UnboundedSender<OutputEvent>>,
    live_output: Option<LiveOutput>,
    hints: Option<HintScan>,
}

impl Splice {
    async fn apply(&mut self, frame: OutputFrame) {
        match frame {
            OutputFrame::Value { id, value } => {
                self.ready.insert(id, Ready::Text(toon::render(&value)));
            }
            OutputFrame::Items { list, values } => {
                self.saw_list_items |= !values.is_empty();
                let path = spool_path(&self.files.stdout, list);
                let limits = self.limits;
                let rows = self
                    .lists
                    .entry(list)
                    .or_insert_with(|| Rows::new(path, limits));
                for value in &values {
                    rows.push(value).await;
                }
            }
            OutputFrame::ListEnd { id, list } => {
                let rows = self.lists.remove(&list).unwrap_or_else(|| {
                    Rows::new(spool_path(&self.files.stdout, list), self.limits)
                });
                self.ready.insert(id, Ready::Rows(rows));
            }
            OutputFrame::Diagnostic { id, diagnostic } => {
                self.ready.insert(id, Ready::Text(diagnostic.render()));
            }
        }
    }

    async fn push(&mut self, stream: OutputStream, bytes: &[u8]) {
        let mut pending = std::mem::take(&mut self.channel(stream).pending);
        pending.extend_from_slice(bytes);
        let mut position = 0;
        while let Some(rest) = pending.get(position..).filter(|rest| !rest.is_empty()) {
            match self.marker.scan(rest) {
                Scan::Text(length) => {
                    self.emit(stream, rest.get(..length).unwrap_or(rest)).await;
                    position += length;
                }
                Scan::Marker { length, id } => {
                    match self.take(id).await {
                        Some(Ready::Text(text)) => self.emit(stream, text.as_bytes()).await,
                        Some(Ready::Rows(rows)) => self.emit_rows(stream, rows).await,
                        None => {}
                    }
                    position += length;
                }
                Scan::Incomplete => break,
            }
        }
        pending.drain(..position);
        self.channel(stream).pending = pending;
    }

    async fn take(&mut self, id: u64) -> Option<Ready> {
        loop {
            if let Some(ready) = self.ready.remove(&id) {
                return Some(ready);
            }
            if self.frames_closed {
                return None;
            }
            match self.frames.recv().await {
                Some(frame) => self.apply(frame).await,
                None => self.frames_closed = true,
            }
        }
    }

    async fn emit_rows(&mut self, stream: OutputStream, rows: Rows) {
        let mut rendering = rows.render().await;
        while let Some(chunk) = rendering.next_chunk().await {
            self.emit(stream, chunk.as_bytes()).await;
        }
    }

    fn channel(&mut self, stream: OutputStream) -> &mut Channel {
        match stream {
            OutputStream::Stdout => &mut self.stdout,
            OutputStream::Stderr => &mut self.stderr,
        }
    }

    async fn emit(&mut self, stream: OutputStream, bytes: &[u8]) {
        if let Some(hints) = &mut self.hints {
            hints.push(stream, bytes);
        }
        let channel = self.channel(stream);
        channel.total += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        channel.full_output.push(bytes).await;
        let emitted = channel.capture.push(bytes).to_vec();
        self.send(stream, emitted);
        if !bytes.is_empty()
            && let Some(live_output) = &self.live_output
        {
            live_output(stream, bytes);
        }
    }

    fn send(&self, stream: OutputStream, bytes: Vec<u8>) {
        if !bytes.is_empty()
            && let Some(events) = &self.events
        {
            let _ = events.send(OutputEvent { stream, bytes });
        }
    }

    async fn finish(mut self) -> RenderedOutput {
        let deadline = tokio::time::Instant::now() + FRAME_GRACE;
        while !self.frames_closed {
            match tokio::time::timeout_at(deadline, self.frames.recv()).await {
                Ok(Some(frame)) => self.apply(frame).await,
                Ok(None) => self.frames_closed = true,
                Err(_elapsed) => break,
            }
        }
        for stream in [OutputStream::Stdout, OutputStream::Stderr] {
            let pending = std::mem::take(&mut self.channel(stream).pending);
            self.emit(stream, &pending).await;
        }
        for (_, rows) in std::mem::take(&mut self.lists) {
            self.emit_rows(OutputStream::Stdout, rows).await;
            self.emit(OutputStream::Stdout, b"\n").await;
        }
        self.ready.clear();
        if self.saw_list_items {
            segments::remove_all(&spool_prefix(&self.files.stdout)).await;
        }
        let mut captured = [(Vec::new(), 0), (Vec::new(), 0)];
        for (stream, captured) in [OutputStream::Stdout, OutputStream::Stderr]
            .into_iter()
            .zip(&mut captured)
        {
            let channel = self.channel(stream);
            channel.full_output.finish().await;
            let rest = channel.capture.finish().to_vec();
            self.send(stream, rest);
            let channel = self.channel(stream);
            let capture = std::mem::replace(&mut channel.capture, OutputCapture::new(0));
            *captured = (capture.into_bytes(), channel.total);
        }
        let [(stdout, stdout_bytes), (stderr, stderr_bytes)] = captured;
        RenderedOutput {
            stdout,
            stderr,
            byte_counts: OutputByteCounts {
                stdout: stdout_bytes,
                stderr: stderr_bytes,
            },
            hints: self.hints,
        }
    }
}

#[cfg(test)]
mod tests;
