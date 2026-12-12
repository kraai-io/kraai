use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use kraai_script_protocol::CHANNEL_DISPLAY_LIMIT;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader, BufWriter};

use super::OutputValue;
use super::full_output::Limits;
use super::segments::{self, Segments, len};
use super::toon::{self, Form, Shape};

const CHUNK_BYTES: usize = 64 * 1024;

pub(super) struct Rows {
    path: PathBuf,
    limits: Limits,
    len: u64,
    shape: Shape,
    store: Store,
}

enum Store {
    Memory(Vec<u8>),
    Disk(Box<RowSpill>),
    Lost(Vec<u8>),
}

struct RowSpill {
    head: BufWriter<File>,
    head_len: u64,
    head_limit: u64,
    head_rows: u64,
    segments: Segments,
    segment_rows: VecDeque<(u64, u64)>,
    written: u64,
}

impl Rows {
    pub(super) fn new(path: PathBuf, limits: Limits) -> Self {
        Self {
            path,
            limits,
            len: 0,
            shape: Shape::default(),
            store: Store::Memory(Vec::new()),
        }
    }

    pub(super) async fn push(&mut self, value: &OutputValue) {
        self.len += 1;
        self.shape.push(value);
        let frame = match encode(value) {
            Ok(frame) => frame,
            Err(error) => {
                tracing::warn!("Failed to keep a list row: {error}");
                return;
            }
        };
        let result = match &mut self.store {
            Store::Memory(buffered) => {
                buffered.extend_from_slice(&frame);
                if buffered.len() <= CHANNEL_DISPLAY_LIMIT {
                    return;
                }
                let buffered = std::mem::take(buffered);
                match RowSpill::create(&self.path, self.limits, &buffered, self.len).await {
                    Ok(spill) => {
                        self.store = Store::Disk(Box::new(spill));
                        return;
                    }
                    Err(error) => {
                        tracing::warn!("Failed to create {}: {error}", self.path.display());
                        self.store = Store::Lost(buffered);
                        return;
                    }
                }
            }
            Store::Disk(spill) => spill.push(&frame).await,
            Store::Lost(_) => return,
        };
        if let Err(error) = result {
            tracing::warn!(
                "Failed to keep list rows in {}: {error}",
                self.path.display()
            );
            self.store = Store::Lost(Vec::new());
            remove(&self.path).await;
        }
    }

    pub(super) async fn render(self) -> Rendering {
        let mut header = String::new();
        let form = self.shape.form();
        toon::header(&mut header, None, self.len, &form);
        let mut sources = VecDeque::new();
        let on_disk = matches!(self.store, Store::Disk(_));
        let has_rows = matches!(form, Form::Table(_) | Form::List);
        if has_rows {
            match self.store {
                Store::Memory(buffered) | Store::Lost(buffered) => {
                    sources.push_back(Source::Memory(buffered));
                }
                Store::Disk(mut spill) => match spill.close().await {
                    Ok(()) => {
                        let kept: u64 = spill.segment_rows.iter().map(|(_, rows)| rows).sum();
                        sources.push_back(Source::File(self.path.clone()));
                        let omitted = self.len - spill.head_rows - kept;
                        if omitted > 0 {
                            sources.push_back(Source::Omitted(omitted));
                        }
                        drop(spill);
                        match segments::list(&self.path).await {
                            Ok(found) => sources
                                .extend(found.into_iter().map(|(_, path)| Source::File(path))),
                            Err(error) => tracing::warn!(
                                "Failed to list rows of {}: {error}",
                                self.path.display()
                            ),
                        }
                    }
                    Err(error) => {
                        tracing::warn!("Failed to save rows to {}: {error}", self.path.display());
                    }
                },
            }
        }
        let accounted = if has_rows { 0 } else { self.len };
        Rendering {
            path: self.path,
            on_disk,
            len: self.len,
            form,
            pending: Some(header),
            sources,
            reader: None,
            accounted,
        }
    }
}

impl RowSpill {
    async fn create(
        path: &Path,
        limits: Limits,
        buffered: &[u8],
        rows: u64,
    ) -> std::io::Result<Self> {
        let mut head = BufWriter::new(segments::create(path).await?);
        head.write_all(buffered).await?;
        let head_limit = limits.total / 2;
        Ok(Self {
            head,
            head_len: len(buffered),
            head_limit,
            head_rows: rows,
            segments: Segments::new(
                path.to_path_buf(),
                limits.segment,
                limits.total - head_limit,
            ),
            segment_rows: VecDeque::new(),
            written: len(buffered),
        })
    }

