use crate::ProviderRequest;
use kraai_types::{MAX_CONTEXT_OPTION_ID, ModelOptionKind, ModelOptionValue, ModelOptionValues};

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
            .map(crate::RequestItem::estimated_tokens)
            .fold(measured, usize::saturating_add)
    }
}

impl crate::Model {
    pub fn context_limit(&self, options: &ModelOptionValues) -> Option<usize> {
        kraai_types::context_limit(&self.options, options, self.max_context)
    }

    pub fn use_full_context(&self, options: &mut ModelOptionValues) {
        let largest = self
            .options
            .iter()
            .find(|option| option.id == MAX_CONTEXT_OPTION_ID)
            .and_then(|option| match &option.kind {
                ModelOptionKind::Choice { choices } => choices.last(),
                ModelOptionKind::Boolean { .. } | ModelOptionKind::Integer { .. } => None,
            });
        if let Some(largest) = largest {
            options.insert(
                MAX_CONTEXT_OPTION_ID.into(),
                ModelOptionValue::Choice(largest.id.clone()),
            );
        }
    }

    pub fn compaction_point(&self, options: &ModelOptionValues) -> Option<usize> {
        let limit = self.context_limit(options).filter(|limit| *limit > 0)?;
        let reserve = limit.saturating_mul(COMPACTION_RESERVE_PERCENT) / 100;
        // A response that starts just short of the point can run past it by max output, and the
        // summary after it can take max output again.
        let reserve = self
            .max_output
            .map_or(reserve, |max| max.saturating_mul(2).min(reserve));
        Some(limit - reserve)
    }

    pub fn output_limit(&self, request: &ProviderRequest) -> Option<usize> {
        let room = self
            .context_limit(&request.options)
            .map(|limit| limit.saturating_sub(request.input_tokens()));
        self.max_output
            .into_iter()
            .chain(room)
            .min()
            .filter(|tokens| *tokens > 0)
    }

    pub fn output_limited_by_context(&self, request: &ProviderRequest) -> bool {
        self.output_limit(request)
            .is_some_and(|limit| self.max_output.is_none_or(|max| limit < max))
    }
}

#[cfg(test)]
mod tests;
