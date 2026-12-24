use std::rc::Rc;

use comrak::nodes::{ListDelimType, ListType, NodeCodeBlock, NodeList, TableAlignment};
use ratatui::style::Style;

use super::definitions::footnote_marker;
use super::{ChatHistory, RenderedLine, RenderedSpan};

/// A line of a text where parsing and layout can start without the text before it.
#[derive(Clone)]
pub(in super::super) struct Place {
    pub(super) levels: Vec<Level>,
    pub(super) leaf: Leaf,
}

impl Default for Place {
    fn default() -> Self {
        Self {
            levels: vec![Level::new(Container::Document)],
            leaf: Leaf::Block,
        }
    }
}

impl Place {
    pub(in super::super) fn in_table(&self) -> bool {
        matches!(self.leaf, Leaf::Table(_))
    }

    /// The column widths that the rows before this place are laid out with.
    pub(in super::super) fn columns(&self) -> Option<&Rc<Vec<usize>>> {
        if let Leaf::Table(table) = &self.leaf {
            Some(&table.columns)
        } else {
            None
        }
    }

    pub(in super::super) fn set_columns(&mut self, columns: Rc<Vec<usize>>) {
        if let Leaf::Table(table) = &mut self.leaf {
            table.columns = columns;
        }
    }

    /// Whether text that leaves its containers in the states `ends` still leads up to this place.
    pub(in super::super) fn follows(&self, ends: &[LevelState]) -> bool {
        let innermost = self.levels.len() - 1;
        let starts_block = matches!(self.leaf, Leaf::Block);
        ends.len() >= self.levels.len()
            && self
                .levels
                .iter()
                .zip(ends)
                .enumerate()
                .all(|(depth, (level, end))| {
                    level.state.has_lines == end.has_lines
                        && (level.state.new_block == end.new_block
                            || (starts_block && depth == innermost))
                })
    }

    /// Whether the line here continues a block that starts before it.
    pub(in super::super) fn splits_block(&self) -> bool {
        matches!(self.leaf, Leaf::Table(_) | Leaf::Code(_))
    }

    /// Text that opens the same blocks as the text before this place. Every container in it holds
    /// one paragraph.
    pub(super) fn opening(&self) -> String {
        let mut text = String::new();
        let mut indent = String::new();
        for level in &self.levels {
            let (marker, continuation) = match &level.container {
                Container::Document => continue,
                Container::Quote => (String::from("> "), String::from("> ")),
                Container::Item(list, _) => (
                    opening_marker(list),
                    " ".repeat(list.marker_offset + list.padding),
                ),
                Container::Footnote(name) => (footnote_marker(name), " ".repeat(4)),
            };
            text.push_str(&format!("{indent}{marker}x\n"));
            indent.push_str(&continuation);
            text.push_str(indent.trim_end());
            text.push('\n');
        }
        match &self.leaf {
            Leaf::Block | Leaf::Item(_) => {}
            Leaf::Code(fence) => text.push_str(&format!("{indent}{fence}\n")),
            Leaf::Table(table) => {
                text.push_str(&format!(
                    "{indent}{}|\n",
                    "|x".repeat(table.alignments.len())
                ));
                text.push_str(&indent);
                for alignment in table.alignments.iter() {
                    text.push_str(match alignment {
                        TableAlignment::None => "|-",
                        TableAlignment::Left => "|:-",
                        TableAlignment::Center => "|:-:",
                        TableAlignment::Right => "|-:",
                    });
                }
                text.push_str("|\n");
            }
        }
        text
    }
}

fn opening_marker(list: &NodeList) -> String {
    let marker = match list.list_type {
        ListType::Bullet => char::from(list.bullet_char).to_string(),
        ListType::Ordered => {
            let delimiter = match list.delimiter {
                ListDelimType::Period => '.',
                ListDelimType::Paren => ')',
            };
            format!(
                "{}{delimiter}",
                "1".repeat(list.padding.saturating_sub(2).clamp(1, 9))
            )
        }
    };
    let space = list.padding.saturating_sub(marker.len()).max(1);
    format!(
        "{}{marker}{}",
        " ".repeat(list.marker_offset),
        " ".repeat(space)
    )
}

#[derive(Clone)]
pub(super) enum Leaf {
    Block,
    /// The next item of a list, with its number.
    Item(usize),
    Code(Rc<str>),
    Table(OpenTable),
}

impl Leaf {
    pub(super) fn code(code: &NodeCodeBlock) -> Self {
        let fence = char::from(code.fence_char)
            .to_string()
            .repeat(code.fence_length);
        Self::Code(format!("{}{fence}", " ".repeat(code.fence_offset)).into())
    }
}

#[derive(Clone)]
pub(super) struct OpenTable {
    pub(super) alignments: Rc<[TableAlignment]>,
    /// The widest cell so far in each column.
    pub(super) widest: Vec<usize>,
    pub(super) columns: Rc<Vec<usize>>,
}

/// A container block that a line is in.
#[derive(Clone)]
pub(super) struct Level {
    pub(super) container: Container,
    prefixes: Option<Prefixes>,
    pub(super) state: LevelState,
}

#[derive(Clone, Copy, Default)]
pub(in super::super) struct LevelState {
    has_lines: bool,
    /// Whether the next line starts another block in this container.
    pub(super) new_block: bool,
}

#[derive(Clone)]
pub(super) enum Container {
    Document,
    Quote,
    Item(Box<NodeList>, usize),
    Footnote(String),
}

#[derive(Clone)]
struct Prefixes {
    first: RenderedSpan,
    rest: RenderedSpan,
}

impl Level {
    pub(super) fn new(container: Container) -> Self {
        Self {
            container,
            prefixes: None,
            state: LevelState::default(),
        }
    }

    pub(super) fn prefixed(
        container: Container,
        first: &str,
        rest: &str,
        style: Style,
        width: usize,
    ) -> Self {
        let prefix = |text| RenderedSpan {
            text: crate::components::fitting_prefix(text, width).0.to_string(),
            style,
        };
        Self {
            prefixes: Some(Prefixes {
                first: prefix(first),
                rest: prefix(rest),
            }),
            ..Self::new(container)
        }
    }
}

/// Adds what the containers in `levels` put around the next lines of a text.
pub(super) fn contain(
    levels: &mut [Level],
    lines: Vec<RenderedLine>,
    normal: Style,
) -> Vec<RenderedLine> {
    if lines.is_empty() {
        return lines;
    }
    let mut contained = Vec::with_capacity(lines.len() + 1);
    for depth in 1..=levels.len() {
        if let Some(levels) = levels.get_mut(..depth)
            && let Some(level) = levels.last_mut()
            && std::mem::take(&mut level.state.new_block)
            && level.state.has_lines
        {
            let mut blank = ChatHistory::single_span_line(String::new(), normal);
            add_prefixes(levels, &mut blank);
            contained.push(blank);
        }
    }
    for mut line in lines {
        add_prefixes(levels, &mut line);
        contained.push(line);
    }
    contained
}

fn add_prefixes(levels: &mut [Level], line: &mut RenderedLine) {
    for level in levels.iter_mut().rev() {
        if let Some(prefixes) = &level.prefixes {
            let prefix = if level.state.has_lines {
                &prefixes.rest
            } else {
                &prefixes.first
            };
            line.spans.insert(0, prefix.clone());
        }
        level.state.has_lines = true;
    }
}
