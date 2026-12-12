use std::io::SeekFrom;
use std::path::{Path, PathBuf};

use kraai_script_protocol::CHANNEL_DISPLAY_LIMIT;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};

use super::segments::{self, Segments, len};

pub(super) const FULL_OUTPUT_LIMIT: u64 = 256 * 1024 * 1024;
pub(super) const SEGMENT_BYTES: u64 = 8 * 1024 * 1024;
const PIECE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) total: u64,
    pub(crate) segment: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            total: FULL_OUTPUT_LIMIT,
            segment: SEGMENT_BYTES,
        }
    }
}

pub(super) struct FullOutput {
    path: PathBuf,
    limits: Limits,
    state: State,
}

#[derive(Default)]
enum State {
    Buffering(Vec<u8>),
    Writing(Box<Spill>),
    #[default]
    Failed,
}

impl FullOutput {
    pub(super) fn new(path: PathBuf, limits: Limits) -> Self {
        Self {
            path,
            limits,
            state: State::Buffering(Vec::new()),
        }
    }

    pub(super) async fn push(&mut self, bytes: &[u8]) {
        for piece in bytes.chunks(PIECE_BYTES) {
            self.push_piece(piece).await;
        }
    }

    async fn push_piece(&mut self, bytes: &[u8]) {
        let result = match &mut self.state {
            State::Buffering(buffered) => {
                buffered.extend_from_slice(bytes);
                if buffered.len() <= CHANNEL_DISPLAY_LIMIT {
                    return;
                }
                let buffered = std::mem::take(buffered);
                match Spill::create(self.path.clone(), self.limits).await {
                    Ok(spill) => {
                        self.state = State::Writing(Box::new(spill));
                        match &mut self.state {
                            State::Writing(spill) => spill.push(&buffered).await,
                            State::Buffering(_) | State::Failed => Ok(()),
                        }
                    }
                    Err(error) => {
                        tracing::warn!("Failed to create {}: {error}", self.path.display());
                        self.state = State::Failed;
                        return;
                    }
                }
            }
            State::Writing(spill) => spill.push(bytes).await,
            State::Failed => return,
        };
        if let Err(error) = result {
            self.fail(&error).await;
        }
    }

    pub(super) async fn finish(&mut self) {
        let result = match std::mem::take(&mut self.state) {
            State::Buffering(buffered) if std::str::from_utf8(&buffered).is_err() => {
                match segments::create(&self.path).await {
                    Ok(file) => write_whole(file, &buffered).await,
                    Err(error) => {
                        tracing::warn!("Failed to create {}: {error}", self.path.display());
                        return;
                    }
                }
            }
            State::Writing(mut spill) => {
                let closed = spill.close().await;
                drop(spill);
                match closed {
                    Ok(()) => stitch(&self.path).await.map(|_| ()),
                    Err(error) => Err(error),
                }
            }
            State::Buffering(_) | State::Failed => return,
        };
        if let Err(error) = result {
            self.fail(&error).await;
        }
    }

    async fn fail(&mut self, error: &std::io::Error) {
        tracing::warn!("Failed to save output to {}: {error}", self.path.display());
        self.state = State::Failed;
        segments::remove_all(&tail_prefix(&self.path)).await;
        for path in [
            tail_prefix(&self.path),
            progress_path(&self.path),
            self.path.clone(),
        ] {
            if let Err(error) = segments::remove(&path).await {
                tracing::warn!("Failed to remove {}: {error}", path.display());
            }
        }
    }
}

pub(super) struct Spill {
    head: BufWriter<File>,
    head_len: u64,
    head_limit: u64,
    head_end: Vec<u8>,
    head_done: bool,
    segments: Segments,
    total: u64,
}

impl Spill {
    async fn create(path: PathBuf, limits: Limits) -> std::io::Result<Self> {
        let head = segments::create(&path).await?;
        let head_limit = limits.total / 2;
        Ok(Self {
            head: BufWriter::new(head),
            head_len: 0,
            head_limit,
            head_end: Vec::new(),
            head_done: false,
            segments: Segments::new(
                tail_prefix(&path),
                limits.segment,
                limits.total - head_limit,
            ),
            total: 0,
        })
    }

    async fn push(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let start = self.total;
        self.total += len(bytes);
        let mut rest = bytes;
        if !self.head_done {
            let room = usize::try_from(self.head_limit.saturating_sub(self.head_len))
                .unwrap_or(usize::MAX);
            let (head, after) = rest.split_at(room.min(rest.len()));
            self.write_head(head).await?;
            let open = after
                .iter()
                .take(self.missing_continuation_bytes())
                .take_while(|byte| **byte & 0xc0 == 0x80)
                .count();
            let (head, after) = after.split_at(open);
            self.write_head(head).await?;
            if after.is_empty() {
                return Ok(());
            }
            self.head_done = true;
            rest = after;
        }
        let mut offset = start + len(bytes) - len(rest);
        while !rest.is_empty() {
            let room = usize::try_from(self.segments.room()).unwrap_or(usize::MAX);
            let (now, later) = rest.split_at(room.min(rest.len()));
            self.segments.push(offset, now).await?;
            offset += len(now);
            rest = later;
        }
        Ok(())
    }

