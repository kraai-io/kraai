use std::collections::{HashMap, HashSet};

use kraai_persistence::{ContextEntry, ContextEntryState, ContextSource};
use kraai_types::{ITEM_OVERHEAD_TOKENS, MessageId, estimate_text_tokens};

use crate::context_state::Subject;
use crate::context_state::render::FILE_REPLACED;

mod cost;
mod layout;

pub(crate) use cost::{Economics, PriceFn};
pub(crate) use layout::{
    item_hash, prefix_digests, request_digest, request_hashes, request_layout, reusable_items,
};

/// The append-only request, before any cleanup.
pub(crate) struct Candidate<'a> {
    pub(crate) tokens: &'a [usize],
    pub(crate) slots: &'a [Option<usize>],
    pub(crate) entries: &'a [ContextEntry],
    /// The tokens each item sheds once its reads of open files are dropped.
    pub(crate) drops: &'a [usize],
    /// Leading items that the previous request for this model already sent.
    pub(crate) reusable: usize,
    /// The last item replaying reasoning of this model that the provider may discard once
    /// anything before it changes.
    pub(crate) opaque_reasoning: Option<usize>,
}

pub(crate) struct Pressure {
    pub(crate) compaction_point: usize,
    /// Projected context use of the append-only request, including reported usage.
    pub(crate) projected: usize,
}

pub(crate) struct CompactionEstimate {
    /// Tokens of the leading items a compacted request keeps.
    pub(crate) kept_tokens: usize,
    pub(crate) result_tokens: usize,
    pub(crate) summary_tokens: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Items before `cut` stay exactly as sent; the rest is rebuilt without outdated entries
    /// or reads of open files.
    pub(crate) cut: usize,
    pub(crate) compact: bool,
}

struct Cleanup {
    cut: usize,
    removed: usize,
    added: usize,
}

impl Cleanup {
    fn applied_to(&self, tokens: usize) -> usize {
        tokens
            .saturating_sub(self.removed)
            .saturating_add(self.added)
    }
}

pub(crate) fn token_prefixes(tokens: impl ExactSizeIterator<Item = usize>) -> Vec<usize> {
    let mut prefixes = Vec::with_capacity(tokens.len().saturating_add(1));
    let mut total = 0_usize;
    prefixes.push(total);
    for count in tokens {
        total = total.saturating_add(count);
        prefixes.push(total);
    }
    prefixes
}

