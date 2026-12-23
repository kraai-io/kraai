use kraai_persistence::{Persistence, SessionMeta, SessionStore};
use kraai_types::{
    AssistantItem, AssistantPhase, ConversationItem, Message, MessageId, MessageStatus, SessionId,
};
use serde_json::{Value, json};

#[cfg(unix)]
use crate::mcp::fixture::{self as mcp, StdioFixture};
use crate::support::Harness;

async fn stored(harness: &Harness, session: &str) -> (Persistence, SessionMeta) {
    let state = harness.root.path().join("state/data");
    let persistence = Persistence::open(&state).await.unwrap();
    let metadata = persistence
        .sessions()
        .get(&SessionId::new(session))
        .await
        .unwrap()
        .expect("missing persisted session");
    (persistence, metadata)
}

async fn store_history(harness: &Harness, session: &str, contents: Vec<ConversationItem>) {
    let (persistence, mut metadata) = stored(harness, session).await;
    for (index, content) in contents.into_iter().enumerate() {
        let message = Message {
            id: MessageId::new(format!("replay-{index}")),
            parent_id: metadata.tip_id.take(),
            content,
            status: MessageStatus::Complete,
            agent_profile_id: None,
            generation: None,
        };
        persistence.messages().save(&message).await.unwrap();
        metadata.tip_id = Some(message.id);
    }
    persistence.sessions().save(&metadata).await.unwrap();
}

async fn store_prompts(harness: &Harness, session: &str) {
    let contents = (0..=200)
        .map(|index| ConversationItem::User {
            content: format!("message {index}").into(),
        })
        .collect();
    store_history(harness, session, contents).await;
}

fn make_oldest_unreadable(harness: &Harness) {
    let database = harness.root.path().join("state/data/kraai.sqlite3");
    let changed = rusqlite::Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE records SET data = json_remove(data, '$.content.content') WHERE kind = 'message' AND id = 'replay-0'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

async fn load_fails(harness: &mut Harness, session: &str) {
    let loaded = harness.load_session(session, 2).await;
    assert!(
        loaded
            .last()
            .is_some_and(|value| value.get("error").is_some()),
        "{loaded:?}"
    );
}

#[tokio::test]
async fn reading_client_loads_history_larger_than_output_capacity() {
    const MESSAGES: usize = 80;
    const TEXT_BYTES: usize = 1024 * 1024;
    let mut harness = Harness::new(vec![]).await;
    harness.initialize().await;
    let session = harness.session().await;
    harness.stop().await;
    let contents = (0..MESSAGES)
        .map(|index| {
            let text = format!("{index:03}:{}", "x".repeat(TEXT_BYTES));
            if index % 2 == 0 {
                ConversationItem::User {
                    content: text.into(),
                }
            } else {
                ConversationItem::Assistant {
                    items: vec![AssistantItem::Text {
                        phase: AssistantPhase::FinalAnswer,
                        text,
                    }],
                }
            }
        })
        .collect();
    store_history(&harness, &session, contents).await;
    harness.restart().await;
    harness.initialize().await;
    harness.send(json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":session,"cwd":harness.root.path(),"mcpServers":[]}})).await;
    let mut received = 0;
    loop {
        let value = harness.read().await;
        if value.get("id") == Some(&json!(2)) {
            assert!(value.get("result").is_some(), "{value}");
            break;
        }
        if let Some(text) = value
            .pointer("/params/update/content/text")
            .and_then(Value::as_str)
        {
            assert!(text.starts_with(&format!("{received:03}:")));
            assert_eq!(text.len(), TEXT_BYTES + 4);
            assert!(text.bytes().skip(4).all(|byte| byte == b'x'));
            assert_eq!(
                value.pointer("/params/update/messageId"),
                Some(&json!(format!("replay-{received}")))
            );
            received += 1;
        }
    }
    assert_eq!(received, MESSAGES);
    harness.session().await;
    harness.stop().await
}

#[tokio::test]
async fn a_load_that_cannot_read_the_history_keeps_the_selected_model() {
    let mut harness = Harness::new(vec![]).await;
    harness.initialize().await;
    let session = harness.session().await;
    harness.stop().await;
    store_prompts(&harness, &session).await;
    make_oldest_unreadable(&harness);

    harness
        .restart_with_selection(Some("mock"), Some("mock-alternate"))
        .await;
    harness.initialize().await;
    load_fails(&mut harness, &session).await;
    harness.stop().await;

    let (_, metadata) = stored(&harness, &session).await;
    assert_eq!(
        metadata
            .selected_model
            .map(|model| model.model_id.to_string()),
        Some(String::from("mock-model"))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_load_that_cannot_read_the_history_keeps_the_attached_mcp_servers() {
    let mut harness = Harness::new(vec!["done".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    harness.stop().await;
    store_prompts(&harness, &session).await;
    harness.restart().await;
    harness.initialize().await;
    let server = StdioFixture::new(&harness);
    mcp::load(&mut harness, &session, json!([server.config()])).await;
    mcp::execute(&mut harness, &session).await;
    let pid = server.pid().await;
    make_oldest_unreadable(&harness);

    load_fails(&mut harness, &session).await;

    assert!(server.is_running(&pid).await);
    harness.stop().await;
    server.wait_for_exit(&pid).await;
}
