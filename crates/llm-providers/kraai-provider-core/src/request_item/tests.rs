use super::*;
use kraai_types::{MessageId, MessageStatus};
use std::cell::Cell;

fn user(text: &str) -> ConversationItem {
    ConversationItem::User {
        content: text.into(),
    }
}

#[test]
fn clones_share_the_item_and_hash_it_once() {
    let calls = Cell::new(0);
    let hash = |item: &ConversationItem| {
        calls.set(calls.get() + 1);
        u64::try_from(item.display_text().len()).unwrap()
    };
    let item = RequestItem::from(user("hello"));
    let shared = item.clone();
    assert!(item.shares_item_with(&shared));
    assert_eq!((item.hash_once(hash), shared.hash_once(hash)), (5, 5));
    assert_eq!(calls.get(), 1);

    let equal = RequestItem::from(user("hello"));
    assert!(!equal.shares_item_with(&item));
    assert_eq!(equal, item);
    equal.hash_once(hash);
    assert_eq!(calls.get(), 2);
}

#[test]
fn an_item_reads_the_content_of_the_message_it_shares() {
    let message = Arc::new(Message {
        id: MessageId::new("message"),
        parent_id: None,
        content: user("hello"),
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    });
    let item = RequestItem::from(message.clone());
    assert_eq!(item, user("hello"));
    assert!(std::ptr::eq(&*item, &message.content));
}
