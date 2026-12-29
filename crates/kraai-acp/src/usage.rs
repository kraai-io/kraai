use std::collections::{BTreeMap, HashSet};

use agent_client_protocol::v1::schema as acp;
use kraai_runtime::{SessionContextUsage, SessionSnapshot};
use kraai_types::{
    ConversationItem, CostSummary, Message, MessageId, MessageStatus, RequestUsage, TokenUsage,
};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct Usage {
    requests: BTreeMap<MessageId, RequestUsage>,
    before_turn: HashSet<MessageId>,
    used: u64,
    size: u64,
    sent: Option<acp::UsageUpdate>,
}

impl Usage {
    pub(crate) fn restore(&mut self, snapshot: &mut SessionSnapshot) -> Option<acp::UsageUpdate> {
        self.requests = std::mem::take(&mut snapshot.requests);
        self.context(snapshot.context_usage.take())
    }

    pub(crate) fn record(&mut self, request: RequestUsage) {
        self.requests.insert(request.message_id.clone(), request);
    }

    pub(crate) fn message(&mut self, message: &Message) -> Option<acp::UsageUpdate> {
        if !matches!(message.content, ConversationItem::Assistant { .. })
            || matches!(message.status, MessageStatus::Streaming { .. })
        {
            return None;
        }
        let generation = message.generation.as_ref()?;
        self.set_context(generation.usage.as_ref()?, generation.max_context);
        self.update()
    }

    pub(crate) fn context(
        &mut self,
        context: Option<SessionContextUsage>,
    ) -> Option<acp::UsageUpdate> {
        match context {
            Some(context) => self.set_context(&context.usage, context.max_context),
            None => {
                self.sent.as_ref()?;
                self.used = 0;
            }
        }
        self.update()
    }

    pub(crate) fn compacted(&mut self, context_tokens: usize) -> Option<acp::UsageUpdate> {
        self.used = tokens(context_tokens);
        self.update()
    }

    fn set_context(&mut self, usage: &TokenUsage, max_context: Option<usize>) {
        self.used = tokens(usage.used_context_tokens());
        self.size = tokens(max_context.unwrap_or_default());
    }

    fn update(&mut self) -> Option<acp::UsageUpdate> {
        let update = acp::UsageUpdate::new(self.used, self.size).cost(self.cost());
        if self.sent.as_ref() == Some(&update) {
            return None;
        }
        self.sent = Some(update.clone());
        Some(update)
    }

    fn cost(&self) -> Option<acp::Cost> {
        let mut costs = CostSummary::default();
        for request in self.requests.values() {
            costs.add(request);
        }
        let exact =
            costs.reported > 0 && costs.unknown == 0 && costs.subscriptions == 0 && !costs.overflow;
        exact.then(|| acp::Cost::new(costs.amount.0 as f64 / 1_000_000_000.0, "USD"))
    }

    pub(crate) fn begin_turn(&mut self) {
        self.before_turn = self.requests.keys().cloned().collect();
    }

    pub(crate) fn turn(&self) -> Option<acp::Usage> {
        let mut requests = self
            .requests
            .iter()
            .filter(|(id, _)| !self.before_turn.contains(*id))
            .filter_map(|(_, request)| request.usage.as_ref())
            .peekable();
        requests.peek()?;
        let mut turn = acp::Usage::new(0, 0, 0);
        let (mut thought, mut cache_read, mut cache_write) = (0, 0, 0);
        for usage in requests {
            turn.total_tokens += tokens(usage.used_context_tokens());
            turn.input_tokens += tokens(usage.prompt_tokens());
            turn.output_tokens += tokens(usage.output_tokens + usage.reasoning_tokens);
            thought += tokens(usage.reasoning_tokens);
            cache_read += tokens(usage.cache_read_tokens);
            cache_write += tokens(usage.cache_write_tokens);
        }
        Some(
            turn.thought_tokens(thought)
                .cached_read_tokens(cache_read)
                .cached_write_tokens(cache_write),
        )
    }
}

fn tokens(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}