pub(crate) fn plan(
    candidate: &Candidate<'_>,
    economics: &Economics<'_>,
    pressure: Option<&Pressure>,
    compaction: Option<&CompactionEstimate>,
) -> Plan {
    let before = token_prefixes(candidate.tokens.iter().copied());
    let at = |index: usize| before.get(index).copied().unwrap_or(0);
    let total = before.last().copied().unwrap_or(0);
    let reusable = candidate.reusable.min(candidate.tokens.len());
    let reused = at(reusable);
    let positions = entry_positions(candidate.slots, candidate.entries.len());
    let spans = snapshot_spans(candidate.entries, &positions);
    let dropped = candidate
        .drops
        .iter()
        .enumerate()
        .filter(|(_, tokens)| **tokens > 0)
        .map(|(position, _)| position);
    let mut cuts: Vec<_> = candidate
        .entries
        .iter()
        .zip(&positions)
        .filter(|(entry, _)| {
            entry.state == ContextEntryState::Superseded && entry.source != ContextSource::Usage
        })
        .filter_map(|(_, position)| *position)
        .chain(dropped)
        .filter(|position| *position < reusable)
        .filter(|position| {
            candidate
                .opaque_reasoning
                .is_none_or(|reasoning| reasoning < *position)
        })
        .collect();
    cuts.push(reusable);
    cuts.sort_unstable();
    cuts.dedup();
    let options: Vec<_> = cuts
        .into_iter()
        .map(|cut| {
            let (removed, added) = changed_tokens(candidate, &positions, &spans, cut);
            Cleanup {
                cut,
                removed,
                added,
            }
        })
        .collect();
    let cached = |cut: usize| economics.cached_tokens(reused.min(at(cut)));
    let full_cache = economics.cached_tokens(reused);
    let free = options
        .iter()
        .find(|option| cached(option.cut) == full_cache)
        .or(options.last());
    let free_cut = free.map_or(reusable, |option| option.cut);
    let cost = |option: &Cleanup| {
        economics.request_cost(
            option.applied_to(total),
            reused.min(at(option.cut)),
            economics.output_tokens,
        )
    };
    let priced: Option<Vec<_>> = options
        .iter()
        .map(|option| cost(option).map(|cost| (cost, option)))
        .collect();
    let chosen = |cut: usize, compact: bool| Plan { cut, compact };
    let cheapest = |viable: &dyn Fn(&Cleanup) -> bool| {
        priced.as_ref().and_then(|priced| {
            priced
                .iter()
                .filter(|(_, option)| viable(option))
                .min_by(|(left, a), (right, b)| left.cmp(right).then(a.cut.cmp(&b.cut)))
                .map(|(cost, option)| (*cost, option.cut))
        })
    };
    let Some(pressure) =
        pressure.filter(|pressure| projected(pressure, total, free) >= pressure.compaction_point)
    else {
        return match cheapest(&|_| true) {
            Some((_, cut)) => chosen(cut, false),
            None => chosen(free_cut, false),
        };
    };
    let viable =
        |option: &Cleanup| projected(pressure, total, Some(option)) < pressure.compaction_point;
    let compaction_cost = compaction.and_then(|estimate| {
        let operation = economics.request_cost(
            free.map_or(total, |option| option.applied_to(total)),
            reused.min(at(free_cut)),
            estimate.summary_tokens,
        )?;
        let result = economics.request_cost(
            estimate.result_tokens,
            reused.min(estimate.kept_tokens),
            economics.output_tokens,
        )?;
        operation.checked_add(result)
    });
    if let Some((cost, cut)) = cheapest(&viable) {
        return match compaction_cost {
            Some(compaction) if compaction < cost => chosen(free_cut, true),
            _ => chosen(cut, false),
        };
    }
    if priced.is_none()
        && let Some(option) = free
            .filter(|option| viable(option))
            .or_else(|| options.iter().rev().find(|option| viable(option)))
    {
        return chosen(option.cut, false);
    }
    chosen(free_cut, compaction.is_some())
}

fn projected(pressure: &Pressure, total: usize, cleanup: Option<&Cleanup>) -> usize {
    let applied = |tokens: usize| cleanup.map_or(tokens, |cleanup| cleanup.applied_to(tokens));
    applied(total).max(applied(pressure.projected))
}

pub(crate) fn entry_positions(slots: &[Option<usize>], entries: usize) -> Vec<Option<usize>> {
    let mut positions = vec![None; entries];
    for (position, entry) in slots.iter().enumerate() {
        if let Some(slot) = entry.and_then(|entry| positions.get_mut(entry)) {
            *slot = Some(position);
        }
    }
    positions
}

struct SnapshotSpan {
    first: usize,
    last: usize,
}

/// The positions of the first and last snapshots the request shows of each file or section.
fn snapshot_spans<'a>(
    entries: &'a [ContextEntry],
    positions: &[Option<usize>],
) -> HashMap<Subject<'a>, SnapshotSpan> {
    let mut spans = HashMap::new();
    for (entry, position) in entries.iter().zip(positions) {
        if let Some(position) = position.filter(|_| entry.state.is_snapshot()) {
            spans
                .entry(Subject::from(&entry.source))
                .and_modify(|span: &mut SnapshotSpan| {
                    span.first = span.first.min(position);
                    span.last = span.last.max(position);
                })
                .or_insert(SnapshotSpan {
                    first: position,
                    last: position,
                });
        }
    }
    spans
}

fn latest_snapshot_kept(
    spans: &HashMap<Subject<'_>, SnapshotSpan>,
    source: &ContextSource,
    cut: usize,
) -> bool {
    spans
        .get(&Subject::from(source))
        .is_some_and(|span| span.last < cut)
}

