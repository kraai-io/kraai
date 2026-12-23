use std::sync::Arc;

use super::RenderedLine;

#[derive(Clone, Default)]
pub(crate) struct RenderedLines {
    chunks: Vec<Arc<Vec<RenderedLine>>>,
    len: usize,
}

impl RenderedLines {
    pub(crate) fn push(&mut self, lines: Vec<RenderedLine>) {
        if !lines.is_empty() {
            self.len += lines.len();
            self.chunks.push(Arc::new(lines));
        }
    }

    pub(super) fn extend(&mut self, other: Self) {
        self.len += other.len;
        self.chunks.extend(other.chunks);
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &RenderedLine> {
        self.chunks.iter().flat_map(|chunk| chunk.iter())
    }
}

impl From<Vec<RenderedLine>> for RenderedLines {
    fn from(lines: Vec<RenderedLine>) -> Self {
        let mut rendered = Self::default();
        rendered.push(lines);
        rendered
    }
}
