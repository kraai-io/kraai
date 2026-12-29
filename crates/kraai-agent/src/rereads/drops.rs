use std::collections::HashMap;
use std::ops::Range;

use kraai_persistence::{DroppedLines, DroppedRead};
use kraai_types::{ContentPart, ConversationItem, MessageId};

use super::{FileIndex, large_enough, lines, replace_lines};

/// An open file whose exact current contents the request shows.
pub(crate) struct OpenText {
    pub(crate) display: String,
    pub(crate) contents: String,
}

pub(crate) fn by_message(drops: &[DroppedRead]) -> HashMap<&MessageId, Vec<&DroppedRead>> {
    let mut by_message: HashMap<_, Vec<_>> = HashMap::new();
    for drop in drops {
        by_message.entry(&drop.message).or_default().push(drop);
    }
    by_message
}

/// Applies each drop, in order, while the stdout is still the one it was made for.
pub(crate) fn apply(mut item: ConversationItem, drops: &[&DroppedRead]) -> ConversationItem {
    if drops.is_empty() {
        return item;
    }
    let Some(text) = result_text(&mut item) else {
        return item;
    };
    for drop in drops {
        let Some(range) = stdout_range(text) else {
            break;
        };
        let stdout = text.get(range.clone()).unwrap_or_default();
        if kraai_workspace_fs::content_digest(stdout) != drop.stdout_digest {
            continue;
        }
        let replaced = replace_lines(
            stdout,
            drop.lines
                .iter()
                .map(|lines| (lines.start, lines.len, lines.pointer.as_str())),
        );
        text.replace_range(range, &replaced);
    }
    item
}

pub(crate) fn eligible_stdout(item: &ConversationItem) -> Option<&str> {
    let ConversationItem::ScriptResult { output, .. } = item else {
        return None;
    };
    let text = output.0.iter().find_map(|part| match part {
        ContentPart::Text { text } => Some(text),
        ContentPart::Image { .. } => None,
    })?;
    let stdout = text.get(stdout_range(text)?)?;
    super::could_contain_reread(stdout).then_some(stdout)
}

pub(crate) fn drop_open_reads(
    message: &MessageId,
    stdout: &str,
    open: &[(&OpenText, FileIndex<'_>)],
) -> Option<DroppedRead> {
    let output = lines(stdout);
    let terminated = stdout.ends_with('\n');
    let mut dropped: Vec<DroppedLines> = Vec::new();
    for (file, index) in open {
        if !index.may_abridge(&output) {
            continue;
        }
        for run in index.runs(&output) {
            let overlaps = dropped.iter().any(|other| {
                other.start < run.output + run.len && run.output < other.start + other.len
            });
            if !overlaps && large_enough(&output, terminated, run.output, run.len) {
                dropped.push(DroppedLines {
                    start: run.output,
                    len: run.len,
                    pointer: format!(
                        "[{} lines {}-{} left out because the file was open]",
                        file.display,
                        run.file + 1,
                        run.file + run.len
                    ),
                });
            }
        }
    }
    if dropped.is_empty() {
        return None;
    }
    dropped.sort_by_key(|lines| lines.start);
    Some(DroppedRead {
        message: message.clone(),
        stdout_digest: kraai_workspace_fs::content_digest(stdout),
        lines: dropped,
    })
}

pub(crate) fn index(open: &[OpenText]) -> Vec<(&OpenText, FileIndex<'_>)> {
    open.iter()
        .map(|file| (file, FileIndex::new(&file.contents)))
        .collect()
}

fn result_text(item: &mut ConversationItem) -> Option<&mut String> {
    let ConversationItem::ScriptResult { output, .. } = item else {
        return None;
    };
    output.0.iter_mut().find_map(|part| match part {
        ContentPart::Text { text } => Some(text),
        ContentPart::Image { .. } => None,
    })
}

fn stdout_range(text: &str) -> Option<Range<usize>> {
    let parsed = kraai_script_protocol::parse_tool_call_result(text)?;
    let stdout = parsed
        .sections
        .into_iter()
        .find(|section| section.name == "stdout")?;
    let start = stdout
        .text
        .as_ptr()
        .addr()
        .checked_sub(text.as_ptr().addr())?;
    Some(start..start + stdout.text.len())
}

#[cfg(test)]
mod tests;
