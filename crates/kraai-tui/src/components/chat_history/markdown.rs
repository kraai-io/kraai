use std::borrow::Cow;

use comrak::{
    Arena, Options,
    nodes::{ListType, Node, NodeCodeBlock, NodeValue},
};
use ratatui::style::{Color, Modifier, Style};

use super::{ChatHistory, RenderedLine, RenderedSpan};

mod definitions;
mod pieces;
mod place;
mod table;

pub(super) use definitions::{Definitions, Known, Label, Mentions};
pub(super) use pieces::{Layout, MAX_REFERENCE_BYTES, Piece, TableWidths, Usage, lay_out};
pub(super) use place::Place;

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
                let number = list.start.saturating_add(index);
                lines.extend(item_lines(item, list.list_type, number, width, normal));
            }
        }
        NodeValue::FootnoteDefinition(footnote) => {
            let marker = format!("[^{}]: ", definitions::footnote_name(footnote));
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

fn item_marker(kind: ListType, number: usize, task: Option<bool>) -> String {
    let mut marker = match kind {
        ListType::Ordered => format!("{number}. "),
        ListType::Bullet => String::from("• "),
    };
    if let Some(checked) = task {
        marker.push_str(if checked { "[x] " } else { "[ ] " });
    }
    marker
}

fn item_lines(
    item: Node<'_>,
    kind: ListType,
    number: usize,
    width: usize,
    normal: Style,
) -> Vec<RenderedLine> {
    let task = if let NodeValue::TaskItem(task) = &item.data().value {
        Some(task.symbol.is_some())
    } else {
        None
    };
    let marker = item_marker(kind, number, task);
    let indent = " ".repeat(crate::components::display_width(&marker));
    let mut child = child_blocks(item, width.saturating_sub(indent.len()), normal);
    if child.is_empty() && task.is_some() {
        child.push(ChatHistory::single_span_line(String::new(), normal));
    }
    prefixed(child, &marker, &indent, normal, width)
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

fn append_block(lines: &mut Vec<RenderedLine>, next: Vec<RenderedLine>, normal: Style) {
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
            let label: String = footnote
                .texts
                .iter()
                .map(|(text, _)| text.as_str())
                .collect();
            (Some(Cow::Owned(format!("[{label}]"))), style)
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
