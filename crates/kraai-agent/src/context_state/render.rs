use kraai_persistence::{ContextEntry, ContextEntryState, ContextSource};

pub(crate) const FILE_REPLACED: &str = "Earlier snapshots of this file are outdated.";

/// `entries` must be in request order. A notice depends only on the entries before it, so
/// dropping later entries never changes how earlier ones render. `None` marks a withdrawal
/// with nothing left to withdraw.
pub(crate) fn render_entries(entries: &[ContextEntry]) -> Vec<Option<String>> {
    let mut shown: Vec<&ContextSource> = Vec::new();
    entries
        .iter()
        .map(|entry| {
            let replaces = shown.iter().any(|seen| seen.same_subject(&entry.source));
            match entry.state {
                ContextEntryState::Withdrawal => return replaces.then(|| entry.text.clone()),
                ContextEntryState::Notice => return Some(entry.text.clone()),
                ContextEntryState::Edited => return None,
                ContextEntryState::Current | ContextEntryState::Superseded => {
                    shown.push(&entry.source);
                }
            }
            Some(match &entry.source {
                ContextSource::File { .. } if replaces => {
                    format!("{}\n{FILE_REPLACED}", entry.text)
                }
                ContextSource::Instruction { label, .. } if replaces => format!(
                    "{label} changed; this version replaces the earlier one.\n\n{}",
                    entry.text
                ),
                ContextSource::Instruction { label, .. }
                    if entry.added && entry.anchor.is_some() =>
                {
                    format!("{label} was added.\n\n{}", entry.text)
                }
                ContextSource::File { .. }
                | ContextSource::Instruction { .. }
                | ContextSource::Usage => entry.text.clone(),
            })
        })
        .collect()
}
