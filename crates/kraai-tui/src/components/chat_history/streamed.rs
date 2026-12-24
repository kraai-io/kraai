use std::ops::Range;
use std::rc::Rc;

use ratatui::style::Style;

use super::markdown::{
    self, Definitions, Known, Label, Layout, MAX_REFERENCE_BYTES, Mentions, Piece, Place,
    TableWidths, Usage,
};
use super::{ChatHistory, RenderedLine, RenderedLines, normalize_terminal_text};

/// Up to this amount comrak treats every part of a text alike, however long the text is.
const MAX_TABLE_CELLS: usize = 500_000;
/// Parts with less source than this grow instead of starting another.
const SMALL_PART_BYTES: usize = 1024;

/// Lays out a growing markdown text without laying out its finished part again.
#[derive(Default)]
pub(crate) struct StreamedText {
    view: Option<View>,
    seen: String,
    exceeds_limits: bool,
    finished: Vec<Part>,
    finished_bytes: usize,
    /// Where the unfinished text continues.
    place: Rc<Place>,
    /// Definitions in the finished text, which no later text can replace.
    definitions: Definitions,
    /// Other definitions in the unfinished text.
    open_definitions: Definitions,
    longest_definition: usize,
    spare: Option<SpareRows>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    width: usize,
    style: Style,
    marker: Option<char>,
}

struct Part<Lines = RenderedLines> {
    lines: Lines,
    usage: Usage,
    /// What it takes to lay out this part again after a definition or a column width changes.
    source: Option<Source>,
}

struct Source {
    place: Rc<Place>,
    bytes: Range<usize>,
    next: Rc<Place>,
    mentions: Mentions,
    marker: Option<char>,
    has_text: bool,
}

impl Source {
    fn join(&mut self, next: Self) {
        self.bytes.end = next.bytes.end;
        self.next = next.next;
        self.mentions.extend(next.mentions);
        self.marker = self.marker.or(next.marker);
        self.has_text |= next.has_text;
    }
}

/// The unfinished table's finished rows in other column widths. Half a cell is often wider than
/// all of it, so the widths keep going back and forth.
struct SpareRows {
    lines: RenderedLines,
    /// The rows end here.
    place: Rc<Place>,
    bytes: usize,
}

struct Segment {
    line: usize,
    place: Option<Rc<Place>>,
    lines: Vec<RenderedLine>,
    usage: Usage,
    is_code: bool,
}

impl StreamedText {
    pub(super) fn render(
        &mut self,
        text: &str,
        width: usize,
        style: Style,
        marker: Option<char>,
    ) -> RenderedLines {
        let view = View {
            width,
            style,
            marker,
        };
        if self.view != Some(view) || !text.starts_with(&self.seen) {
            *self = Self {
                view: Some(view),
                ..Self::default()
            };
        }
        self.seen
            .push_str(text.get(self.seen.len()..).unwrap_or_default());

        if !self.exceeds_limits {
            if let Some(lines) = self.advance(text, view) {
                return lines;
            }
            self.start_over();
            if let Some(lines) = self.advance(text, view) {
                return lines;
            }
            self.start_over();
            self.exceeds_limits = true;
        }
        ChatHistory::add_message_gutter(
            markdown::render_message(&normalize_terminal_text(text), width, style),
            marker,
        )
        .into()
    }

    fn start_over(&mut self) {
        *self = Self {
            view: self.view,
            seen: std::mem::take(&mut self.seen),
            ..Self::default()
        };
    }

    /// `None` when the finished parts no longer fit the text or it exceeds a limit.
    fn advance(&mut self, text: &str, view: View) -> Option<RenderedLines> {
        let unfinished = text.get(self.finished_bytes..)?;
        let Layout {
            pieces: mut ready,
            mut mentions,
            table,
            ..
        } = markdown::lay_out(
            &normalize_terminal_text(unfinished),
            &self.place,
            &[],
            Known(&[&self.definitions]),
            view.width,
            view.style,
        )?;
        let restart = ready
            .iter()
            .rposition(|piece| piece.line > 0 && piece.restart.is_some())
            .filter(|index| {
                !self.finished.is_empty()
                    || ready
                        .iter()
                        .take(*index)
                        .any(|piece| has_text(&piece.lines))
            });
        let mut rest = ready.split_off(restart.unwrap_or(0));

        self.define(&ready, &rest, text, view)?;
        if let Some(table) = table {
            self.widen_table(table, text, view)?;
        }
        mentions.forget(&self.definitions);
        let has_mentions = !mentions.is_empty() || !self.open_definitions.is_empty();
        if let Some(first) = rest.first_mut()
            && let Some(place) = first.restart.take()
            && !ready.is_empty()
        {
            self.finish(ready, has_mentions, first.line, place, text, view)?;
        }

        let mut usage = Usage::default();
        let mut rendered = RenderedLines::default();
        for part in &self.finished {
            usage += part.usage;
            rendered.extend(part.lines.clone());
        }
        let mut lines = Vec::new();
        for piece in rest {
            usage += piece.usage;
            lines.extend(piece.lines);
        }
        if usage.table_cells > MAX_TABLE_CELLS
            || usage.reference_bytes + self.longest_definition > MAX_REFERENCE_BYTES
        {
            return None;
        }
        let marker = view.marker.filter(|_| self.finished.is_empty());
        rendered.push(ChatHistory::add_message_gutter(lines, marker));
        Some(rendered)
    }

