use ratatui::style::Style;

use super::markdown::{self, Piece};
use super::{ChatHistory, RenderedLine, RenderedLines, normalize_terminal_text};

/// Lays out a growing markdown text without laying out its finished part again.
#[derive(Default)]
pub(crate) struct StreamedText {
    layout: Option<Layout>,
    seen: String,
    finished: RenderedLines,
    finished_bytes: usize,
    /// Goes before the unfinished text so that it parses as it does after the finished text.
    opening: String,
    has_definitions: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    width: usize,
    style: Style,
    marker: Option<char>,
}

impl StreamedText {
    pub(super) fn render(
        &mut self,
        text: &str,
        width: usize,
        style: Style,
        marker: Option<char>,
    ) -> RenderedLines {
        let layout = Layout {
            width,
            style,
            marker,
        };
        if self.layout != Some(layout) || !text.starts_with(&self.seen) {
            *self = Self {
                layout: Some(layout),
                ..Self::default()
            };
        }
        self.seen
            .push_str(text.get(self.seen.len()..).unwrap_or_default());

        if !self.has_definitions {
            if let Some(lines) = self.render_unfinished(text, layout) {
                return lines;
            }
            self.has_definitions = true;
            self.finished = RenderedLines::default();
        }
        ChatHistory::add_message_gutter(
            markdown::render_message(&normalize_terminal_text(text), width, style),
            marker,
        )
        .into()
    }

    fn render_unfinished(&mut self, text: &str, layout: Layout) -> Option<RenderedLines> {
        let unfinished = text.get(self.finished_bytes..)?;
        let source = format!("{}{}", self.opening, normalize_terminal_text(unfinished));
        let (mut pieces, final_pieces) = markdown::pieces(&source, layout.width, layout.style)?;
        let opening_lines = usize::from(!self.opening.is_empty());
        if let Some(first) = pieces.first_mut()
            && opening_lines > 0
        {
            first.lines.clear();
        }

        let restart = (1..=final_pieces)
            .rev()
            .find_map(|index| Some((index, pieces.get(index)?.restart.clone()?)));
        if let Some((index, opening)) = restart
            && pieces.iter().take(index).any(Piece::has_text)
        {
            let rest = pieces.split_off(index);
            let lines = self.join(pieces, layout);
            self.finished.push(lines);
            self.finished_bytes +=
                line_start(unfinished, rest.first()?.line.checked_sub(opening_lines)?);
            self.opening = opening.to_string();
            pieces = rest;
        }

        let mut rendered = self.finished.clone();
        rendered.push(self.join(pieces, layout));
        Some(rendered)
    }

    fn join(&self, pieces: Vec<Piece>, layout: Layout) -> Vec<RenderedLine> {
        let mut lines = Vec::new();
        for piece in pieces {
            if piece.lines.is_empty() {
                continue;
            }
            if piece.separated && !(lines.is_empty() && self.finished.is_empty()) {
                lines.push(ChatHistory::single_span_line(String::new(), layout.style));
            }
            lines.extend(piece.lines);
        }
        let marker = layout.marker.filter(|_| self.finished.is_empty());
        ChatHistory::add_message_gutter(lines, marker)
    }
}

fn line_start(text: &str, line: usize) -> usize {
    text.split_inclusive('\n').take(line).map(str::len).sum()
}

#[cfg(test)]
mod tests;