    async fn write_head(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.head.write_all(bytes).await?;
        self.head_len += len(bytes);
        self.head_end.extend_from_slice(bytes);
        let excess = self.head_end.len().saturating_sub(4);
        self.head_end.drain(..excess);
        Ok(())
    }

    fn missing_continuation_bytes(&self) -> usize {
        let start = kraai_sandbox::complete_utf8_prefix(&self.head_end);
        let partial = self.head_end.get(start..).unwrap_or_default();
        partial.first().map_or(0, |lead| {
            usize::try_from(lead.leading_ones())
                .unwrap_or_default()
                .saturating_sub(partial.len())
        })
    }

    async fn close(&mut self) -> std::io::Result<()> {
        self.head.flush().await?;
        self.segments.close().await
    }
}

/// Appends the tail segments to the head file. Progress is recorded after each segment, so a
/// stitch that stops partway resumes where it left off instead of repeating bytes.
async fn stitch(path: &Path) -> std::io::Result<u64> {
    let marker = tail_prefix(path);
    let mut file = tokio::fs::OpenOptions::new().write(true).open(path).await?;
    let segments = segments::list(&marker).await?;
    let (mut file_len, mut stream_end) = match tokio::fs::read_to_string(&marker).await {
        Ok(progress) => {
            let (file_len, stream_end) = progress
                .split_once(' ')
                .and_then(|(file, stream)| Some((file.parse().ok()?, stream.parse().ok()?)))
                .ok_or_else(|| std::io::Error::other("unreadable stitch progress"))?;
            file.set_len(file_len).await?;
            (file_len, stream_end)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let len = file.metadata().await?.len();
            if !segments.is_empty() {
                checkpoint(path, len, len).await?;
            }
            (len, len)
        }
        Err(error) => return Err(error),
    };
    file.seek(SeekFrom::Start(file_len)).await?;
    let mut file = BufWriter::new(file);
    for (offset, segment) in segments {
        let mut reader = File::open(&segment).await?;
        let segment_len = reader.metadata().await?.len();
        if offset + segment_len > stream_end {
            let mut start = stream_end.saturating_sub(offset);
            if offset > stream_end {
                let mut lead = [0; 3];
                let read = reader.read(&mut lead).await?;
                let partial = lead
                    .get(..read)
                    .unwrap_or_default()
                    .iter()
                    .take_while(|byte| *byte & 0xc0 == 0x80)
                    .count();
                start = len(lead.get(..partial).unwrap_or_default());
                let notice = format!(
                    "\n[kraai: {} bytes omitted from the middle of this output]\n",
                    offset + start - stream_end
                );
                file.write_all(notice.as_bytes()).await?;
                file_len += len(notice.as_bytes());
            }
            reader.seek(SeekFrom::Start(start)).await?;
            file_len += tokio::io::copy(&mut reader, &mut file).await?;
            file.flush().await?;
            stream_end = offset + segment_len;
            checkpoint(path, file_len, stream_end).await?;
        }
        drop(reader);
        segments::remove(&segment).await?;
    }
    file.flush().await?;
    segments::remove(&marker).await?;
    Ok(stream_end)
}

async fn checkpoint(path: &Path, file_len: u64, stream_end: u64) -> std::io::Result<()> {
    let progress = progress_path(path);
    tokio::fs::write(&progress, format!("{file_len} {stream_end}")).await?;
    tokio::fs::rename(&progress, tail_prefix(path)).await
}

async fn write_whole(mut file: File, bytes: &[u8]) -> std::io::Result<()> {
    file.write_all(bytes).await?;
    file.flush().await
}

fn tail_prefix(path: &Path) -> PathBuf {
    segments::with_suffix(path, ".tail")
}

fn progress_path(path: &Path) -> PathBuf {
    segments::with_suffix(path, ".tail-progress")
}

/// Finishes the output file of a run that stopped before its output was saved. Returns the size
/// of the stream it holds.
pub async fn recover_output_file(path: &Path) -> Option<u64> {
    segments::remove_all(&super::rows::spool_prefix(path)).await;
    match tokio::fs::try_exists(path).await {
        Ok(true) => match stitch(path).await {
            Ok(total) => Some(total),
            Err(error) => {
                tracing::warn!("Failed to recover {}: {error}", path.display());
                None
            }
        },
        Ok(false) => {
            segments::remove_all(&tail_prefix(path)).await;
            None
        }
        Err(error) => {
            tracing::warn!("Failed to check {}: {error}", path.display());
            None
        }
    }
}

#[cfg(test)]
mod tests;
