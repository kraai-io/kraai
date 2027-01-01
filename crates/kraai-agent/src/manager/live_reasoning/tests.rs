use super::*;
use kraai_types::{
    AssistantItem, MessageGeneration, MessageId, MessageStatus, ModelId, ProviderId,
};

fn message(content: ConversationItem, generation: Option<MessageGeneration>) -> HistoryMessage {
    Message {
        id: MessageId::new("m"),
        parent_id: None,
        content,
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation,
    }
    .into()
}

fn user() -> HistoryMessage {
    message(
        ConversationItem::User {
            content: "go".into(),
        },
        None,
    )
}

/// A reply whose reasoning has the given id, to a request the provider withheld `dropped` from.
fn reply(model: &str, id: u64, dropped: &[u64]) -> HistoryMessage {
    message(
        ConversationItem::Assistant {
            items: vec![AssistantItem::Reasoning {
                provider_id: ProviderId::new("p"),
                provider_type: "p".into(),
                payload: id.into(),
            }],
        },
        Some(MessageGeneration {
            provider_id: ProviderId::new("p"),
            model_id: ModelId::new(model),
            options: Default::default(),
            max_context: None,
            usage: None,
            dropped_reasoning: dropped.to_vec(),
            request_digest: Some(1),
        }),
    )
}

fn find(history: &[HistoryMessage]) -> (Option<usize>, bool) {
    let selection = ModelSelection {
        provider_id: ProviderId::new("p"),
        model_id: ModelId::new("a"),
        options: Default::default(),
    };
    let reasoning = |message: &Message| -> Vec<u64> {
        let own = message
            .generation
            .as_ref()
            .is_some_and(|generation| generation.model_id == selection.model_id);
        message
            .content
            .assistant_items()
            .unwrap_or_default()
            .iter()
            .filter(|_| own)
            .filter_map(|item| {
                let AssistantItem::Reasoning { payload, .. } = item else {
                    return None;
                };
                payload.as_u64()
            })
            .collect()
    };
    let live = LiveReasoning::find(history, &selection, reasoning, |_| true);
    (live.last, live.newly_dropped)
}

#[test]
fn reasoning_stays_protected_until_the_provider_reports_it_dropped() {
    let mut history = vec![user(), reply("a", 1, &[]), user(), reply("a", 2, &[])];
    assert_eq!(find(&history), (Some(3), false));
    history.extend([user(), reply("a", 3, &[1, 2])]);
    assert_eq!(find(&history), (None, true));
    history.extend([user(), reply("a", 4, &[1, 2])]);
    assert_eq!(find(&history), (Some(7), false));
    history.extend([user(), reply("a", 5, &[1, 2, 3, 4])]);
    assert_eq!(find(&history), (None, true));
}

#[test]
fn reasoning_the_model_still_reads_stays_protected_when_other_reasoning_is_dropped() {
    let history = [
        user(),
        reply("a", 1, &[]),
        user(),
        reply("a", 2, &[1]),
        user(),
        reply("a", 3, &[2]),
    ];
    assert_eq!(find(&history), (Some(1), true));
}

#[test]
fn dropping_another_models_reasoning_gives_up_nothing() {
    let history = [
        user(),
        reply("a", 1, &[]),
        user(),
        reply("b", 2, &[1]),
        user(),
        reply("a", 3, &[2]),
    ];
    assert_eq!(find(&history), (Some(5), false));
}

#[test]
fn a_drop_reported_under_another_profile_gives_up_nothing() {
    let under = |profile: &str, message: HistoryMessage| -> HistoryMessage {
        let mut message = Message::clone(&message);
        message.agent_profile_id = Some(profile.into());
        message.into()
    };
    let mut history = vec![
        under("alpha", user()),
        under("alpha", reply("a", 1, &[])),
        under("beta", user()),
        under("beta", reply("a", 2, &[1])),
    ];
    assert_eq!(find(&history), (None, true));
    history.push(under("alpha", user()));
    assert_eq!(find(&history), (Some(3), false));
}

#[test]
fn a_reply_without_a_report_keeps_the_last_one() {
    let mut cancelled = reply("a", 3, &[]);
    cancelled = {
        let mut message = Message::clone(&cancelled);
        message.generation = message.generation.map(|generation| MessageGeneration {
            request_digest: None,
            ..generation
        });
        message.into()
    };
    let history = [
        user(),
        reply("a", 1, &[]),
        user(),
        reply("a", 2, &[1]),
        user(),
        cancelled,
    ];
    assert_eq!(find(&history), (Some(5), true));
}

#[test]
fn requests_per_turn_averages_the_replies_over_the_user_messages() {
    let history = [
        user(),
        reply("a", 1, &[]),
        reply("a", 2, &[]),
        reply("a", 3, &[]),
        user(),
        reply("a", 4, &[]),
    ];
    assert_eq!(requests_per_turn(&history), 2);
    assert_eq!(requests_per_turn(history.get(..1).unwrap()), 1);
    assert_eq!(requests_per_turn(&[]), 1);
}
