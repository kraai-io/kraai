use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use kraai_io::fs::{ScopedReadError, read_regular_text_file, read_scoped_text_file};
use kraai_persistence::{ContextEntry, ContextEntryState, ContextSource, OpenedFile};
use kraai_types::{ContextStateMutation, OpenFileScope};

use crate::rereads::drops::OpenText;

mod notices;
pub(crate) mod render;
mod usage;
pub(crate) use notices::{SectionChange, notifications};
pub(crate) use render::render_entries;
pub(crate) use usage::usage_entry;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstructionSection {
    pub(crate) key: &'static str,
    pub(crate) label: String,
    pub(crate) text: String,
}

pub(crate) struct FileRead {
    opened: OpenedFile,
    shown: String,
    result: Result<FileText, String>,
    digest: Option<String>,
}

enum FileText {
    Contents(String),
    Rendered(String),
}

impl FileText {
    fn matches(&self, path: &str, previous: &str) -> bool {
        match self {
            Self::Contents(contents) => matches_snapshot(previous, path, contents),
            Self::Rendered(text) => text == previous,
        }
    }
}

pub(crate) fn read_open_files(opened: Vec<OpenedFile>, workspace: &Path) -> Vec<FileRead> {
    opened
        .into_iter()
        .map(|opened| {
            let shown = display_path(&opened.path, workspace);
            let mut digest = None;
            let result = match read_open_file(&opened) {
                Ok(contents) => {
                    digest = Some(kraai_workspace_fs::content_digest(&contents));
                    Ok(FileText::Contents(contents))
                }
                Err(OpenReadFailure::Remove(reason)) => Err(reason),
                Err(OpenReadFailure::Unavailable(error)) => Ok(FileText::Rendered(format!(
                    "Opened file: {shown}\n[temporarily unavailable: {error}]"
                ))),
            };
            FileRead {
                opened,
                shown,
                result,
                digest,
            }
        })
        .collect()
}

pub(crate) struct EntryUpdate {
    pub(crate) entries: Vec<ContextEntry>,
    pub(crate) shown: Vec<OpenText>,
    pub(crate) mutations: Vec<ContextStateMutation>,
    pub(crate) file_notifications: Vec<String>,
    pub(crate) sections: Vec<SectionChange>,
}

