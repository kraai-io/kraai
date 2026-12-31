use std::collections::BTreeMap;

use agent_client_protocol::v1::schema as acp;
use kraai_runtime::{SessionContextUsage, SessionSnapshot};
use kraai_types::{
    ConversationItem, CostSummary, Message, MessageId, MessageStatus, RequestUsage, TokenUsage,
};
use ulid::Ulid;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct Usage {
    requests: BTreeMap<MessageId, RequestUsage>,
    before_change: Option<BTreeMap<MessageId, Option<TokenUsage>>>,
    used: u64,
    size: u64,
    sent: Option<acp::UsageUpdate>,
}

impl Usage {
    pub(crate) fn restore(&mut self, snapshot: &mut SessionSnapshot) -> Option<acp::UsageUpdate> {
        self.replace_requests(std::mem::take(&mut snapshot.requests));
        self.context(snapshot.context_usage.take())
    }

    pub(crate) fn restore_before(
        &mut self,
        requests: &BTreeMap<MessageId, RequestUsage>,
        reply: Ulid,
    ) {
        let earlier = requests
            .iter()
            .filter(|(id, request)| match Ulid::from_string(id.as_str()) {
                Ok(id) => id < reply,
                Err(_auxiliary) => request.started_at < reply.timestamp_ms(),
            })
            .map(|(id, request)| (id.clone(), request.clone()))
            .collect();
        self.replace_requests(earlier);
    }

    fn replace_requests(&mut self, requests: BTreeMap<MessageId, RequestUsage>) {
        let mut previous = std::mem::replace(&mut self.requests, requests);
        let Some(before) = &mut self.before_change else {
            return;
        };
        for (id, request) in &self.requests {
            let old = previous.remove(id).and_then(|request| request.usage);
            if old != request.usage {
                before.entry(id.clone()).or_insert(old);
            }
        }
        for (id, removed) in previous {
            if removed.usage.is_some() {
                before.entry(id).or_insert(removed.usage);
            }
        }
    }

    pub(crate) fn record(&mut self, request: RequestUsage) {
        if let Some(before) = &mut self.before_change {
            let old = self
                .requests
                .get_mut(&request.message_id)
                .and_then(|request| request.usage.take());
            if old != request.usage {
                before.entry(request.message_id.clone()).or_insert(old);
            }
        }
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
        self.before_change = Some(BTreeMap::new());
    }

    pub(crate) fn end_turn(&mut self) {
        self.before_change = None;
    }

    pub(crate) fn turn(&self) -> Option<acp::Usage> {
        let mut requests = self
            .before_change
            .as_ref()?
            .iter()
            .filter_map(|(id, counted)| {
                let usage = self.requests.get(id)?.usage.as_ref()?;
                (Some(usage) != counted.as_ref()).then_some((usage, counted.as_ref()))
            })
            .peekable();
        requests.peek()?;
        let mut turn = acp::Usage::new(0, 0, 0);
        let (mut thought, mut cache_read, mut cache_write) = (0, 0, 0);
        for (usage, counted) in requests {
            let added = |count: fn(&TokenUsage) -> usize| {
                tokens(count(usage).saturating_sub(counted.map_or(0, count)))
            };
            turn.total_tokens += added(TokenUsage::used_context_tokens);
            turn.input_tokens += added(TokenUsage::prompt_tokens);
            turn.output_tokens += added(|usage| usage.output_tokens + usage.reasoning_tokens);
            thought += added(|usage| usage.reasoning_tokens);
            cache_read += added(|usage| usage.cache_read_tokens);
            cache_write += added(|usage| usage.cache_write_tokens);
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
