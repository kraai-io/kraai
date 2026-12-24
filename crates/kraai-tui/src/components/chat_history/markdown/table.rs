use comrak::nodes::{Node, TableAlignment};
use ratatui::style::{Color, Modifier, Style};

use super::{ChatHistory, RenderedLine, RenderedSpan, inline};
use crate::components::display_width;

pub(super) type Cells = Vec<Vec<RenderedSpan>>;

pub(super) fn render(
    table: Node<'_>,
    alignments: &[TableAlignment],
    width: usize,
    normal: Style,
) -> Vec<RenderedLine> {
    let rows: Vec<Cells> = table.children().map(|row| cells(row, normal)).collect();
    let mut widest = vec![1; alignments.len()];
    for row in &rows {
        widen(&mut widest, row, width);
    }
    let columns = fit(&widest, width);
    rows.into_iter()
        .enumerate()
        .flat_map(|(index, row)| row_lines(row, index == 0, &columns, alignments, width, normal))
        .collect()
}

pub(super) fn cells(row: Node<'_>, normal: Style) -> Cells {
    row.children().map(|cell| inline(cell, normal)).collect()
}

pub(super) fn widen(widest: &mut [usize], row: &Cells, width: usize) {
    for (size, cell) in widest.iter_mut().zip(row) {
        *size = (*size)
            .max(cell.iter().map(|span| display_width(&span.text)).sum())
            .min(width);
    }
}

/// The width of each column, or nothing when `width` is too narrow for columns.
pub(super) fn fit(widest: &[usize], width: usize) -> Vec<usize> {
    let gaps = widest.len().saturating_sub(1) * 3;
    if width < widest.len() + gaps {
        return Vec::new();
    }
    let mut widths = widest.to_vec();
    while widths.iter().sum::<usize>() + gaps > width {
        if let Some(size) = widths.iter_mut().max() {
            *size -= 1;
        }
    }
    widths
}

pub(super) fn row_lines(
    mut row: Cells,
    is_header: bool,
    columns: &[usize],
    alignments: &[TableAlignment],
    width: usize,
    normal: Style,
) -> Vec<RenderedLine> {
    let mut lines = Vec::new();
    if width == 0 {
        return lines;
    }
    if columns.is_empty() {
        if !is_header {
            lines.push(ChatHistory::single_span_line(String::new(), normal));
        }
        for cell in row {
            super::super::wrapping::push_prose(&mut lines, &cell, width, normal);
        }
        return lines;
    }
    if is_header {
        for span in row.iter_mut().flatten() {
            span.style = span.style.add_modifier(Modifier::BOLD).fg(super::ACCENT);
        }
    }
    let cells: Vec<Vec<RenderedLine>> = columns
        .iter()
        .enumerate()
        .map(|(column, size)| {
            let mut cell_lines = Vec::new();
            let cell = row.get(column).map(Vec::as_slice).unwrap_or_default();
            super::super::wrapping::push_prose(&mut cell_lines, cell, *size, normal);
            cell_lines
        })
        .collect();
    let height = cells.iter().map(Vec::len).max().unwrap_or(1);
    for line_index in 0..height {
        let mut spans = Vec::new();
        for (column, (cell, size)) in cells.iter().zip(columns).enumerate() {
            if column > 0 {
                spans.push(RenderedSpan {
                    text: String::from(" │ "),
                    style: normal.fg(Color::DarkGray),
                });
            }
            let content = cell
                .get(line_index)
                .map(|line| line.spans.clone())
                .unwrap_or_default();
            let used: usize = content.iter().map(|span| display_width(&span.text)).sum();
            let padding = size.saturating_sub(used);
            let left = match alignments.get(column) {
                Some(TableAlignment::Right) => padding,
                Some(TableAlignment::Center) => padding / 2,
                _ => 0,
            };
            spans.push(RenderedSpan {
                text: " ".repeat(left),
                style: normal,
            });
            spans.extend(content);
            spans.push(RenderedSpan {
                text: " ".repeat(padding - left),
                style: normal,
            });
        }
        lines.push(RenderedLine {
            spans,
            bg: normal.bg,
        });
    }
    if is_header {
        lines.push(ChatHistory::single_span_line(
            columns
                .iter()
                .map(|size| "─".repeat(*size))
                .collect::<Vec<_>>()
                .join("─┼─"),
            normal.fg(Color::DarkGray),
        ));
    }
    lines
}

#[cfg(test)]
mod tests;
