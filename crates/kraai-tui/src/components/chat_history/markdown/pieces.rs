use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use comrak::nodes::{Node, NodeCodeBlock, NodeTable, NodeValue};
use comrak::options::BrokenLinkReference;
use comrak::{Arena, parse_document};
use ratatui::style::{Color, Style};

use super::definitions::{Definition, Known, Label, LookedUp, Mentions, definition, footnote_name};
use super::place::{Container, Leaf, Level, LevelState, OpenTable, Place, contain};
use super::{
    ChatHistory, RenderedLine, blocks, code_label, code_line, item_lines, item_marker, options,
    table, without_final_newline,
};

/// Part of a text's layout that starts on its own source line.
#[derive(Default)]
pub(in super::super) struct Piece {
    /// Source lines before this piece.
    pub(in super::super) line: usize,
    pub(in super::super) lines: Vec<RenderedLine>,
    /// Where to continue from this piece on, once no later text can change what comes before it.
    pub(in super::super) restart: Option<Rc<Place>>,
    pub(in super::super) definitions: Vec<(Label, Definition)>,
    pub(in super::super) usage: Usage,
    pub(in super::super) is_code: bool,
}

/// What counts towards comrak's limits on a whole text.
#[derive(Clone, Copy, Default)]
pub(in super::super) struct Usage {
    pub(in super::super) table_cells: usize,
    pub(in super::super) reference_bytes: usize,
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, other: Self) {
        self.table_cells += other.table_cells;
        self.reference_bytes += other.reference_bytes;
    }
}

pub(in super::super) struct Layout {
    pub(in super::super) pieces: Vec<Piece>,
    pub(in super::super) mentions: Mentions,
    /// The table that the text starts in.
    pub(in super::super) table: Option<TableWidths>,
    /// How the text leaves the containers it ends in, outermost first.
    pub(in super::super) ends: Vec<LevelState>,
}

pub(in super::super) struct TableWidths {
    pub(in super::super) widest: Vec<usize>,
    pub(in super::super) columns: Rc<Vec<usize>>,
    /// The columns that the rows before the text need by themselves.
    pub(in super::super) finished_columns: Rc<Vec<usize>>,
}

/// comrak stops resolving links once their definitions add up to more than this. A longer text gets
/// a higher limit.
pub(in super::super) const MAX_REFERENCE_BYTES: usize = 100_000;

/// Lays out the text that starts at `place`. A table at its end gets columns for cells as wide as
/// `widest`. `None` when comrak may have stopped resolving links.
pub(in super::super) fn lay_out(
    source: &str,
    place: &Place,
    widest: &[usize],
    known: Known<'_>,
    width: usize,
    normal: Style,
) -> Option<Layout> {
    let mut mentions = Mentions::of_footnotes(source);
    let looked_up = Mutex::new(LookedUp::default());
    let mut before = known.footnotes(&mentions);
    if !before.is_empty() {
        before.push_str("#\n");
    }
    let skipped = before.matches('\n').count();
    let opening = place.opening();
    before.push_str(&opening);
    let start = before.matches('\n').count();
    // comrak only ignores a byte order mark on the first line.
    let mark = if skipped > 0 && opening.is_empty() {
        "\u{feff}"
    } else {
        ""
    };
    before.push_str(source.strip_prefix(mark).unwrap_or(source));

    let arena = Arena::new();
    let root = {
        let resolve = |reference: BrokenLinkReference<'_>| known.resolve(&reference, &looked_up);
        let mut options = options();
        options.parse.broken_link_callback = Some(Arc::new(resolve));
        parse_document(&arena, &before, &options)
    };
    let looked_up = looked_up
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    if looked_up.bytes > MAX_REFERENCE_BYTES {
        return None;
    }
    let mut parsed_bytes = 0;
    let mut reference_bytes = 0;
    let mut longest_definition = 0;
    for node in root.descendants() {
        let value = &mut node.data_mut().value;
        if let NodeValue::LinkReferenceDefinition(link) = value {
            longest_definition = longest_definition.max(link.url.len() + link.title.len());
        }
        if let NodeValue::Link(link) | NodeValue::Image(link) = value
            && link.reference.is_some()
        {
            parsed_bytes += link.url.len() + link.title.len();
            known.correct(link);
            reference_bytes += link.url.len() + link.title.len();
            if reference_bytes > MAX_REFERENCE_BYTES {
                return None;
            }
        }
    }
    if parsed_bytes + longest_definition > MAX_REFERENCE_BYTES {
        return None;
    }
    mentions.add_links(looked_up.labels);

    let mut splitter = Splitter {
        source: before.split('\n').collect(),
        start,
        place,
        widest,
        normal,
        levels: Vec::new(),
        pieces: Vec::new(),
        table: None,
        ends: Vec::new(),
    };
    splitter.continued(root, 0, skipped, width);
    Some(Layout {
        pieces: splitter.pieces,
        mentions,
        table: splitter.table,
        ends: splitter.ends,
    })
}

