use std::borrow::Cow;
use std::rc::Rc;

use comrak::{
    Arena, Options,
    nodes::{ListType, Node, NodeCodeBlock, NodeValue},
};
use ratatui::style::{Color, Modifier, Style};

use super::{ChatHistory, RenderedLine, RenderedSpan};

mod table;

use crate::theme::ACCENT;

pub(super) fn render_message(content: &str, width: usize, normal: Style) -> Vec<RenderedLine> {
    let arena = Arena::new();
    blocks(
        comrak::parse_document(&arena, content, &options()),
        width,
        normal,
    )
}

fn options() -> Options<'static> {
    let mut options = Options::default();
    options.extension.autolink = true;
    options.extension.footnotes = true;
    options.extension.strikethrough = true;
    options.extension.table = true;
    options.extension.tasklist = true;
    options.parse.leave_footnote_definitions = true;
    options.parse.leave_link_reference_definitions = true;
    options
}

/// Part of a text's layout that starts on its own source line.
pub(super) struct Piece {
    /// Source lines before this piece.
    pub(super) line: usize,
    pub(super) lines: Vec<RenderedLine>,
    pub(super) separated: bool,
    /// What must go before the text from here on for it to parse the same without the text
    /// before it, or `None` when the parse depends on that text.
    pub(super) restart: Option<Rc<str>>,
}

impl Piece {
    pub(super) fn has_text(&self) -> bool {
        self.lines
            .iter()
            .any(|line| !ChatHistory::line_text(line).is_empty())
    }
}

/// Splits a text into its top-level blocks and the lines of its fenced code, and counts how many
/// leading pieces stay the same whatever is appended. `None` when definitions tie the text
/// together.
///
/// Complete lines settle every block but the last. The partial line after them can extend that
/// block, start another, or split a table off its end.
pub(super) fn pieces(content: &str, width: usize, normal: Style) -> Option<(Vec<Piece>, usize)> {
    let arena = Arena::new();
    let root = comrak::parse_document(&arena, content, &options());
    if root.descendants().any(is_definition) {
        return None;
    }
    let source: Vec<&str> = content.split('\n').collect();
    let children: Vec<Node<'_>> = root.children().collect();
    let mut pieces = Vec::new();
    let mut final_pieces = 0;
    for (index, node) in children.iter().enumerate() {
        let data = node.data();
        let line = data.sourcepos.start.line.checked_sub(1)?;
        let following = children.len() - index - 1;
        let settled = following > 1
            || (following == 1
                && children
                    .last()
                    .is_some_and(|last| last.data().sourcepos.start.line + 2 <= source.len()));
        if let NodeValue::CodeBlock(code) = &data.value
            && code.fenced
        {
            pieces.push(Piece {
                line,
                lines: code_label(code, width, normal),
                separated: true,
                restart: Some(Rc::default()),
            });
            let opening: Rc<str> =
                format!("{}\n", source.get(line).copied().unwrap_or_default()).into();
            let code_lines = without_final_newline(&code.literal).split('\n');
            let line_count = code_lines.clone().count();
            pieces.extend(code_lines.enumerate().map(|(index, source)| Piece {
                line: line + 1 + index,
                lines: code_line(source, width, normal),
                separated: false,
                restart: Some(opening.clone()),
            }));
            if settled {
                final_pieces = pieces.len();
            } else if line_count > 2 {
                final_pieces = pieces.len() - 2;
            }
        } else {
            let after_blank = line
                .checked_sub(1)
                .and_then(|previous| source.get(previous))
                .is_some_and(|previous| previous.trim().is_empty());
            let byte_order_mark = source
                .get(line)
                .is_some_and(|source| source.starts_with('\u{feff}'));
            pieces.push(Piece {
                line,
                lines: blocks(node, width, normal),
                separated: true,
                restart: (after_blank && !byte_order_mark).then(Rc::default),
            });
            if settled {
                final_pieces = pieces.len();
            }
        }
    }
    Some((pieces, final_pieces))
}

fn is_definition(node: Node<'_>) -> bool {
    matches!(
        node.data().value,
        NodeValue::LinkReferenceDefinition(_) | NodeValue::FootnoteDefinition(_)
    )
}

