use std::path::Path;

use crate::WorkspaceFsError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactTextEdit {
    pub start_line: u32,
    pub end_line: u32,
    pub old_text: String,
    pub new_text: String,
}

pub fn apply_exact_edits(
    path: &Path,
    contents: &str,
    edits: &[ExactTextEdit],
) -> Result<String, WorkspaceFsError> {
    if edits.is_empty() {
        return Ok(contents.to_owned());
    }
    let lines = index_lines(contents);
    let mut pending = Vec::with_capacity(edits.len());
    for (index, edit) in edits.iter().enumerate() {
        pending.push(validate_edit(path, contents, &lines, index, edit)?);
    }

    pending.sort_by_key(|edit| (edit.start_line, edit.end_line));
    for window in pending.windows(2) {
        let [previous, current] = window else {
            continue;
        };
        if current.start_line <= previous.end_line {
            return Err(WorkspaceFsError::OverlappingEdits {
                path: path.to_path_buf(),
                first_start: previous.start_line,
                first_end: previous.end_line,
                second_start: current.start_line,
                second_end: current.end_line,
            });
        }
    }

    let output_len = pending.iter().fold(contents.len(), |length, edit| {
        length - (edit.end_byte - edit.start_byte) + edit.new_text.len()
    });
    let mut buffer = String::with_capacity(output_len);
    let mut remaining = contents;
    let mut consumed = 0;
    for edit in pending {
        let (unchanged, tail) = remaining.split_at(edit.start_byte - consumed);
        let (_, tail) = tail.split_at(edit.end_byte - edit.start_byte);
        buffer.push_str(unchanged);
        buffer.push_str(edit.new_text);
        remaining = tail;
        consumed = edit.end_byte;
    }
    buffer.push_str(remaining);
    Ok(buffer)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineSpan {
    content_start: usize,
    content_end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingEdit<'a> {
    start_line: usize,
    end_line: usize,
    start_byte: usize,
    end_byte: usize,
    new_text: &'a str,
}

fn validate_edit<'a>(
    path: &Path,
    contents: &str,
    lines: &[LineSpan],
    index: usize,
    edit: &'a ExactTextEdit,
) -> Result<PendingEdit<'a>, WorkspaceFsError> {
    at_given_lines(path, contents, lines, index, edit)
        .or_else(|error| unique_match(contents, lines, edit).ok_or(error))
}

fn at_given_lines<'a>(
    path: &Path,
    contents: &str,
    lines: &[LineSpan],
    index: usize,
    edit: &'a ExactTextEdit,
) -> Result<PendingEdit<'a>, WorkspaceFsError> {
    let edit_number = index.saturating_add(1);
    let start_line =
        usize::try_from(edit.start_line).map_err(|_error| WorkspaceFsError::InvalidLineRange {
            path: path.to_path_buf(),
            edit_number,
            start_line: edit.start_line,
            end_line: edit.end_line,
        })?;
    let end_line =
        usize::try_from(edit.end_line).map_err(|_error| WorkspaceFsError::InvalidLineRange {
            path: path.to_path_buf(),
            edit_number,
            start_line: edit.start_line,
            end_line: edit.end_line,
        })?;
    if start_line == 0 || end_line < start_line || end_line > lines.len() {
        return Err(WorkspaceFsError::InvalidLineRange {
            path: path.to_path_buf(),
            edit_number,
            start_line: edit.start_line,
            end_line: edit.end_line,
        });
    }
    let first = lines.get(start_line.saturating_sub(1)).ok_or_else(|| {
        WorkspaceFsError::InvalidLineRange {
            path: path.to_path_buf(),
            edit_number,
            start_line: edit.start_line,
            end_line: edit.end_line,
        }
    })?;
    let last = lines.get(end_line.saturating_sub(1)).ok_or_else(|| {
        WorkspaceFsError::InvalidLineRange {
            path: path.to_path_buf(),
            edit_number,
            start_line: edit.start_line,
            end_line: edit.end_line,
        }
    })?;
    let actual = contents
        .get(first.content_start..last.content_end)
        .ok_or_else(|| WorkspaceFsError::InvalidTextBoundary {
            path: path.to_path_buf(),
            edit_number,
        })?;
    if actual != edit.old_text {
        return Err(WorkspaceFsError::OldTextMismatch {
            path: path.to_path_buf(),
            edit_number,
            expected: edit.old_text.clone(),
            actual: actual.to_owned(),
        });
    }
    Ok(PendingEdit {
        start_line,
        end_line,
        start_byte: first.content_start,
        end_byte: last.content_end,
        new_text: &edit.new_text,
    })
}

fn unique_match<'a>(
    contents: &str,
    lines: &[LineSpan],
    edit: &'a ExactTextEdit,
) -> Option<PendingEdit<'a>> {
    let old_text = edit.old_text.as_str();
    if old_text.is_empty() {
        return None;
    }
    let mut found = None;
    let mut from = 0;
    while let Some(offset) = contents.get(from..).and_then(|rest| rest.find(old_text)) {
        let start_byte = from.saturating_add(offset);
        let end_byte = start_byte.saturating_add(old_text.len());
        let first = lines.partition_point(|line| line.content_start < start_byte);
        let last = lines.partition_point(|line| line.content_end < end_byte);
        let whole_lines = lines
            .get(first)
            .is_some_and(|line| line.content_start == start_byte)
            && lines
                .get(last)
                .is_some_and(|line| line.content_end == end_byte);
        if whole_lines {
            let pending = PendingEdit {
                start_line: first.saturating_add(1),
                end_line: last.saturating_add(1),
                start_byte,
                end_byte,
                new_text: &edit.new_text,
            };
            if found.replace(pending).is_some() {
                return None;
            }
        }
        let step = contents
            .get(start_byte..)
            .and_then(|rest| rest.chars().next())
            .map_or(1, char::len_utf8);
        from = start_byte.saturating_add(step);
    }
    found
}

fn index_lines(contents: &str) -> Vec<LineSpan> {
    if contents.is_empty() {
        return vec![LineSpan {
            content_start: 0,
            content_end: 0,
        }];
    }
    let bytes = contents.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(LineSpan {
                content_start: start,
                content_end: index.saturating_add(1),
            });
            start = index.saturating_add(1);
        }
    }
    if start < bytes.len() {
        lines.push(LineSpan {
            content_start: start,
            content_end: bytes.len(),
        });
    }
    lines
}

#[cfg(test)]
mod tests;
