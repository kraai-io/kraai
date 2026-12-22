use std::sync::atomic::Ordering;
use std::time::Instant;

use color_eyre::eyre::{Result, eyre};

use super::{
    DownstreamDelivery, ForwardOutcome, ParsedRequest, ProxyState, record_request_metrics,
    record_usage_metrics, tracing_fallback, write_event,
};

pub(super) struct RequestRecord<'a> {
    state: &'a ProxyState,
    request: &'a ParsedRequest,
    request_id: String,
    started: Instant,
    finished: bool,
    pub(super) outcome: ForwardOutcome,
}

impl<'a> RequestRecord<'a> {
    pub(super) fn new(state: &'a ProxyState, request: &'a ParsedRequest, started: Instant) -> Self {
        state.started_requests.fetch_add(1, Ordering::Relaxed);
        Self {
            state,
            request,
            request_id: ulid::Ulid::generate().to_string(),
            started,
            finished: false,
            outcome: ForwardOutcome::pending(),
        }
    }

    pub(super) fn finish(&mut self, result: Result<()>) -> Result<()> {
        self.complete(result, false)
    }

    fn complete(&mut self, result: Result<()>, cancelled: bool) -> Result<()> {
        self.finished = true;
        if let Err(error) = &result {
            self.outcome.error = Some(format!("{error:#}"));
            if self.outcome.delivery != DownstreamDelivery::ClientDisconnected {
                self.outcome.delivery = DownstreamDelivery::Incomplete;
            }
        } else {
            self.outcome.stage = "complete";
        }
        let usage = record_usage_metrics(self.state, &self.outcome.body)?;
        self.outcome.reported_cost = usage.as_ref().and_then(|usage| usage.reported_cost);
        self.outcome.usage = usage.map(|usage| usage.tokens);
        if self.outcome.counted && !self.outcome.uses_request_cap() {
            self.state.request_count.fetch_sub(1, Ordering::Relaxed);
        }
        let elapsed = self.started.elapsed();
        let provider_failed = !cancelled && self.outcome.provider_failed(self.request);
        record_request_metrics(self.state, &self.outcome, provider_failed, elapsed)?;
        write_event(
            self.state,
            self.request,
            &self.request_id,
            &self.outcome,
            elapsed,
        )?;
        result
    }
}

impl Drop for RequestRecord<'_> {
    fn drop(&mut self) {
        if !self.finished
            && let Err(error) = self.complete(
                Err(eyre!("proxy request cancelled before forwarding completed")),
                true,
            )
        {
            tracing_fallback(&format!("request {}: {error:#}", self.request_id));
        }
    }
}