fn blocks(node: Node<'_>, width: usize, normal: Style) -> Vec<RenderedLine> {
    let mut lines = Vec::new();
    let data = node.data();
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "any other node renders its children as blocks"
    )]
    match &data.value {
        NodeValue::Heading(_) | NodeValue::Paragraph => {
            let style = if matches!(data.value, NodeValue::Heading(_)) {
                normal.fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                normal
            };
            let spans = inline(node, style);
            let mut part = Vec::new();
            for span in spans {
                for (index, text) in span.text.split('\n').enumerate() {
                    if index > 0 {
                        super::wrapping::push_prose(&mut lines, &part, width, style);
                        part.clear();
                    }
                    part.push(RenderedSpan {
                        text: text.to_string(),
                        style: span.style,
                    });
                }
            }
            super::wrapping::push_prose(&mut lines, &part, width, style);
        }
        NodeValue::CodeBlock(code) => {
            lines = code_label(code, width, normal);
            for source in without_final_newline(&code.literal).split('\n') {
                lines.extend(code_line(source, width, normal));
            }
        }
        NodeValue::HtmlBlock(html) => ChatHistory::push_wrapped_lines(
            &mut lines,
            without_final_newline(&html.literal),
            width,
            normal,
            "",
            "",
        ),
        NodeValue::Table(table) => lines = table::render(node, &table.alignments, width, normal),
        NodeValue::List(list) => {
            for (index, item) in node.children().enumerate() {
                let mut marker = match list.list_type {
                    ListType::Ordered => format!("{}. ", list.start.saturating_add(index)),
                    ListType::Bullet => String::from("• "),
                };
                let task = if let NodeValue::TaskItem(task) = &item.data().value {
                    Some(task.symbol.is_some())
                } else {
                    None
                };
                if let Some(checked) = task {
                    marker.push_str(if checked { "[x] " } else { "[ ] " });
                }
                let indent = " ".repeat(crate::components::display_width(&marker));
                let mut child = child_blocks(item, width.saturating_sub(indent.len()), normal);
                if child.is_empty() && task.is_some() {
                    child.push(ChatHistory::single_span_line(String::new(), normal));
                }
                lines.extend(prefixed(child, &marker, &indent, normal, width));
            }
        }
        NodeValue::FootnoteDefinition(footnote) => {
            let marker = format!("[^{}]: ", footnote.name);
            let indent = " ".repeat(crate::components::display_width(&marker));
            if indent.len() > width / 2 {
                ChatHistory::push_wrapped_lines(
                    &mut lines,
                    marker.trim_end(),
                    width,
                    normal,
                    "",
                    "",
                );
                lines.extend(child_blocks(node, width, normal));
            } else {
                let child = child_blocks(node, width.saturating_sub(indent.len()), normal);
                lines = prefixed(child, &marker, &indent, normal, width);
            }
        }
        NodeValue::BlockQuote => {
            let child = child_blocks(node, width.saturating_sub(2), normal);
            lines = prefixed(child, "│ ", "│ ", normal.fg(Color::DarkGray), width);
        }
        NodeValue::ThematicBreak(_) => {
            lines.push(ChatHistory::single_span_line(
                "─".repeat(width.min(32)),
                normal.fg(Color::DarkGray),
            ));
        }
        _ => lines = child_blocks(node, width, normal),
    }
    lines
}

fn child_blocks(node: Node<'_>, width: usize, normal: Style) -> Vec<RenderedLine> {
    let mut lines = Vec::new();
    for child in node.children() {
        append_block(&mut lines, blocks(child, width, normal), normal);
    }
    lines
}

fn code_label(code: &NodeCodeBlock, width: usize, normal: Style) -> Vec<RenderedLine> {
    let label = code.info.split_whitespace().next().unwrap_or("code");
    let mut lines = Vec::new();
    ChatHistory::push_wrapped_lines(&mut lines, label, width, normal.fg(ACCENT), "", "");
    lines
}

fn code_line(source: &str, width: usize, normal: Style) -> Vec<RenderedLine> {
    let mut row = Vec::new();
    ChatHistory::push_wrapped_spans(
        &mut row,
        &[RenderedSpan {
            text: source.to_string(),
            style: normal,
        }],
        width.saturating_sub(2),
        normal,
        "",
        "",
    );
    prefixed(row, "│ ", "│ ", normal.fg(Color::DarkGray), width)
}

fn without_final_newline(text: &str) -> &str {
    text.strip_suffix('\n').unwrap_or(text)
}

pub(super) fn append_block(lines: &mut Vec<RenderedLine>, next: Vec<RenderedLine>, normal: Style) {
    if next.is_empty() {
        return;
    }
    if !lines.is_empty() {
        lines.push(ChatHistory::single_span_line(String::new(), normal));
    }
    lines.extend(next);
}

fn prefixed(
    lines: Vec<RenderedLine>,
    first: &str,
    rest: &str,
    style: Style,
    width: usize,
) -> Vec<RenderedLine> {
    lines
        .into_iter()
        .enumerate()
        .map(|(index, mut line)| {
            let prefix = if index == 0 { first } else { rest };
            line.spans.insert(
                0,
                RenderedSpan {
                    text: crate::components::fitting_prefix(prefix, width)
                        .0
                        .to_string(),
                    style,
                },
            );
            line
        })
        .collect()
}

fn inline(node: Node<'_>, style: Style) -> Vec<RenderedSpan> {
    let data = node.data();
    let mut spans = Vec::new();
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "any other node renders its children in the surrounding style"
    )]
    let (text, style) = match &data.value {
        NodeValue::Strong(_) => (None, style.add_modifier(Modifier::BOLD)),
        NodeValue::Emph(_) => (None, style.add_modifier(Modifier::ITALIC)),
        NodeValue::Strikethrough(_) => (None, style.add_modifier(Modifier::CROSSED_OUT)),
        NodeValue::Link(_) => (None, style.add_modifier(Modifier::UNDERLINED)),
        NodeValue::Text(text) => (Some(Cow::Borrowed(text.as_ref())), style),
        NodeValue::Code(code) => (Some(Cow::Borrowed(code.literal.as_str())), style.fg(ACCENT)),
        NodeValue::HtmlInline(html) => (Some(Cow::Borrowed(html.as_str())), style),
        NodeValue::SoftBreak | NodeValue::LineBreak => (Some(Cow::Borrowed("\n")), style),
        NodeValue::FootnoteReference(footnote) => {
            (Some(Cow::Owned(format!("[^{}]", footnote.name))), style)
        }
        _ => (None, style),
    };
    if let Some(text) = text {
        spans.push(RenderedSpan {
            text: crate::components::normalize_terminal_text(&text).into_owned(),
            style,
        });
    }
    for child in node.children() {
        spans.extend(inline(child, style));
    }
    if let NodeValue::Link(link) = &data.value {
        let label: String = spans.iter().map(|span| span.text.as_str()).collect();
        if label != link.url {
            spans.push(RenderedSpan {
                text: format!(
                    " ({})",
                    crate::components::normalize_terminal_text(&link.url)
                ),
                style,
            });
        }
    }
    spans
}

#[cfg(test)]
mod tests;
