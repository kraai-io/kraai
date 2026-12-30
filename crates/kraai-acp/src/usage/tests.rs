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
    let stored: BTreeMap<_, _> = ended
        .into_iter()
        .chain(steered)
        .map(|request| (request.message_id.clone(), request))
        .collect();

    let mut usage = Usage::default();
    usage.begin_turn();
    usage.restore_before(&stored, reply);
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(20));

    usage.begin_turn();
    assert!(usage.turn().is_none());
    for request in stored.into_values() {
        usage.record(request);
    }
    assert_eq!(usage.turn().map(|turn| turn.input_tokens), Some(40));
}