/// The tokens a cleanup at `cut` removes and adds. Outdated snapshots and reads of open files at
/// or after `cut` go, and so do withdrawals once nothing before them shows the file or section
/// they withdraw. A file the model edited since its latest snapshot is shown again once that
/// snapshot is gone.
fn changed_tokens(
    candidate: &Candidate<'_>,
    positions: &[Option<usize>],
    spans: &HashMap<Subject<'_>, SnapshotSpan>,
    cut: usize,
) -> (usize, usize) {
    let tokens = |position: usize| candidate.tokens.get(position).copied().unwrap_or(0);
    let without = |subject: &ContextSource| {
        spans
            .get(&Subject::from(subject))
            .is_none_or(|span| span.first >= cut)
    };
    let shown_again = candidate
        .entries
        .iter()
        .filter(|entry| {
            entry.state == ContextEntryState::Edited
                && !latest_snapshot_kept(spans, &entry.source, cut)
        })
        .map(|entry| {
            let text = if without(&entry.source) {
                estimate_text_tokens(&entry.text)
            } else {
                estimate_text_tokens(&format!("{}\n{FILE_REPLACED}", entry.text))
            };
            text.saturating_add(ITEM_OVERHEAD_TOKENS)
        })
        .fold(0, usize::saturating_add);
    let removed = candidate
        .entries
        .iter()
        .zip(positions)
        .filter_map(|(entry, position)| Some((entry, (*position)?)))
        .filter(|(_, position)| *position >= cut)
        .filter(|(entry, _)| match entry.state {
            ContextEntryState::Superseded => true,
            ContextEntryState::Withdrawal => without(&entry.source),
            ContextEntryState::Current | ContextEntryState::Notice | ContextEntryState::Edited => {
                false
            }
        })
        .map(|(_, position)| tokens(position))
        .chain(
            candidate
                .drops
                .get(cut..)
                .unwrap_or_default()
                .iter()
                .copied(),
        )
        .fold(0, usize::saturating_add);
    (removed, shown_again)
}

pub(crate) struct Rebuild<'a> {
    pub(crate) slots: &'a [Option<usize>],
    pub(crate) leading: usize,
    pub(crate) reusable: usize,
    pub(crate) latest: Option<&'a MessageId>,
    pub(crate) sequence: u64,
    pub(crate) instruction_order: &'a [&'a str],
}

/// Keeps every entry before `cut` as it is. After it, outdated snapshots and withdrawals with
/// nothing left to withdraw go, and current instruction sections, then current files, move to
/// the end. When nothing but the system prompt is kept, current instruction sections return to
/// their place before the conversation instead. A file the model edited since its last snapshot
/// is shown at the end when the cut removes its latest snapshot.
pub(crate) fn rebuild(
    entries: Vec<ContextEntry>,
    cut: usize,
    rebuild: &Rebuild<'_>,
) -> Vec<ContextEntry> {
    let positions = entry_positions(rebuild.slots, entries.len());
    let spans = snapshot_spans(&entries, &positions);
    let hidden: Vec<_> = entries
        .iter()
        .map(|entry| {
            entry.state == ContextEntryState::Edited
                && latest_snapshot_kept(&spans, &entry.source, cut)
        })
        .collect();
    let full = cut <= rebuild.leading;
    let mut sections = Vec::new();
    let mut kept = Vec::new();
    let mut moved = Vec::new();
    let mut edited = Vec::new();
    for ((entry, position), hidden) in entries.into_iter().zip(positions).zip(hidden) {
        if entry.state == ContextEntryState::Edited {
            edited.push((entry, hidden));
            continue;
        }
        let Some(position) = position else {
            continue;
        };
        if position < cut {
            kept.push(entry);
            continue;
        }
        match (entry.state, &entry.source) {
            (ContextEntryState::Superseded, _) => {}
            (ContextEntryState::Notice, _) if full && position < rebuild.reusable => {}
            (ContextEntryState::Current, ContextSource::File { .. }) => moved.push(entry),
            (ContextEntryState::Current, ContextSource::Instruction { .. }) => {
                let anchor = if full { None } else { rebuild.latest.cloned() };
                let added = entry.added && entry.anchor == anchor;
                sections.push(ContextEntry {
                    anchor,
                    added,
                    ..entry
                });
            }
            (
                ContextEntryState::Withdrawal
                | ContextEntryState::Notice
                | ContextEntryState::Edited,
                _,
            )
            | (ContextEntryState::Current, ContextSource::Usage) => kept.push(entry),
        }
    }
    for (entry, hidden) in edited {
        if hidden {
            kept.push(entry);
        } else {
            moved.push(ContextEntry {
                state: ContextEntryState::Current,
                ..entry
            });
        }
    }
    let (sections, moved) = arrange(
        sections.into_iter().chain(moved),
        rebuild.instruction_order,
        rebuild.sequence,
    );
    let (top, sections) = if full {
        (sections, Vec::new())
    } else {
        (Vec::new(), sections)
    };
    let mut shown: Vec<ContextSource> = Vec::new();
    kept.retain(|entry| {
        if entry.state == ContextEntryState::Withdrawal {
            return shown.iter().any(|seen| seen.same_subject(&entry.source));
        }
        if entry.state.is_snapshot() {
            shown.push(entry.source.clone());
        }
        true
    });
    let mut rebuilt = top;
    rebuilt.extend(kept);
    rebuilt.extend(sections);
    rebuilt.extend(moved.into_iter().map(|entry| ContextEntry {
        anchor: rebuild.latest.cloned(),
        ..entry
    }));
    rebuilt
}

