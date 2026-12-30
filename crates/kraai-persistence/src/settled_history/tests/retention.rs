use std::sync::Arc;

use kraai_types::{ModelId, ModelOptionValue, ProviderId, RequestUsage, SessionId};
use rusqlite::Connection;

use super::{Chats, Kind, message};
use crate::history::HistoryChain;
use crate::settled_history::{MAX_ESTIMATED_BYTES, MAX_SESSIONS, SettledHistories};

#[tokio::test]
async fn a_hot_branch_survives_eviction_and_the_evicted_session_reloads_foreign_usage() {
    let chats = Chats::new().await;
    let messages = chats
        .append("chat", &[Kind::Unrecorded, Kind::Recorded])
        .await;
    let connection = Connection::open(chats.directory.path().join("kraai.sqlite3")).unwrap();
    let histories = SettledHistories::default();
    let read = |session: &SessionId| {
        let chain = HistoryChain::new(&connection, Some(messages[1].id.clone()));
        histories.read(&connection, session, chain).unwrap()
    };
    let chat = SessionId::new("chat");
    let fork = SessionId::new("fork");
    read(&fork);
    let hot = histories.retained(&fork).unwrap();
    assert_eq!(read(&chat).1.len(), 1);
    for index in 2..MAX_SESSIONS {
        read(&SessionId::new(format!("other-{index}")));
    }
    assert_eq!(histories.lock().len(), MAX_SESSIONS);
    assert!(read(&fork).1.is_empty());
    read(&SessionId::new("overflow"));
    assert_eq!(histories.lock().len(), MAX_SESSIONS);
    assert!(Arc::ptr_eq(&hot, &histories.retained(&fork).unwrap()));
    assert!(histories.retained(&chat).is_none());

    chats.record(&chat, &messages[0].id).await;
    let (older, requests) = read(&chat);
    assert_eq!(older.len(), 1);
    assert_eq!(older[0].id, messages[1].id);
    assert_eq!(requests, chats.writer.usage().load(&chat).await.unwrap());
    let (older, requests) = read(&fork);
    assert_eq!(older.len(), 2);
    assert!(requests.is_empty());
}

#[tokio::test]
async fn oversized_growth_discards_only_that_session_and_still_returns_the_full_history() {
    let chats = Chats::new().await;
    let chat = SessionId::new("chat");
    let fork = SessionId::new("fork");
    let small = SessionId::new("small");
    let half = MAX_ESTIMATED_BYTES / 2;
    let mut large = message(Kind::WithoutUsage);
    large
        .generation
        .as_mut()
        .unwrap()
        .options
        .insert("option".into(), ModelOptionValue::Choice("x".repeat(half)));
    let messages = chats
        .writer
        .conversations()
        .append_messages(
            &chat,
            None,
            vec![message(Kind::User), large, message(Kind::Recorded)],
            None,
            None,
        )
        .await
        .unwrap()
        .messages;
    let connection = Connection::open(chats.directory.path().join("kraai.sqlite3")).unwrap();
    let histories = SettledHistories::default();
    let read = |session: &SessionId, index: usize| {
        let chain = HistoryChain::new(&connection, Some(messages[index].id.clone()));
        histories.read(&connection, session, chain).unwrap()
    };
    read(&fork, 1);
    read(&small, 0);
    read(&chat, 1);
    assert!(histories.retained(&fork).is_none());
    assert!(histories.retained(&small).is_some());
    assert!(histories.retained(&chat).is_some());

    let request = RequestUsage {
        message_id: messages[2].id.clone(),
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new("m".repeat(half)),
        started_at: 1,
        subscription: false,
        unpriced_attempts: 0,
        usage: None,
    };
    chats.writer.usage().save(&chat, &request).await.unwrap();
    let (older, requests) = read(&chat, 2);
    assert_eq!(requests.get(&request.message_id), Some(&request));
    assert_eq!(older.len(), 2);
    assert_eq!(older[0].id, messages[2].id);
    assert_eq!(older[1].id, messages[1].id);
    assert!(histories.retained(&chat).is_none());
    assert!(histories.retained(&small).is_some());
}
