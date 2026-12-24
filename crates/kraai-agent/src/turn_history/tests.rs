use super::*;
use kraai_types::StreamId;

fn message(id: &str, parent: Option<&str>, status: MessageStatus) -> HistoryMessage {
    Message {
        id: MessageId::new(id),
        parent_id: parent.map(MessageId::new),
        content: ConversationItem::User { content: id.into() },
        status,
        agent_profile_id: None,
        generation: None,
    }
    .into()
}

fn complete(id: &str, parent: Option<&str>) -> HistoryMessage {
    message(id, parent, MessageStatus::Complete)
}

fn ids(history: &TurnHistory, through: &str) -> Option<Vec<String>> {
    history
        .through(&MessageId::new(through))
        .map(|messages| messages.iter().map(|m| m.id.to_string()).collect())
}

#[test]
fn a_walk_is_known_up_to_any_of_its_messages() {
    let history = TurnHistory::new(
        &MessageId::new("c"),
        &[
            complete("c", Some("b")),
            complete("b", Some("a")),
            complete("a", Some("root")),
        ],
        Some(complete("user", None)),
    );
    assert_eq!(ids(&history, "c").unwrap(), ["a", "b", "c"]);
    assert_eq!(ids(&history, "b").unwrap(), ["a", "b"]);
    assert!(ids(&history, "root").is_none());
    let user = |next: &str| history.latest_user_from(&MessageId::new(next)).is_some();
    assert!(user("root"));
    assert!(!user("a"));
}

#[test]
fn a_message_that_can_still_change_ends_what_is_known() {
    let streaming = MessageStatus::Streaming {
        stream_id: StreamId::new(ulid::Ulid::generate()),
    };
    let history = TurnHistory::new(
        &MessageId::new("c"),
        &[
            complete("c", Some("b")),
            message("b", Some("a"), streaming.clone()),
            complete("a", None),
        ],
        Some(complete("user", None)),
    );
    assert_eq!(ids(&history, "c").unwrap(), ["c"]);
    assert!(ids(&history, "a").is_none());
    assert!(history.latest_user_from(&MessageId::new("b")).is_none());

    let tip = TurnHistory::new(
        &MessageId::new("b"),
        &[message("b", Some("a"), streaming), complete("a", None)],
        None,
    );
    assert!(ids(&tip, "b").is_none());
}

#[test]
fn a_message_stored_under_another_id_ends_what_is_known() {
    let history = TurnHistory::new(
        &MessageId::new("c"),
        &[complete("c", Some("b")), complete("other", Some("a"))],
        None,
    );
    assert_eq!(ids(&history, "c").unwrap(), ["c"]);
    assert!(ids(&history, "other").is_none());
}
