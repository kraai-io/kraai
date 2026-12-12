use kraai_types::ConversationItem;

const COMPACTION_RESERVE_PERCENT: usize = 20;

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

    pub fn output_limit(&self, messages: &[ConversationItem]) -> Option<usize> {
        let input: usize = messages
            .iter()
            .map(ConversationItem::estimated_tokens)
            .sum();
        let room = self.max_context.map(|limit| limit.saturating_sub(input));
        self.max_output
            .into_iter()
            .chain(room)
            .min()
            .filter(|tokens| *tokens > 0)
    }

    pub fn output_limited_by_context(&self, messages: &[ConversationItem]) -> bool {
        self.output_limit(messages)
            .is_some_and(|limit| self.max_output.is_none_or(|max| limit < max))
    }
}

#[cfg(test)]
mod tests;