    /// Lays out again the finished parts that mention a label whose definition changed.
    fn define(&mut self, ready: &[Piece], rest: &[Piece], text: &str, view: View) -> Option<()> {
        let mut before = std::mem::take(&mut self.open_definitions);
        let mut changed: Vec<Label> = Vec::new();
        let mut define = |known: &Definitions, into: &mut Definitions, piece: &Piece| {
            for (label, definition) in &piece.definitions {
                if known.contains_key(label) || into.contains_key(label) {
                    continue;
                }
                if before.remove(label).as_ref() != Some(definition) {
                    changed.push(label.clone());
                }
                self.longest_definition = self.longest_definition.max(definition.len());
                into.insert(label.clone(), definition.clone());
            }
        };
        for piece in ready {
            define(&Definitions::new(), &mut self.definitions, piece);
        }
        for piece in rest {
            define(&self.definitions, &mut self.open_definitions, piece);
        }
        changed.extend(before.into_keys());
        if changed.is_empty() {
            return Some(());
        }
        let mut reference_bytes = 0;
        for index in 0..self.finished.len() {
            let is_affected = self
                .finished
                .get(index)
                .and_then(|part| part.source.as_ref())
                .is_some_and(|source| changed.iter().any(|label| source.mentions.contains(label)));
            if is_affected {
                if self.place.in_table() && index + 1 == self.finished.len() {
                    return None;
                }
                let usage = self.lay_out_again(index, text, &[], view)?;
                reference_bytes += usage.reference_bytes;
                if reference_bytes > MAX_REFERENCE_BYTES {
                    return None;
                }
            }
        }
        Some(())
    }

    fn widen_table(&mut self, table: TableWidths, text: &str, view: View) -> Option<()> {
        if self.place.columns() == Some(&table.columns) {
            return Some(());
        }
        let current = SpareRows {
            lines: self.finished.last()?.lines.clone(),
            place: self.place.clone(),
            bytes: self.finished_bytes,
        };
        let spare = self
            .spare
            .take_if(|spare| spare.place.columns() == Some(&table.columns));
        if let Some(mut spare) = spare {
            if spare.bytes < self.finished_bytes {
                let bytes = spare.bytes..self.finished_bytes;
                let rows = self.lay_out_part(text, bytes, &spare.place, &table.widest, view)?;
                let lines = rows.pieces.into_iter().flat_map(|piece| piece.lines);
                spare
                    .lines
                    .push(ChatHistory::add_message_gutter(lines.collect(), None));
            }
            self.finished.last_mut()?.lines = spare.lines;
        } else {
            self.lay_out_again(self.finished.len() - 1, text, &table.widest, view)?;
        }
        if self
            .spare
            .as_ref()
            .is_none_or(|spare| spare.place.columns() != Some(&table.finished_columns))
        {
            self.spare = Some(current);
        }
        Rc::make_mut(&mut self.place).set_columns(table.columns);
        Some(())
    }

    fn lay_out_part(
        &self,
        text: &str,
        bytes: Range<usize>,
        place: &Place,
        widest: &[usize],
        view: View,
    ) -> Option<Layout> {
        let mut layout = markdown::lay_out(
            &normalize_terminal_text(text.get(bytes)?),
            place,
            widest,
            Known(&[&self.definitions, &self.open_definitions]),
            view.width,
            view.style,
        )?;
        layout.mentions.forget(&self.definitions);
        Some(layout)
    }

    fn lay_out_again(
        &mut self,
        index: usize,
        text: &str,
        widest: &[usize],
        view: View,
    ) -> Option<Usage> {
        let source = self.finished.get(index)?.source.as_ref()?;
        let layout = self.lay_out_part(text, source.bytes.clone(), &source.place, widest, view)?;
        let mut lines = Vec::new();
        let mut usage = Usage::default();
        for piece in layout.pieces {
            lines.extend(piece.lines);
            usage += piece.usage;
        }
        if has_text(&lines) != source.has_text || !source.next.follows(&layout.ends) {
            return None;
        }
        let lines = ChatHistory::add_message_gutter(lines, source.marker).into();
        let part = self.finished.get_mut(index)?;
        part.lines = lines;
        part.usage = usage;
        part.source.as_mut()?.mentions = layout.mentions;
        Some(usage)
    }

