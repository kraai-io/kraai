use std::collections::VecDeque;

use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation;

use super::{ChatHistory, RenderedLine, RenderedSpan, display_width};

pub(super) fn push_prose(
    lines: &mut Vec<RenderedLine>,
    spans: &[RenderedSpan],
    width: usize,
    style: Style,
) {
    if width == 0 {
        return;
    }
    let mut graphemes = spans
        .iter()
        .flat_map(|span| {
            span.text
                .graphemes(true)
                .map(move |text| (text, span.style, display_width(text)))
        })
        .peekable();
    if graphemes.peek().is_none() {
        lines.push(ChatHistory::single_span_line(String::new(), style));
        return;
    }
    let mut pending = VecDeque::new();
    let mut used = 0;
    while graphemes.peek().is_some() {
        let mut boundary = None;
        let mut in_word = !pending.is_empty();
        while let Some(&(text, style, size)) = graphemes.peek() {
            let whitespace = text.chars().all(char::is_whitespace);
            if whitespace && in_word {
                boundary = Some(pending.len());
            }
            if used + size > width {
                break;
            }
            graphemes.next();
            pending.push_back((text, style, size));
            used += size;
            in_word = !whitespace;
        }
        let wrapped = graphemes.peek().is_some();
        let end = boundary.filter(|_| wrapped).unwrap_or(pending.len());
        let mut row: Vec<RenderedSpan> = Vec::new();
        for (text, style, size) in pending.drain(..end) {
            used -= size;
            if let Some(last) = row.last_mut()
                && last.style == style
            {
                last.text.push_str(text);
            } else {
                row.push(RenderedSpan {
                    text: text.to_owned(),
                    style,
                });
            }
        }
        lines.push(RenderedLine {
            spans: row,
            bg: style.bg,
        });
        if end == 0 {
            graphemes.next();
        }
        while let Some((_, _, size)) =
            pending.pop_front_if(|(text, _, _)| text.chars().all(char::is_whitespace))
        {
            used -= size;
        }
        while pending.is_empty()
            && graphemes
                .peek()
                .is_some_and(|(text, _, _)| text.chars().all(char::is_whitespace))
        {
            graphemes.next();
        }
    }
}

pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let style = Style::default();
    let mut lines = Vec::new();
    push_prose(
        &mut lines,
        &[RenderedSpan {
            text: text.to_owned(),
            style,
        }],
        width,
        style,
    );
    lines.iter().map(ChatHistory::line_text).collect()
}

#[cfg(test)]
mod tests;
