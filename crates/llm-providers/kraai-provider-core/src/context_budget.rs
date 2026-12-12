use kraai_types::ConversationItem;

use crate::ProviderRequest;

const COMPACTION_RESERVE_PERCENT: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasuredInput {
    pub items: usize,
    pub tokens: usize,
}

impl ProviderRequest {
    pub fn input_tokens(&self) -> usize {
        let (start, measured) = self
            .measured
            .filter(|measured| measured.items <= self.messages.len())
            .map_or((0, 0), |measured| (measured.items, measured.tokens));
        self.messages
            .get(start..)
            .unwrap_or_default()
            .iter()
            .map(ConversationItem::estimated_tokens)
            .fold(measured, usize::saturating_add)
    }
}

impl crate::Model {
    pub fn compaction_point(&self) -> Option<usize> {
        let limit = self.max_context.filter(|limit| *limit > 0)?;
        let reserve = limit.saturating_mul(COMPACTION_RESERVE_PERCENT) / 100;
        // A response that starts just short of the point can run past it by max output, and the
        // summary after it can take max output again.
        let reserve = self
            .max_output
            .map_or(reserve, |max| max.saturating_mul(2).min(reserve));
        Some(limit - reserve)
    }

    pub fn output_limit(&self, input_tokens: usize) -> Option<usize> {
        let room = self
            .max_context
            .map(|limit| limit.saturating_sub(input_tokens));
        self.max_output
            .into_iter()
            .chain(room)
            .min()
            .filter(|tokens| *tokens > 0)
    }

    pub fn output_limited_by_context(&self, input_tokens: usize) -> bool {
        self.output_limit(input_tokens)
            .is_some_and(|limit| self.max_output.is_none_or(|max| limit < max))
    }
}

#[cfg(test)]
mod tests;