    /// Moves `ready` to the finished parts. The text continues at `place`, which is on line `end`
    /// of the unfinished text.
    fn finish(
        &mut self,
        ready: Vec<Piece>,
        has_mentions: bool,
        end: usize,
        place: Rc<Place>,
        text: &str,
        view: View,
    ) -> Option<()> {
        let is_row = |piece: &Piece| piece.restart.as_ref().is_some_and(|place| place.in_table());
        if !ready.iter().all(is_row) {
            self.spare = None;
        }
        let mut starts = vec![self.finished_bytes];
        starts.extend(
            text.get(self.finished_bytes..)?
                .split_inclusive('\n')
                .take(end)
                .scan(self.finished_bytes, |start, line| {
                    *start += line.len();
                    Some(*start)
                }),
        );
        let mut marker = view.marker.filter(|_| self.finished.is_empty());
        let mut in_table = self.place.in_table();
        let mut joined: Option<Part<Vec<RenderedLine>>> = None;
        let mut segments = segments(ready).into_iter().peekable();
        while let Some(segment) = segments.next() {
            let end = segments.peek().map_or(end, |next| next.line);
            let bytes = *starts.get(segment.line)?..*starts.get(end)?;
            let start = segment.place.unwrap_or_else(|| self.place.clone());
            let mut mentions = Mentions::default();
            if has_mentions && !segment.is_code && text.get(bytes.clone())?.contains('[') {
                mentions = self
                    .lay_out_part(text, bytes.clone(), &start, &[], view)?
                    .mentions;
            }
            let has_text = has_text(&segment.lines);
            let marker = marker.take_if(|_| has_text);
            let lines = ChatHistory::add_message_gutter(segment.lines, marker);
            let next = segments
                .peek()
                .and_then(|next| next.place.as_ref())
                .unwrap_or(&place)
                .clone();
            let continues_table = in_table && joined.is_none();
            let is_plain = mentions.is_empty() && !continues_table && !next.in_table();
            let source = (!is_plain).then_some(Source {
                place: start,
                bytes,
                next,
                mentions,
                marker,
                has_text,
            });
            if let Some(part) = &mut joined
                && can_join(part.source.as_ref(), source.as_ref())
            {
                part.lines.extend(lines);
                part.usage += segment.usage;
                if let (Some(joined), Some(source)) = (&mut part.source, source) {
                    joined.join(source);
                }
            } else if let Some(part) = joined.replace(Part {
                lines,
                usage: segment.usage,
                source,
            }) {
                self.push(part, std::mem::take(&mut in_table));
            }
        }
        if let Some(part) = joined {
            self.push(part, in_table);
        }
        self.finished_bytes = *starts.get(end)?;
        self.place = place;
        Some(())
    }

    fn push(&mut self, next: Part<Vec<RenderedLine>>, in_table: bool) {
        if let Some(part) = self.finished.last_mut()
            && (in_table || can_join(part.source.as_ref(), next.source.as_ref()))
        {
            part.lines.push(next.lines);
            part.usage += next.usage;
            if let (Some(source), Some(next)) = (&mut part.source, next.source) {
                source.join(next);
            }
        } else {
            self.finished.push(Part {
                lines: next.lines.into(),
                usage: next.usage,
                source: next.source,
            });
        }
    }
}

fn can_join(last: Option<&Source>, next: Option<&Source>) -> bool {
    match (last, next) {
        (None, None) => true,
        (Some(last), Some(next)) => {
            last.bytes.end == next.bytes.start && last.bytes.len() < SMALL_PART_BYTES
        }
        _ => false,
    }
}

/// Groups pieces that can only be laid out together.
fn segments(pieces: Vec<Piece>) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    for piece in pieces {
        let place = piece.restart.filter(|place| !place.splits_block());
        if place.is_none()
            && let Some(segment) = segments.last_mut()
        {
            segment.lines.extend(piece.lines);
            segment.usage += piece.usage;
            segment.is_code &= piece.is_code;
        } else {
            segments.push(Segment {
                line: if segments.is_empty() { 0 } else { piece.line },
                place,
                lines: piece.lines,
                usage: piece.usage,
                is_code: piece.is_code,
            });
        }
    }
    segments
}

fn has_text(lines: &[RenderedLine]) -> bool {
    lines
        .iter()
        .any(|line| !ChatHistory::line_text(line).is_empty())
}

#[cfg(test)]
mod tests;