    async fn push(&mut self, frame: &[u8]) -> std::io::Result<()> {
        let offset = self.written;
        self.written += len(frame);
        if self.head_len < self.head_limit {
            self.head.write_all(frame).await?;
            self.head_len += len(frame);
            self.head_rows += 1;
            return Ok(());
        }
        for dropped in self.segments.push(offset, frame).await? {
            self.segment_rows.retain(|(segment, _)| *segment != dropped);
        }
        let current = self.segments.current_offset().unwrap_or(offset);
        match self.segment_rows.back_mut() {
            Some((segment, rows)) if *segment == current => *rows += 1,
            _ => self.segment_rows.push_back((current, 1)),
        }
        Ok(())
    }

    async fn close(&mut self) -> std::io::Result<()> {
        self.head.flush().await?;
        self.segments.close().await
    }
}

pub(super) struct Rendering {
    path: PathBuf,
    on_disk: bool,
    len: u64,
    form: Form,
    pending: Option<String>,
    sources: VecDeque<Source>,
    reader: Option<Box<dyn AsyncRead + Unpin + Send>>,
    accounted: u64,
}

enum Source {
    Memory(Vec<u8>),
    File(PathBuf),
    Omitted(u64),
}

enum Next {
    Row(OutputValue),
    Omitted(u64),
}

impl Rendering {
    pub(super) async fn next_chunk(&mut self) -> Option<String> {
        let mut out = self.pending.take()?;
        while out.len() < CHUNK_BYTES {
            match self.next().await {
                Some(Next::Row(value)) => {
                    self.accounted += 1;
                    toon::row(&mut out, &value, &self.form, 0);
                }
                Some(Next::Omitted(rows)) => {
                    self.accounted += rows;
                    omitted(&mut out, rows);
                }
                None => {
                    let missing = self.len.saturating_sub(self.accounted);
                    if missing > 0 {
                        self.accounted = self.len;
                        omitted(&mut out, missing);
                    }
                    self.reader = None;
                    if self.on_disk {
                        remove(&self.path).await;
                    }
                    return Some(out);
                }
            }
        }
        self.pending = Some(String::new());
        Some(out)
    }

    async fn next(&mut self) -> Option<Next> {
        loop {
            if let Some(reader) = &mut self.reader {
                match read_frame(reader).await {
                    Ok(Some(value)) => return Some(Next::Row(value)),
                    Ok(None) => self.reader = None,
                    Err(error) => {
                        tracing::warn!("Failed to read rows of {}: {error}", self.path.display());
                        self.reader = None;
                        self.sources.clear();
                    }
                }
            }
            match self.sources.pop_front()? {
                Source::Memory(bytes) => {
                    self.reader = Some(Box::new(std::io::Cursor::new(bytes)));
                }
                Source::File(path) => match File::open(&path).await {
                    Ok(file) => self.reader = Some(Box::new(BufReader::new(file))),
                    Err(error) => {
                        tracing::warn!("Failed to open {}: {error}", path.display());
                        self.sources.clear();
                    }
                },
                Source::Omitted(rows) => return Some(Next::Omitted(rows)),
            }
        }
    }
}

pub(super) fn spool_prefix(stdout: &Path) -> PathBuf {
    segments::with_suffix(stdout, ".list")
}

pub(super) fn spool_path(stdout: &Path, list: u64) -> PathBuf {
    segments::with_suffix(stdout, &format!(".list.{list}"))
}

fn omitted(out: &mut String, rows: u64) {
    toon::notice(
        out,
        &format!("[kraai: {rows} rows omitted from this list]"),
        0,
    );
}

fn encode(value: &OutputValue) -> Result<Vec<u8>, rmp_serde::encode::Error> {
    let body = rmp_serde::to_vec(value)?;
    let size = u32::try_from(body.len())
        .map_err(|error| rmp_serde::encode::Error::Syntax(error.to_string()))?;
    let mut frame = size.to_le_bytes().to_vec();
    frame.extend(body);
    Ok(frame)
}

async fn read_frame(
    reader: &mut (dyn AsyncRead + Unpin + Send),
) -> std::io::Result<Option<OutputValue>> {
    let size = match reader.read_u32_le().await {
        Ok(size) => size,
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut body = vec![0; usize::try_from(size).unwrap_or(usize::MAX)];
    reader.read_exact(&mut body).await?;
    rmp_serde::from_slice(&body)
        .map(Some)
        .map_err(std::io::Error::other)
}

async fn remove(path: &Path) {
    segments::remove_all(path).await;
    if let Err(error) = segments::remove(path).await {
        tracing::warn!("Failed to remove {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests;
