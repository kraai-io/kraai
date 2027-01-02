use std::collections::HashSet;

use kraai_types::{ConversationItem, Message, ModelSelection};

use crate::turn_history::HistoryMessage;

/// Which of a model's opaque reasoning in the history the provider still shows it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LiveReasoning {
    /// The last history message whose reasoning must stay valid.
    pub(super) last: Option<usize>,
    /// Whether the latest reply was the first to report reasoning of this model as dropped. Its
    /// own reasoning is then given up, so the next request can shed what the rest protected.
    pub(super) newly_dropped: bool,
}

impl LiveReasoning {
    /// `reasoning` lists the ids of a message's opaque reasoning by the selected model, and
    /// `replayed` tells whether a history message still follows what it followed when it was sent.
    pub(super) fn find(
        history: &[HistoryMessage],
        selection: &ModelSelection,
        reasoning: impl Fn(&Message) -> Vec<u64>,
        replayed: impl Fn(usize) -> bool,
    ) -> Self {
        // Another profile has another system prompt, and a report only holds for the prompt it was
        // made under.
        let profile = history
            .iter()
            .rev()
            .find_map(|message| message.agent_profile_id.as_ref());
        let mut replies = history
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, message)| {
                let generation = message.generation.as_ref()?;
                (generation.request_digest.is_some()
                    && message.agent_profile_id.as_ref() == profile
                    && generation.provider_id == selection.provider_id
                    && generation.model_id == selection.model_id)
                    .then_some((index, generation.dropped_reasoning.as_slice()))
            });
        let (reply, dropped) = replies.next().unwrap_or_default();
        let known = match dropped {
            [] => HashSet::new(),
            _ => replies
                .next()
                .into_iter()
                .flat_map(|(_, dropped)| dropped)
                .collect(),
        };
        let new: HashSet<_> = dropped.iter().filter(|id| !known.contains(id)).collect();
        let newly_dropped = !new.is_empty()
            && history
                .iter()
                .take(reply)
                .any(|message| reasoning(message).iter().any(|id| new.contains(id)));
        let dropped: HashSet<_> = dropped.iter().collect();
        let last = history
            .iter()
            .enumerate()
            .rev()
            .filter(|(index, _)| replayed(*index) && !(newly_dropped && *index == reply))
            .find(|(_, message)| reasoning(message).iter().any(|id| !dropped.contains(id)))
            .map(|(index, _)| index);
        Self {
            last,
            newly_dropped,
        }
    }
}

/// How many requests the turns in the history took on average.
pub(super) fn requests_per_turn(history: &[HistoryMessage]) -> usize {
    let count = |matches: fn(&ConversationItem) -> bool| {
        history
            .iter()
            .filter(|message| matches(&message.content))
            .count()
    };
    let replies = count(|item| matches!(item, ConversationItem::Assistant { .. }));
    let turns = count(|item| matches!(item, ConversationItem::User { .. }));
    (replies / turns.max(1)).max(1)
}

#[cfg(test)]
mod tests;
