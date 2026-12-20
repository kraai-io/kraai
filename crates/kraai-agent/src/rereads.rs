use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use kraai_persistence::OpenedFile;
use kraai_types::{ContentPart, ConversationItem, MessageId, OpenFileScope};

pub(crate) mod drops;

const MIN_ABRIDGED_LINES: usize = 4;
const MIN_ABRIDGED_BYTES: usize = 400;
const MAX_CANDIDATE_TOKENS: usize = 128;
const MAX_CANDIDATE_FILES: usize = 16;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ANCHORS: usize = 32;

pub(crate) struct ReadFile {
    pub(crate) path: PathBuf,
    display: String,
    text: String,
}

impl ReadFile {
    #[cfg(test)]
    pub(crate) fn new(display: &str, text: &str) -> Self {
        Self {
            path: PathBuf::from(display),
            display: display.to_owned(),
            text: text.to_owned(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Abridged {
    pub(crate) stdout: String,
    pub(crate) references: Vec<usize>,
    pub(crate) files: Vec<usize>,
}

pub(crate) fn read_candidate_files(
    script: &str,
    workspace: &Path,
    opened: &[OpenedFile],
) -> Vec<ReadFile> {
    let mut tokens = HashSet::new();
    let mut paths = Vec::new();
    let mut files = Vec::new();
    for token in script
        .split(|c: char| c.is_whitespace() || "|;(){}[]".contains(c))
        .map(|token| token.trim_matches(['"', '\'', '`']))
        .filter(|token| !token.is_empty() && !token.starts_with(['-', '$']))
        .filter(|token| tokens.insert(*token))
        .take(MAX_CANDIDATE_TOKENS)
    {
        let path = normalize(&workspace.join(token));
        if paths.contains(&path) {
            continue;
        }
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let text = read_workspace_file(workspace, &path).or_else(|| {
            opened
                .iter()
                .find(|open| open.path == canonical)
                .and_then(read_open_file)
        });
        if let Some(text) = text {
            let display = path.strip_prefix(workspace).unwrap_or(&path);
            files.push(ReadFile {
                display: display.display().to_string(),
                path: canonical,
                text,
            });
            if files.len() == MAX_CANDIDATE_FILES {
                break;
            }
        }
        paths.push(path);
    }
    files
}

fn normalize(path: &Path) -> PathBuf {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

fn read_workspace_file(workspace: &Path, path: &Path) -> Option<String> {
    read_capped(kraai_io::fs::open_scoped_file(workspace, path).ok()?)
}

fn read_open_file(open: &OpenedFile) -> Option<String> {
    match &open.scope {
        OpenFileScope::Workspace { root } => read_workspace_file(root, &open.path),
        OpenFileScope::Host => read_capped(
            kraai_io::fs::open_regular_file(&open.path, kraai_io::fs::FinalSymlinkPolicy::Follow)
                .ok()?,
        ),
    }
}

fn read_capped(file: std::fs::File) -> Option<String> {
    if file.metadata().ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (u64::try_from(text.len()).ok()? <= MAX_FILE_BYTES).then_some(text)
}

pub(crate) fn shown_files(stdout: &str, files: &[ReadFile]) -> Vec<usize> {
    let output = lines(stdout);
    let terminated = stdout.ends_with('\n');
    files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            FileIndex::new(&file.text)
                .runs(&output)
                .iter()
                .any(|run| large_enough(&output, terminated, run.output, run.len))
        })
        .map(|(index, _)| index)
        .collect()
}

pub(crate) fn abridge(stdout: &str, files: &[ReadFile], earlier: &[&str]) -> Option<Abridged> {
    let output = lines(stdout);
    let terminated = stdout.ends_with('\n');
    let earlier: Vec<_> = earlier.iter().map(|text| lines(text)).collect();
    let mut elisions: Vec<Elision> = Vec::new();
    let mut runs = Vec::new();
    for (file_index, file) in files.iter().enumerate() {
        let index = FileIndex::new(&file.text);
        let reads: Vec<_> = index
            .runs(&output)
            .into_iter()
            .filter(|run| large_enough(&output, terminated, run.output, run.len))
            .collect();
        if reads.is_empty() {
            continue;
        }
        let covers: Vec<_> = earlier
            .iter()
            .enumerate()
            .flat_map(|(result, text)| {
                index.runs(text).into_iter().map(move |run| Cover {
                    start: run.file,
                    end: run.file + run.len,
                    result,
                })
            })
            .collect();
        runs.extend(reads.iter().map(|read| (read.output, read.len, file_index)));
        for read in reads {
            for (start, end, result) in covered_segments(read, &covers) {
                let elision = Elision {
                    output: read.output + (start - read.file),
                    len: end - start,
                    pointer: pointer(&file.display, start, end, earlier.len() - result),
                    result,
                    file: Some(file_index),
                };
                let keep = large_enough(&output, terminated, elision.output, elision.len)
                    && !elisions
                        .iter()
                        .any(|other| other.overlaps(elision.output, elision.len));
                if keep {
                    elisions.push(elision);
                }
            }
        }
    }
    if elisions.is_empty() {
        return None;
    }
    for elision in &mut elisions {
        if runs
            .iter()
            .any(|&(start, len, file)| Some(file) != elision.file && elision.overlaps(start, len))
        {
            elision.file = None;
        }
    }
    elisions.sort_by_key(|elision| elision.output);
    let text = replace_lines(
        stdout,
        elisions
            .iter()
            .map(|elision| (elision.output, elision.len, elision.pointer.as_str())),
    );
    let mut references: Vec<_> = elisions.iter().map(|elision| elision.result).collect();
    references.sort_unstable();
    references.dedup();
    let mut reread: Vec<_> = elisions.iter().filter_map(|elision| elision.file).collect();
    reread.sort_unstable();
    reread.dedup();
    Some(Abridged {
        stdout: text,
        references,
        files: reread,
    })
}

pub(crate) fn model_item(
    item: &ConversationItem,
    retained: &HashSet<&MessageId>,
) -> ConversationItem {
    if let ConversationItem::ScriptResult {
        call_id,
        output,
        outcome,
        abridged: Some(abridged),
    } = item
        && abridged.references.iter().all(|id| retained.contains(id))
    {
        let mut output = output.clone();
        if let Some(ContentPart::Text { text }) = output
            .0
            .iter_mut()
            .find(|part| matches!(part, ContentPart::Text { .. }))
        {
            text.clone_from(&abridged.text);
        }
        return ConversationItem::ScriptResult {
            call_id: call_id.clone(),
            output,
            outcome: *outcome,
            abridged: None,
        };
    }
    item.clone()
}

pub(crate) fn reminded(item: &ConversationItem, retained: &HashSet<&MessageId>) -> bool {
    matches!(
        item,
        ConversationItem::ScriptResult {
            abridged: Some(abridged),
            ..
        } if abridged.reminder && abridged.references.iter().all(|id| retained.contains(id))
    )
}

pub(crate) fn already_open(files: &[&ReadFile]) -> String {
    let names: Vec<_> = files.iter().map(|file| file.display.as_str()).collect();
    let (is, its, it) = if names.len() == 1 {
        ("is", "its", "it")
    } else {
        ("are", "their", "them")
    };
    format!(
        "{} {is} open, so {its} current contents are already in your context. No need to read {it}.",
        names.join(", ")
    )
}

pub(crate) fn reminder(files: &[&ReadFile]) -> String {
    let names: Vec<_> = files.iter().map(|file| file.display.as_str()).collect();
    format!(
        "You read {} before. Open files you reread with `kraai-open-files` so they stay current without rereading.",
        names.join(", ")
    )
}

fn pointer(display: &str, start: usize, end: usize, ago: usize) -> String {
    let results = if ago == 1 {
        "tool result"
    } else {
        "tool results"
    };
    format!(
        "[{display} lines {}-{end} unchanged since you read them {ago} {results} ago]",
        start + 1
    )
}

struct Elision {
    output: usize,
    len: usize,
    pointer: String,
    result: usize,
    file: Option<usize>,
}

impl Elision {
    fn overlaps(&self, output: usize, len: usize) -> bool {
        self.output < output + len && output < self.output + self.len
    }
}

struct Cover {
    start: usize,
    end: usize,
    result: usize,
}

fn covered_segments(read: Run, covers: &[Cover]) -> Vec<(usize, usize, usize)> {
    let end = read.file + read.len;
    let mut segments = Vec::new();
    let mut at = read.file;
    while at < end {
        let best = covers
            .iter()
            .filter(|cover| cover.start <= at && at < cover.end)
            .max_by_key(|cover| (cover.end.min(end), cover.result));
        if let Some(cover) = best {
            let stop = cover.end.min(end);
            segments.push((at, stop, cover.result));
            at = stop;
        } else {
            at = covers
                .iter()
                .map(|cover| cover.start)
                .filter(|start| *start > at)
                .min()
                .unwrap_or(end)
                .min(end);
        }
    }
    segments
}

fn large_enough(output: &[&str], terminated: bool, start: usize, len: usize) -> bool {
    let unterminated = usize::from(!terminated && start + len == output.len());
    len >= MIN_ABRIDGED_LINES
        && output
            .get(start..start + len)
            .unwrap_or_default()
            .iter()
            .map(|line| line.len() + 1)
            .sum::<usize>()
            .saturating_sub(unterminated)
            >= MIN_ABRIDGED_BYTES
}

/// `replacements` must be in order and must not overlap.
fn replace_lines<'a>(
    stdout: &str,
    replacements: impl IntoIterator<Item = (usize, usize, &'a str)>,
) -> String {
    let output = lines(stdout);
    let mut text = String::with_capacity(stdout.len());
    let mut next = 0;
    for (start, len, pointer) in replacements {
        for line in output.get(next..start).unwrap_or_default() {
            text.push_str(line);
            text.push('\n');
        }
        text.push_str(pointer);
        text.push('\n');
        next = start + len;
    }
    for line in output.get(next..).unwrap_or_default() {
        text.push_str(line);
        text.push('\n');
    }
    if !stdout.ends_with('\n') {
        text.pop();
    }
    text
}

fn lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<_> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

fn trim_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn numbered(line: &str) -> Option<(usize, &str)> {
    let rest = line.trim_start_matches(' ');
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .filter(|digits| *digits > 0)?;
    let number = rest.get(..digits)?.parse().ok()?;
    let text = rest.get(digits..)?.strip_prefix(['|', ':', '\t', '-'])?;
    Some((number, text))
}

#[derive(Debug, Clone, Copy)]
struct Run {
    output: usize,
    file: usize,
    len: usize,
}

pub(crate) struct FileIndex<'a> {
    lines: Vec<&'a str>,
    positions: HashMap<&'a str, Vec<usize>>,
}

impl<'a> FileIndex<'a> {
    fn new(text: &'a str) -> Self {
        let lines: Vec<_> = lines(text).into_iter().map(trim_cr).collect();
        let mut positions: HashMap<_, Vec<_>> = HashMap::new();
        for (index, line) in lines.iter().enumerate() {
            positions.entry(*line).or_default().push(index);
        }
        Self { lines, positions }
    }

    fn matches(&self, output: &str, at: usize) -> bool {
        let Some(expected) = self.lines.get(at) else {
            return false;
        };
        let output = trim_cr(output);
        output == *expected
            || numbered(output).is_some_and(|(number, text)| number == at + 1 && text == *expected)
    }

    fn extend(&self, output: &[&str], start: usize, file: usize) -> usize {
        output
            .get(start..)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .take_while(|(offset, line)| self.matches(line, file + offset))
            .count()
    }

    fn runs(&self, output: &[&str]) -> Vec<Run> {
        let mut runs = Vec::new();
        let mut start = 0;
        while let Some(line) = output.get(start) {
            let line = trim_cr(line);
            let anchors = numbered(line)
                .and_then(|(number, _)| number.checked_sub(1))
                .into_iter()
                .chain(
                    self.positions
                        .get(line)
                        .into_iter()
                        .flatten()
                        .copied()
                        .take(MAX_ANCHORS),
                );
            let best = anchors
                .map(|file| (file, self.extend(output, start, file)))
                .filter(|(_, len)| *len > 0)
                .max_by_key(|(_, len)| *len);
            if let Some((file, len)) = best {
                runs.push(Run {
                    output: start,
                    file,
                    len,
                });
                start += len;
            } else {
                start += 1;
            }
        }
        runs
    }
}

#[cfg(test)]
mod tests;