/// What a compacted request keeps: the current version of each instruction section and file,
/// before the conversation, in the order a full rebuild puts them, then the notices the model
/// has not seen or that follow a message compaction keeps.
pub(crate) fn compacted(
    entries: &[ContextEntry],
    unsent: &dyn Fn(usize) -> bool,
    kept: &HashSet<&MessageId>,
    instruction_order: &[&str],
    sequence: u64,
) -> Vec<ContextEntry> {
    let current = entries
        .iter()
        .filter(|entry| entry.state.is_current())
        .map(|entry| ContextEntry {
            anchor: None,
            added: false,
            state: ContextEntryState::Current,
            ..entry.clone()
        });
    let (sections, files) = arrange(current, instruction_order, sequence);
    let notices = entries.iter().enumerate().filter_map(|(index, entry)| {
        let anchor = entry.anchor.as_ref().filter(|anchor| kept.contains(anchor));
        (entry.state == ContextEntryState::Notice && (anchor.is_some() || unsent(index))).then(
            || ContextEntry {
                anchor: anchor.cloned(),
                ..entry.clone()
            },
        )
    });
    sections.into_iter().chain(files).chain(notices).collect()
}

/// Splits current entries into instruction sections in their precedence order and files in
/// the order [`order_by_stability`] gives them.
fn arrange(
    current: impl IntoIterator<Item = ContextEntry>,
    instruction_order: &[&str],
    sequence: u64,
) -> (Vec<ContextEntry>, Vec<ContextEntry>) {
    let (mut sections, mut files): (Vec<_>, Vec<_>) = current
        .into_iter()
        .partition(|entry| matches!(entry.source, ContextSource::Instruction { .. }));
    sections.sort_by_key(|entry| match &entry.source {
        ContextSource::Instruction { key, .. } => instruction_order
            .iter()
            .position(|known| known == key)
            .unwrap_or(usize::MAX),
        ContextSource::File { .. } | ContextSource::Usage => usize::MAX,
    });
    order_by_stability(&mut files, sequence);
    (sections, files)
}

/// Files least likely to change per token come first, so a change rewrites as little as
/// possible after it.
fn order_by_stability(files: &mut [ContextEntry], sequence: u64) {
    let weight = |entry: &ContextEntry| {
        (
            u128::from(entry.changes).saturating_add(1),
            u128::from(sequence.saturating_sub(entry.changed_at)).saturating_add(2),
            estimate_text_tokens(&entry.text).max(1) as u128,
        )
    };
    let path = |entry: &ContextEntry| match &entry.source {
        ContextSource::File { path, .. } => Some(path.clone()),
        ContextSource::Instruction { .. } | ContextSource::Usage => None,
    };
    files.sort_by(|left, right| {
        let (left_changes, left_age, left_tokens) = weight(left);
        let (right_changes, right_age, right_tokens) = weight(right);
        let left_rate = left_changes
            .saturating_mul(right_age)
            .saturating_mul(right_tokens);
        let right_rate = right_changes
            .saturating_mul(left_age)
            .saturating_mul(left_tokens);
        left_rate
            .cmp(&right_rate)
            .then_with(|| path(left).cmp(&path(right)))
    });
}

#[cfg(test)]
mod tests;
