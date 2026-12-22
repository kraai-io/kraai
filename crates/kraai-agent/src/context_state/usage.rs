use kraai_persistence::{ContextEntry, ContextEntryState, ContextSource};
use kraai_types::MessageId;

/// Says how full the context is after `latest`. Each request adds its own, so it starts out
/// superseded, and a cleanup that runs for another reason removes it. `None` when compaction is
/// already due.
pub(crate) fn usage_entry(
    used: usize,
    compaction_point: usize,
    latest: Option<MessageId>,
    sequence: u64,
) -> Option<ContextEntry> {
    let left = compaction_point
        .checked_sub(used)
        .filter(|left| *left > 0)?;
    Some(ContextEntry {
        id: None,
        anchor: latest,
        source: ContextSource::Usage,
        state: ContextEntryState::Superseded,
        text: format!(
            "Context: {used} tokens used, {left} left before earlier messages are summarized."
        ),
        changes: 0,
        changed_at: sequence,
        added: false,
    })
}