/// Appends a new snapshot for every changed file or instruction section and leaves the earlier
/// one in place as superseded, so the request only grows at its end. A file the model changed
/// only through its own edits since its last snapshot gets an entry that is not shown.
pub(crate) fn update_entries(
    previous: Vec<ContextEntry>,
    files: Vec<FileRead>,
    instructions: Vec<InstructionSection>,
    history: &[crate::turn_history::HistoryMessage],
    compacted: bool,
    sequence: u64,
    workspace: &Path,
) -> EntryUpdate {
    let ranks: HashMap<_, _> = history
        .iter()
        .enumerate()
        .map(|(index, message)| (&message.id, index.saturating_add(1)))
        .collect();
    let latest = history.last().map(|message| message.id.clone());
    let mut entries: Vec<_> = previous
        .into_iter()
        .filter_map(|mut entry| {
            let retained = entry
                .anchor
                .as_ref()
                .is_none_or(|anchor| ranks.contains_key(anchor));
            if retained {
                return Some(entry);
            }
            if !entry.state.is_current() {
                return None;
            }
            entry.state = ContextEntryState::Current;
            entry.anchor = if compacted { None } else { latest.clone() };
            entry.added = false;
            Some(entry)
        })
        .collect();
    let mut update = EntryUpdate {
        entries: Vec::new(),
        shown: Vec::new(),
        mutations: Vec::new(),
        file_notifications: Vec::new(),
        sections: Vec::new(),
    };
    let new_entry = |source, text, changes, state| ContextEntry {
        id: None,
        anchor: latest.clone(),
        source,
        state,
        text,
        changes,
        changed_at: sequence,
        added: false,
    };
    let withdrawal = |source: &ContextSource| {
        withdrawn(source, workspace)
            .map(|text| new_entry(source.clone(), text, 0, ContextEntryState::Withdrawal))
    };
    let current = |entries: &[ContextEntry], source: &ContextSource| {
        entries
            .iter()
            .position(|entry| entry.state.is_current() && entry.source.same_subject(source))
    };
    let mut appended = Vec::new();
    let mut dropped = Vec::new();
    let mut retire = |index: usize, entry: &mut ContextEntry| {
        if entry.state == ContextEntryState::Edited {
            dropped.push(index);
        } else {
            entry.state = ContextEntryState::Superseded;
        }
    };
    let open_paths: Vec<_> = files.iter().map(|file| file.opened.path.clone()).collect();
    for read in files {
        let source = ContextSource::File {
            path: read.opened.path.clone(),
            opened_event: read.opened.opened_event.clone(),
        };
        let existing = current(&entries, &source);
        match read.result {
            Ok(text) => {
                let known = read.digest.is_some() && read.digest == read.opened.known;
                let (changes, state) =
                    match existing.and_then(|index| Some((index, entries.get_mut(index)?))) {
                        Some((_, entry))
                            if (known || entry.state == ContextEntryState::Current)
                                && text.matches(&read.shown, &entry.text) =>
                        {
                            (None, entry.state)
                        }
                        Some((index, entry)) => {
                            retire(index, entry);
                            let state = if known {
                                ContextEntryState::Edited
                            } else {
                                ContextEntryState::Current
                            };
                            (Some(entry.changes.saturating_add(1)), state)
                        }
                        None => (Some(0), ContextEntryState::Current),
                    };
                if !known && (read.digest.is_some() || read.opened.known.is_some()) {
                    update.mutations.push(ContextStateMutation::ShowFile {
                        path: read.opened.path.clone(),
                        digest: read.digest,
                    });
                }
                match text {
                    FileText::Contents(contents) => {
                        if let Some(changes) = changes {
                            let text = render_file(&read.shown, &contents);
                            appended.push(new_entry(source, text, changes, state));
                        }
                        if state == ContextEntryState::Current {
                            update.shown.push(OpenText {
                                display: read.shown,
                                contents,
                            });
                        }
                    }
                    FileText::Rendered(text) => {
                        if let Some(changes) = changes {
                            appended.push(new_entry(source, text, changes, state));
                        }
                    }
                }
            }
            Err(reason) => {
                update.file_notifications.push(format!(
                    "{} was automatically closed because {reason}.",
                    read.shown
                ));
                let closed = format!("{} was automatically closed because {reason}", read.shown);
                match existing.and_then(|index| Some((index, entries.get_mut(index)?))) {
                    Some((index, entry)) => {
                        retire(index, entry);
                        appended.push(new_entry(
                            source,
                            format!("{closed}; {FILE_WITHDRAWN}"),
                            0,
                            ContextEntryState::Withdrawal,
                        ));
                    }
                    None => appended.push(new_entry(
                        source,
                        format!("{closed}."),
                        0,
                        ContextEntryState::Notice,
                    )),
                }
                update.mutations.push(ContextStateMutation::CloseFile {
                    path: read.opened.path,
                    reason: Some(reason),
                });
            }
        }
    }
    for (index, entry) in entries.iter_mut().enumerate() {
        if let ContextSource::File { path, .. } = &entry.source
            && entry.state.is_current()
            && !open_paths.contains(path)
        {
            retire(index, entry);
            appended.extend(withdrawal(&entry.source));
        }
    }
    let mut position = 0;
    entries.retain(|_| {
        position += 1;
        !dropped.contains(&(position - 1))
    });
    let first_request = !history.iter().any(|message| {
        matches!(
            message.content,
            kraai_types::ConversationItem::Assistant { .. }
        )
    });
    for entry in &mut entries {
        if let ContextSource::Instruction { key, label } = &entry.source
            && entry.state == ContextEntryState::Current
            && !instructions.iter().any(|section| section.key == key)
        {
            entry.state = ContextEntryState::Superseded;
            update
                .sections
                .push(SectionChange::removed(key.clone(), label.clone()));
            appended.extend(withdrawal(&entry.source));
        }
    }
    for section in instructions {
        let source = ContextSource::Instruction {
            key: section.key.into(),
            label: section.label.clone(),
        };
        let (changes, added) =
            match current(&entries, &source).and_then(|index| entries.get_mut(index)) {
                Some(entry) if entry.text == section.text => continue,
                Some(entry) => {
                    entry.state = ContextEntryState::Superseded;
                    update
                        .sections
                        .push(SectionChange::changed(section.key, &section.label));
                    (entry.changes.saturating_add(1), false)
                }
                None => {
                    if !first_request {
                        update
                            .sections
                            .push(SectionChange::added(section.key, &section.label));
                    }
                    (0, !first_request)
                }
            };
        appended.push(ContextEntry {
            added,
            ..new_entry(source, section.text, changes, ContextEntryState::Current)
        });
    }
    let mut newest = HashMap::new();
    for (index, entry) in entries.iter().chain(&appended).enumerate() {
        if entry.state != ContextEntryState::Notice {
            newest.insert(Subject::from(&entry.source), index);
        }
    }
    // Undoing the message a withdrawal was shown after can leave the snapshot it withdrew as
    // the newest thing shown of a file or section that is gone.
    let orphaned: Vec<_> = entries
        .iter()
        .enumerate()
        .filter(|(index, entry)| {
            entry.state == ContextEntryState::Superseded
                && newest.get(&Subject::from(&entry.source)) == Some(index)
        })
        .filter_map(|(_, entry)| withdrawal(&entry.source))
        .collect();
    entries.extend(appended);
    entries.extend(orphaned);
    entries.sort_by_key(|entry| {
        entry
            .anchor
            .as_ref()
            .and_then(|anchor| ranks.get(anchor))
            .copied()
            .unwrap_or(0)
    });
    update.entries = entries;
    update
}