struct Splitter<'a> {
    source: Vec<&'a str>,
    /// Lines before the text itself.
    start: usize,
    place: &'a Place,
    widest: &'a [usize],
    normal: Style,
    levels: Vec<Level>,
    pieces: Vec<Piece>,
    table: Option<TableWidths>,
    ends: Vec<LevelState>,
}

impl Splitter<'_> {
    /// Splits a container that `place` is in.
    fn continued(&mut self, container: Node<'_>, depth: usize, skipped: usize, width: usize) {
        let Some(level) = self.place.levels.get(depth) else {
            return;
        };
        self.enter(level.clone());
        let mut children = container
            .children()
            .filter(|child| line(child) >= skipped)
            .skip(usize::from(depth > 0));
        let mut leaf = None;
        if let Some(level) = self.place.levels.get(depth + 1) {
            if let Some(child) = children.next() {
                match &level.container {
                    Container::Document => {}
                    Container::Quote => {
                        self.continued(child, depth + 1, 0, width.saturating_sub(2));
                    }
                    Container::Footnote(name) => {
                        let inner = footnote_width(name, width);
                        self.continued(child, depth + 1, 0, inner);
                    }
                    Container::Item(_, number) => {
                        self.items(child, *number, Some(depth + 1), None, width);
                    }
                }
            }
        } else {
            leaf = Some(&self.place.leaf);
        }
        let children: Vec<Node<'_>> = children.collect();
        self.children(&children, None, leaf, width);
        self.leave();
    }

    fn children(
        &mut self,
        children: &[Node<'_>],
        container_line: Option<usize>,
        mut leaf: Option<&Leaf>,
        width: usize,
    ) {
        for (index, node) in children.iter().copied().enumerate() {
            let continued = leaf.take().filter(|leaf| !matches!(leaf, Leaf::Block));
            if continued.is_none()
                && let Some(level) = self.levels.last_mut()
            {
                level.state.new_block = true;
            }
            let next = children.get(index + 1).copied();
            let restart = self.block_restart(
                node,
                children.get(..index).unwrap_or_default(),
                next.is_some(),
                container_line,
            );
            let settled = next
                .is_some_and(|next| children.len() > index + 2 || self.has_two_lines(line(next)));
            self.block(node, continued, restart, settled, width);
        }
    }

    fn block(
        &mut self,
        node: Node<'_>,
        continued: Option<&Leaf>,
        restart: Option<Rc<Place>>,
        settled: bool,
        width: usize,
    ) {
        let data = node.data();
        let decompose = continued.is_some() || !settled;
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "any other node becomes one piece"
        )]
        match &data.value {
            NodeValue::CodeBlock(code) if code.fenced => {
                self.code(node, code, continued.is_some(), restart, width);
            }
            NodeValue::Table(properties) if decompose => {
                self.rows(node, properties, continued, restart, width);
            }
            NodeValue::List(list) if decompose => {
                let number = if let Some(Leaf::Item(number)) = continued {
                    *number
                } else {
                    list.start
                };
                self.items(node, number, None, restart, width);
            }
            NodeValue::BlockQuote if decompose => {
                self.container(node, Vec::new(), restart);
                let style = self.normal.fg(Color::DarkGray);
                let level = Level::prefixed(Container::Quote, "│ ", "│ ", style, width);
                self.nested(node, level, width.saturating_sub(2));
            }
            NodeValue::FootnoteDefinition(footnote) if decompose => {
                let name = footnote_name(footnote);
                let marker = format!("[^{name}]: ");
                let indent = " ".repeat(crate::components::display_width(&marker));
                let inner = footnote_width(&name, width);
                let container = Container::Footnote(name);
                let mut lines = Vec::new();
                let level = if indent.len() > width / 2 {
                    ChatHistory::push_wrapped_lines(
                        &mut lines,
                        marker.trim_end(),
                        width,
                        self.normal,
                        "",
                        "",
                    );
                    Level::new(container)
                } else {
                    Level::prefixed(container, &marker, &indent, self.normal, width)
                };
                self.container(node, lines, restart);
                self.nested(node, level, inner);
            }
            _ => {
                let lines = blocks(node, width, self.normal);
                self.whole(node, lines, restart);
            }
        }
    }

    fn nested(&mut self, node: Node<'_>, level: Level, width: usize) {
        self.enter(level);
        let children: Vec<Node<'_>> = node.children().collect();
        self.children(&children, Some(line(node)), None, width);
        self.leave();
    }

    fn enter(&mut self, level: Level) {
        self.ends.truncate(self.levels.len());
        self.levels.push(level);
    }

    fn leave(&mut self) {
        if let Some(level) = self.levels.pop() {
            let depth = self.levels.len();
            if self.ends.len() <= depth {
                self.ends.resize_with(depth + 1, LevelState::default);
            }
            if let Some(end) = self.ends.get_mut(depth) {
                *end = level.state;
            }
        }
    }

    fn push(&mut self, mut piece: Piece) {
        self.ends.truncate(self.levels.len());
        piece.lines = contain(&mut self.levels, piece.lines, self.normal);
        self.pieces.push(piece);
    }

    fn container(&mut self, node: Node<'_>, lines: Vec<RenderedLine>, restart: Option<Rc<Place>>) {
        self.push(Piece {
            line: self.text_line(node),
            lines,
            restart,
            definitions: definition(node).into_iter().collect(),
            ..Piece::default()
        });
    }

    fn whole(&mut self, node: Node<'_>, lines: Vec<RenderedLine>, restart: Option<Rc<Place>>) {
        let mut definitions = Vec::new();
        let mut usage = Usage::default();
        for node in node.descendants() {
            definitions.extend(definition(node));
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "no other node counts towards a limit"
            )]
            match &node.data().value {
                NodeValue::TableCell => usage.table_cells += 1,
                NodeValue::Link(link) | NodeValue::Image(link) if link.reference.is_some() => {
                    usage.reference_bytes += link.url.len() + link.title.len();
                }
                _ => {}
            }
        }
        self.push(Piece {
            line: self.text_line(node),
            lines,
            restart,
            definitions,
            usage,
            is_code: false,
        });
    }

    fn items(
        &mut self,
        list: Node<'_>,
        first_number: usize,
        continued: Option<usize>,
        mut restart: Option<Rc<Place>>,
        width: usize,
    ) {
        let kind = if let NodeValue::List(list) = &list.data().value {
            list.list_type
        } else {
            return;
        };
        for (index, item) in list.children().enumerate() {
            let number = first_number.saturating_add(index);
            if index == 0
                && let Some(depth) = continued
            {
                let marker = item_marker(kind, number, None);
                let inner = width.saturating_sub(crate::components::display_width(&marker));
                self.continued(item, depth, 0, inner);
                continue;
            }
            if index > 0 {
                restart = self
                    .is_complete(line(item))
                    .then(|| self.place(Leaf::Item(number)));
            }
            let restart = restart.take();
            let data = item.data();
            if let NodeValue::Item(properties) = &data.value
                && item.next_sibling().is_none()
            {
                let marker = item_marker(kind, number, None);
                let indent = " ".repeat(crate::components::display_width(&marker));
                let container = Container::Item(Box::new(properties.clone()), number);
                let level = Level::prefixed(container, &marker, &indent, self.normal, width);
                self.container(item, Vec::new(), restart);
                self.nested(item, level, width.saturating_sub(indent.len()));
            } else {
                let lines = item_lines(item, kind, number, width, self.normal);
                self.whole(item, lines, restart);
            }
        }
    }

    fn code(
        &mut self,
        node: Node<'_>,
        code: &NodeCodeBlock,
        continued: bool,
        restart: Option<Rc<Place>>,
        width: usize,
    ) {
        if !continued {
            self.push(Piece {
                line: self.text_line(node),
                lines: code_label(code, width, self.normal),
                restart,
                is_code: true,
                ..Piece::default()
            });
        }
        let place = self.place(Leaf::code(code));
        let first = line(node) + 1;
        for (index, text) in without_final_newline(&code.literal).split('\n').enumerate() {
            let line = first + index;
            self.push(Piece {
                line: line.saturating_sub(self.start),
                lines: code_line(text, width, self.normal),
                restart: (index > 0 && self.is_complete(line)).then(|| place.clone()),
                is_code: true,
                ..Piece::default()
            });
        }
    }

    fn rows(
        &mut self,
        node: Node<'_>,
        table: &NodeTable,
        continued: Option<&Leaf>,
        mut restart: Option<Rc<Place>>,
        width: usize,
    ) {
        let mut open = if let Some(Leaf::Table(table)) = continued {
            table.clone()
        } else {
            OpenTable {
                alignments: table.alignments.clone().into(),
                widest: vec![1; table.alignments.len()],
                columns: Rc::default(),
            }
        };
        let finished_columns = Rc::new(table::fit(&open.widest, width));
        let mut widest = open.widest.clone();
        if node
            .ancestors()
            .all(|ancestor| ancestor.next_sibling().is_none())
        {
            for (size, other) in widest.iter_mut().zip(self.widest) {
                *size = (*size).max(*other);
            }
        }
        let rows: Vec<(Node<'_>, table::Cells)> = node
            .children()
            .skip(usize::from(continued.is_some()))
            .map(|row| (row, table::cells(row, self.normal)))
            .collect();
        for (_, cells) in &rows {
            table::widen(&mut widest, cells, width);
        }
        open.columns = Rc::new(table::fit(&widest, width));
        for (index, (row, cells)) in rows.into_iter().enumerate() {
            let is_header = index == 0 && continued.is_none();
            if !is_header {
                restart = Some(self.place(Leaf::Table(open.clone())));
            }
            table::widen(&mut open.widest, &cells, width);
            let lines = table::row_lines(
                cells,
                is_header,
                &open.columns,
                &open.alignments,
                width,
                self.normal,
            );
            self.whole(row, lines, restart.take());
        }
        if continued.is_some() {
            self.table = Some(TableWidths {
                widest,
                columns: open.columns,
                finished_columns,
            });
        }
    }

    fn place(&self, leaf: Leaf) -> Rc<Place> {
        Rc::new(Place {
            levels: self.levels.clone(),
            leaf,
        })
    }

    fn block_restart(
        &self,
        node: Node<'_>,
        before: &[Node<'_>],
        is_followed: bool,
        container_line: Option<usize>,
    ) -> Option<Rc<Place>> {
        let line = line(node);
        if line <= self.start || container_line.is_some_and(|container| container == line) {
            return None;
        }
        let is_fence = matches!(&node.data().value, NodeValue::CodeBlock(code) if code.fenced);
        // A `>` that is indented far enough is text, not an empty line of a quote.
        let has_text_above = before
            .last()
            .is_some_and(|previous| previous.data().sourcepos.end.line >= line);
        let after_blank = self.source.get(line - 1).is_some_and(|above| {
            above.trim_matches(' ').is_empty()
                || (above.trim_matches([' ', '>']).is_empty() && !has_text_above)
        });
        let is_separate = after_blank
            && before
                .last()
                .is_some_and(|previous| !matches!(previous.data().value, NodeValue::List(_)));
        // A second blank line ends an item that only defines links, but not a reopened item, since
        // that has a paragraph.
        let is_in_empty_item = container_line.is_some()
            && self
                .levels
                .last()
                .is_some_and(|level| matches!(level.container, Container::Item(..)))
            && before
                .iter()
                .all(|node| matches!(node.data().value, NodeValue::LinkReferenceDefinition(_)));
        let has_byte_order_mark = self
            .source
            .get(line)
            .is_some_and(|source| source.starts_with('\u{feff}'));
        ((is_fence || after_blank)
            && (is_followed || is_separate || self.has_two_lines(line))
            && !has_byte_order_mark
            && !is_in_empty_item)
            .then(|| self.place(Leaf::Block))
    }

    fn is_complete(&self, line: usize) -> bool {
        line + 1 < self.source.len()
    }

    /// A table's second line decides that the line before it starts one.
    fn has_two_lines(&self, line: usize) -> bool {
        self.is_complete(line + 1)
    }

    fn text_line(&self, node: Node<'_>) -> usize {
        line(node).saturating_sub(self.start)
    }
}

fn footnote_width(name: &str, width: usize) -> usize {
    let indent = crate::components::display_width(&format!("[^{name}]: "));
    if indent > width / 2 {
        width
    } else {
        width.saturating_sub(indent)
    }
}

fn line(node: Node<'_>) -> usize {
    node.data().sourcepos.start.line.saturating_sub(1)
}
