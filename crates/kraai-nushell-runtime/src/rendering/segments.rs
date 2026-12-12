use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};

pub(super) struct Segments {
    prefix: PathBuf,
    size: u64,
    max: usize,
    current: Option<Segment>,
    closed: VecDeque<(u64, PathBuf)>,
}

struct Segment {
    offset: u64,
    path: PathBuf,
    file: BufWriter<File>,
    len: u64,
}

impl Segments {
    pub(super) fn new(prefix: PathBuf, size: u64, kept: u64) -> Self {
        Self {
            prefix,
            size: size.max(1),
            max: usize::try_from(kept / size.max(1))
                .unwrap_or(usize::MAX)
                .max(1),
            current: None,
            closed: VecDeque::new(),
        }
    }

    /// Writes `bytes` into one segment, so a caller that pushes whole records never has a
    /// record split across segments. Returns the offsets of segments dropped to stay in bounds.
    pub(super) async fn push(&mut self, offset: u64, bytes: &[u8]) -> std::io::Result<Vec<u64>> {
        let mut dropped = Vec::new();
        if self
            .current
            .as_ref()
            .is_none_or(|segment| segment.len >= self.size)
        {
            if let Some(mut segment) = self.current.take() {
                segment.file.flush().await?;
                self.closed.push_back((segment.offset, segment.path));
            }
            while self.closed.len() >= self.max {
                if let Some((offset, path)) = self.closed.pop_front() {
                    tokio::fs::remove_file(&path).await?;
                    dropped.push(offset);
                }
            }
            let path = segment_path(&self.prefix, offset);
            let file = create(&path).await?;
            self.current = Some(Segment {
                offset,
                path,
                file: BufWriter::new(file),
                len: 0,
            });
        }
        if let Some(segment) = &mut self.current {
            segment.file.write_all(bytes).await?;
            segment.len += len(bytes);
        }
        Ok(dropped)
    }

    pub(super) fn room(&self) -> u64 {
        self.current.as_ref().map_or(self.size, |segment| {
            match self.size.saturating_sub(segment.len) {
                0 => self.size,
                room => room,
            }
        })
    }

    pub(super) fn current_offset(&self) -> Option<u64> {
        self.current.as_ref().map(|segment| segment.offset)
    }

    pub(super) async fn close(&mut self) -> std::io::Result<()> {
        if let Some(mut segment) = self.current.take() {
            segment.file.flush().await?;
            self.closed.push_back((segment.offset, segment.path));
        }
        Ok(())
    }
}

fn segment_path(prefix: &Path, offset: u64) -> PathBuf {
    let mut name = prefix.as_os_str().to_owned();
    name.push(format!(".{offset}"));
    PathBuf::from(name)
}

pub(super) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(super) async fn list(prefix: &Path) -> std::io::Result<Vec<(u64, PathBuf)>> {
    let mut segments = Vec::new();
    for (name, path) in entries(prefix).await? {
        if let Some(offset) = name.to_str().and_then(|name| name.parse().ok()) {
            segments.push((offset, path));
        }
    }
    segments.sort_unstable_by_key(|(offset, _)| *offset);
    Ok(segments)
}

pub(super) async fn remove_all(prefix: &Path) {
    let removed = async {
        for (_, path) in entries(prefix).await? {
            remove(&path).await?;
        }
        std::io::Result::Ok(())
    };
    if let Err(error) = removed.await {
        tracing::warn!("Failed to remove {}.*: {error}", prefix.display());
    }
}

pub(super) async fn remove(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

async fn entries(prefix: &Path) -> std::io::Result<Vec<(OsString, PathBuf)>> {
    let (Some(directory), Some(stem)) = (prefix.parent(), prefix.file_name()) else {
        return Ok(Vec::new());
    };
    let mut stem = stem.as_encoded_bytes().to_vec();
    stem.push(b'.');
    let mut found = Vec::new();
    let mut reader = match tokio::fs::read_dir(directory).await {
        Ok(reader) => reader,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error),
    };
    while let Some(entry) = reader.next_entry().await? {
        let name = entry.file_name();
        if let Some(rest) = name.as_encoded_bytes().strip_prefix(stem.as_slice()) {
            let rest = String::from_utf8_lossy(rest).into_owned();
            found.push((OsString::from(rest), entry.path()));
        }
    }
    Ok(found)
}

pub(super) async fn create(path: &Path) -> std::io::Result<File> {
    let target = path.to_path_buf();
    tokio::task::spawn_blocking(move || kraai_io::fs::create_private_file(&target))
        .await
        .map_err(std::io::Error::other)?
        .map(File::from_std)
}

pub(super) fn len(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}