const FILE_WITHDRAWN: &str = "earlier snapshots of it are outdated.";

fn withdrawn(source: &ContextSource, workspace: &Path) -> Option<String> {
    match source {
        ContextSource::File { path, .. } => Some(format!(
            "{} was closed; {FILE_WITHDRAWN}",
            display_path(path, workspace)
        )),
        ContextSource::Instruction { label, .. } => Some(format!(
            "{label} was removed; its instructions no longer apply."
        )),
        ContextSource::Usage => None,
    }
}

/// What [`ContextSource::same_subject`] compares.
#[derive(PartialEq, Eq, Hash)]
pub(crate) enum Subject<'a> {
    File(&'a Path),
    Instruction(&'a str),
    Usage,
}

impl<'a> From<&'a ContextSource> for Subject<'a> {
    fn from(source: &'a ContextSource) -> Self {
        match source {
            ContextSource::File { path, .. } => Self::File(path),
            ContextSource::Instruction { key, .. } => Self::Instruction(key),
            ContextSource::Usage => Self::Usage,
        }
    }
}

fn display_path(path: &Path, workspace: &Path) -> String {
    let path = without_verbatim_prefix(path);
    match path.strip_prefix(without_verbatim_prefix(workspace)) {
        Ok(relative) => relative.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

fn without_verbatim_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

fn file_footer(contents: &str) -> &'static str {
    if !contents.is_empty() && !contents.ends_with('\n') {
        "\n```\nNo newline at end of file."
    } else {
        "```"
    }
}

fn matches_snapshot(previous: &str, path: &str, contents: &str) -> bool {
    let Some(mut rest) = previous
        .strip_prefix("Opened file: ")
        .and_then(|text| text.strip_prefix(path))
        .and_then(|text| text.strip_prefix("\n```text\n"))
    else {
        return false;
    };
    for (index, line) in contents.split_inclusive('\n').enumerate() {
        let Some((number, body)) = rest.split_once('|') else {
            return false;
        };
        if number.starts_with(['0', '+']) || number.parse::<usize>() != Ok(index + 1) {
            return false;
        }
        let Some(next) = body.strip_prefix(line) else {
            return false;
        };
        rest = next;
    }
    rest == file_footer(contents)
}

fn render_file(path: &str, contents: &str) -> String {
    let mut text = format!("Opened file: {path}\n```text\n");
    append_text_with_line_numbers(&mut text, contents);
    text.push_str(file_footer(contents));
    text
}

enum OpenReadFailure {
    Remove(String),
    Unavailable(String),
}

fn read_open_file(opened: &OpenedFile) -> Result<String, OpenReadFailure> {
    match &opened.scope {
        OpenFileScope::Workspace { root } => {
            read_scoped_text_file(root, &opened.path).map_err(|error| match error {
                ScopedReadError::NotFound(_) => {
                    OpenReadFailure::Remove(String::from("it no longer exists"))
                }
                ScopedReadError::OutsideRoot(_) => OpenReadFailure::Remove(String::from(
                    "it no longer resolves within its authorized workspace",
                )),
                ScopedReadError::NotFile(_) => {
                    OpenReadFailure::Remove(String::from("it is no longer a regular file"))
                }
                ScopedReadError::OpenRoot { source, .. }
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    OpenReadFailure::Remove(String::from(
                        "its authorized workspace no longer exists",
                    ))
                }
                other @ (ScopedReadError::OpenRoot { .. }
                | ScopedReadError::Open { .. }
                | ScopedReadError::Inspect { .. }
                | ScopedReadError::ReadText { .. }
                | ScopedReadError::UnsupportedPlatform(_)) => {
                    OpenReadFailure::Unavailable(other.to_string())
                }
            })
        }
        OpenFileScope::Host => read_regular_text_file(&opened.path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                OpenReadFailure::Remove(String::from("it no longer exists"))
            } else {
                OpenReadFailure::Unavailable(error.to_string())
            }
        }),
    }
}

fn append_text_with_line_numbers(formatted: &mut String, contents: &str) {
    formatted.reserve(contents.len());
    for (index, line) in contents.split_inclusive('\n').enumerate() {
        let _ = write!(formatted, "{}|{line}", index.saturating_add(1));
    }
}

#[cfg(test)]
mod tests;
