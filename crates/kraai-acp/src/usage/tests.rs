use kraai_types::{ModelId, ProviderId, RequestCost, Usd};

use super::*;

fn request(id: &str, cost: Option<u64>) -> RequestUsage {
    RequestUsage {
        message_id: MessageId::new(id),
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        started_at: 0,
        subscription: false,
        unpriced_attempts: 0,
        usage: Some(TokenUsage {
            input_tokens: 10,
            cost: cost.map(|nanos| RequestCost {
                amount: Usd(nanos),
                source: "test".into(),
                rates: None,
                priced_at: 0,
                upstream: None,
            }),
            ..Default::default()
        }),
    }
}

fn snapshot(requests: impl IntoIterator<Item = RequestUsage>) -> BTreeMap<MessageId, RequestUsage> {
    requests
        .into_iter()
        .map(|request| (request.message_id.clone(), request))
        .collect()
}

#[test]
fn cost_is_reported_only_while_every_request_was_billed_at_a_known_price() {
    let mut usage = Usage::default();
    assert!(usage.cost().is_none());
    usage.record(request("first", Some(250_000_000)));
    usage.record(request("second", Some(500_000_000)));
    assert_eq!(usage.cost(), Some(acp::Cost::new(0.75, "USD")));

    let subscription = RequestUsage {
        subscription: true,
        ..request("third", Some(1))
    };
    for inexact in [request("third", None), subscription] {
        usage.record(inexact);
        assert!(usage.cost().is_none());
    }
}

#[test]
fn a_turn_counts_each_of_its_requests_once() {
    let mut usage = Usage::default();
    usage.record(request("earlier", None));
    usage.begin_turn();
    assert!(usage.turn().is_none());
    usage.record(request("reply", None));
    usage.record(request("reply", None));
    usage.record(request("follow-up", None));
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(20));
}

#[test]
fn usage_that_arrives_after_a_turn_was_steered_counts_for_the_next_one() {
    let mut usage = Usage::default();
    let unreported = RequestUsage {
        usage: None,
        ..request("reply", None)
    };
    usage.begin_turn();
    usage.record(unreported);
    usage.record(request("partial", None));
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(10));

    usage.begin_turn();
    assert!(usage.turn().is_none());
    usage.record(request("reply", None));
    let mut finished = request("partial", None);
    if let Some(usage) = &mut finished.usage {
        usage.input_tokens = 15;
    }
    usage.record(finished);
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(15));
}

#[test]
fn usage_missed_before_a_steered_turn_counts_for_the_turn_that_ended() {
    let reply = Ulid::from_parts(2_000, 5);
    let started = |id: String, started_at| RequestUsage {
        started_at,
        ..request(&id, None)
    };
    let auxiliary = |started_at| {
        let id = Ulid::from_parts(started_at, 0);
        started(format!("compaction-{id}"), started_at)
    };
    let ended = [
        started(Ulid::from_parts(1_000, 9).to_string(), 0),
        auxiliary(1_500),
    ];
    let steered = [
        auxiliary(2_000),
        started(reply.to_string(), 0),
        started(Ulid::from_parts(2_000, 6).to_string(), 2_000),
        started(Ulid::from_parts(3_000, 0).to_string(), 3_000),
    ];
    let stored = snapshot(ended.into_iter().chain(steered));

    let mut usage = Usage::default();
    usage.begin_turn();
    usage.restore_before(&stored, reply);
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(20));

    usage.begin_turn();
    assert!(usage.turn().is_none());
    usage.replace_requests(stored);
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(40));
}

#[test]
fn only_changed_requests_need_a_turn_baseline() {
    let history = || snapshot((0..4096).map(|i| request(&format!("reply-{i}"), Some(125_000_000))));
    let mut usage = Usage::default();
    usage.replace_requests(history());
    assert!(usage.before_change.is_none());
    assert!(usage.turn().is_none());
    assert_eq!(usage.cost(), Some(acp::Cost::new(512.0, "USD")));

    usage.begin_turn();
    usage.replace_requests(history());
    usage.record(request("reply-42", Some(125_000_000)));
    assert_eq!(usage.before_change.as_ref().map(BTreeMap::len), Some(0));
    assert!(usage.turn().is_none());

    usage.record(request("reply-42", Some(250_000_000)));
    assert_eq!(usage.before_change.as_ref().map(BTreeMap::len), Some(1));
    assert_eq!(usage.cost(), Some(acp::Cost::new(512.125, "USD")));
    assert_eq!(
        usage.turn(),
        Some(
            acp::Usage::new(0, 0, 0)
                .thought_tokens(0)
                .cached_read_tokens(0)
                .cached_write_tokens(0)
        )
    );

    usage.replace_requests(history());
    assert!(usage.turn().is_none());
    usage.record(request("late", Some(125_000_000)));
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(10));
    usage.end_turn();
    assert!(usage.before_change.is_none());
    usage.record(request("observer", None));
    usage.replace_requests(history());
    assert!(usage.before_change.is_none());
    assert!(usage.turn().is_none());
}

#[test]
fn lagged_snapshots_preserve_the_first_baseline_across_removal_and_replay() {
    let revised = |input_tokens| RequestUsage {
        usage: Some(TokenUsage {
            input_tokens,
            ..Default::default()
        }),
        ..request("partial", None)
    };
    let mut usage = Usage::default();
    usage.record(revised(10));
    usage.record(request("removed", None));
    usage.begin_turn();
    usage.replace_requests(snapshot([revised(22), request("removed", None)]));
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(12));
    usage.record(revised(30));
    usage.record(request("missed", None));
    usage.replace_requests(snapshot([request("auxiliary", None)]));
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(10));

    usage.replace_requests(snapshot([revised(15), request("missed", None)]));
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(15));
    usage.record(revised(8));
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(10));
    usage.record(request("removed", None));
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(10));
    usage.replace_requests(snapshot([revised(10)]));
    assert!(usage.turn().is_none());
}
