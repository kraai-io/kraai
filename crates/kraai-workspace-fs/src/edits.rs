use std::collections::BTreeMap;
use std::path::Path;

use aho_corasick::{AhoCorasick, AhoCorasickKind};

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
    let offsets = requested_offsets(contents, edits);
    let mut pending = Vec::with_capacity(edits.len());
    for (index, edit) in edits.iter().enumerate() {
        let validated = at_given_lines(path, contents, &offsets, index, edit)
            .or_else(|error| unique_match(contents, edit).ok_or(error))?;
        pending.push(validated);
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
struct PendingEdit<'a> {
    start_line: usize,
    end_line: usize,
    start_byte: usize,
    end_byte: usize,
    new_text: &'a str,
}

fn requested_offsets(contents: &str, edits: &[ExactTextEdit]) -> BTreeMap<usize, usize> {
    let mut offsets = BTreeMap::new();
    for edit in edits {
        offsets.insert(edit.start_line.saturating_sub(1) as usize, 0);
        offsets.insert(edit.end_line as usize, 0);
    }
    let mut boundaries = std::iter::once(0)
        .chain(contents.match_indices('\n').map(|(index, _)| index + 1))
        .chain((!contents.ends_with('\n')).then_some(contents.len()))
        .enumerate();
    offsets.retain(|line, byte| {
        let Some((_, end)) = boundaries.find(|(index, _)| index == line) else {
            return false;
        };
        *byte = end;
        true
    });
    offsets
}

fn at_given_lines<'a>(
    path: &Path,
    contents: &str,
    offsets: &BTreeMap<usize, usize>,
    index: usize,
    edit: &'a ExactTextEdit,
) -> Result<PendingEdit<'a>, WorkspaceFsError> {
    let edit_number = index.saturating_add(1);
    let invalid = || WorkspaceFsError::InvalidLineRange {
        path: path.to_path_buf(),
        edit_number,
        start_line: edit.start_line,
        end_line: edit.end_line,
    };
    let start_line = usize::try_from(edit.start_line).map_err(|_error| invalid())?;
    let end_line = usize::try_from(edit.end_line).map_err(|_error| invalid())?;
    if start_line == 0 || end_line < start_line {
        return Err(invalid());
    }
    let &start_byte = offsets.get(&(start_line - 1)).ok_or_else(invalid)?;
    let &end_byte = offsets.get(&end_line).ok_or_else(invalid)?;
    let actual = contents.get(start_byte..end_byte).ok_or_else(|| {
        WorkspaceFsError::InvalidTextBoundary {
            path: path.to_path_buf(),
            edit_number,
        }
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
        start_byte,
        end_byte,
        new_text: &edit.new_text,
    })
}

fn unique_match<'a>(contents: &str, edit: &'a ExactTextEdit) -> Option<PendingEdit<'a>> {
    let old_text = edit.old_text.as_str();
    if old_text.is_empty() {
        return None;
    }
    let searcher = AhoCorasick::builder()
        .kind(Some(AhoCorasickKind::NoncontiguousNFA))
        .build([old_text])
        .ok()?;
    let mut matches = searcher.find_overlapping_iter(contents).filter(|found| {
        (found.start() == 0 || contents.as_bytes().get(found.start() - 1) == Some(&b'\n'))
            && (found.end() == contents.len() || old_text.ends_with('\n'))
    });
    let found = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let preceding = contents.get(..found.start())?.matches('\n').count();
    Some(PendingEdit {
        start_line: preceding + 1,
        end_line: preceding + old_text.split_inclusive('\n').count(),
        start_byte: found.start(),
        end_byte: found.end(),
        new_text: &edit.new_text,
    })
}

#[cfg(test)]
mod tests;
