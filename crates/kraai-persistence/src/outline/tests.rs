use super::*;
use crate::history::HistoryChain;
use crate::{NewMessage, Persistence, SessionStore, StreamDelta};
use kraai_types::{
    AssistantItem, AssistantPhase, ModelId, ProviderId, ScriptCall, StreamId, TokenUsage,
    ToolCallId,
};

fn generation() -> MessageGeneration {
    MessageGeneration {
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new("model"),
        options: Default::default(),
        max_context: Some(100),
        usage: None,
        dropped_reasoning: Vec::new(),
        request_digest: None,
    }
}

fn contents() -> Vec<ConversationItem> {
    let call_id = ToolCallId::new("call");
    vec![
        ConversationItem::System {
            text: "system".into(),
        },
        ConversationItem::User {
            content: r#"a "type": "user" quote"#.into(),
        },
        ConversationItem::Assistant {
            items: vec![AssistantItem::ScriptCall(ScriptCall {
                call_id: call_id.clone(),
                name: "kraai_nushell".into(),
                input: "ls".into(),
                arguments_error: None,
                rewrite: None,
            })],
        },
        ConversationItem::ScriptResult {
            call_id,
            output: "files".into(),
            outcome: kraai_execution_types::ScriptExecutionOutcome {
                status: kraai_execution_types::ScriptExecutionStatus::Completed,
                exit_code: Some(0),
            },
            abridged: None,
        },
        ConversationItem::FileContext {
            text: "file".into(),
        },
        ConversationItem::Compaction {
            provider_id: ProviderId::new("provider"),
            provider_type: "type".into(),
            payload: serde_json::json!({"type": "compaction"}),
        },
        ConversationItem::Assistant { items: Vec::new() },
    ]
}

async fn stored(directory: &std::path::Path) -> (Persistence, Vec<Message>) {
    let persistence = Persistence::open(directory).await.unwrap();
    let session = crate::tests::session("session");
    persistence.sessions().save(&session).await.unwrap();
    let contents = contents();
    let last = contents.len() - 1;
    let messages = contents
        .into_iter()
        .enumerate()
        .map(|(index, content)| NewMessage {
            id: MessageId::new(crate::next_id()),
            generation: matches!(content, ConversationItem::Assistant { .. }).then(generation),
            content,
            status: if index == last {
                MessageStatus::Streaming {
                    stream_id: StreamId::new("stream"),
                }
            } else {
                MessageStatus::Complete
            },
            agent_profile_id: None,
        })
        .collect();
    let streaming = persistence
        .conversations()
        .append_messages(&session.id, None, messages, None, None)
        .await
        .unwrap()
        .messages
        .pop()
        .unwrap();
    persistence
        .messages()
        .append_stream_deltas(
            &streaming.id,
            0,
            &[
                StreamDelta::Text {
                    index: 0,
                    phase: AssistantPhase::FinalAnswer,
                    text: "partial".into(),
                },
                StreamDelta::Usage {
                    usage: TokenUsage {
                        input_tokens: 10,
                        ..Default::default()
                    },
                    request_digest: Some(7),
                    dropped_reasoning: Vec::new(),
                },
            ],
        )
        .await
        .unwrap();
    let history = persistence
        .messages()
        .read_history(&streaming.id, usize::MAX)
        .await
        .unwrap();
    (persistence, history)
}

#[tokio::test]
async fn outlines_match_the_messages_they_stand_for() {
    let directory = tempfile::tempdir().unwrap();
    let (_persistence, history) = stored(directory.path()).await;
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    assert!(
        history[0]
            .generation
            .as_ref()
            .is_some_and(|generation| generation.usage.is_some())
    );
    for limit in 0..=history.len() + 1 {
        let mut chain = HistoryChain::new(&connection, Some(history[0].id.clone()));
        let messages = chain.messages(limit).unwrap();
        let outlines = chain.outlines_before(None).unwrap();
        let (latest, older) = history.split_at(limit.min(history.len()));
        assert_eq!(messages.len(), latest.len());
        for (read, message) in messages.iter().zip(latest) {
            assert_eq!(read.content, message.content);
        }
        assert_eq!(outlines.len(), older.len());
        for (outline, message) in outlines.iter().zip(older) {
            assert_eq!(outline.id, message.id);
            assert_eq!(outline.parent_id, message.parent_id);
            assert_eq!(outline.role(), message.role());
            assert_eq!(outline.status, message.status);
            assert_eq!(outline.generation, message.generation);
        }
    }
}

#[tokio::test]
async fn broken_history_beyond_the_limit_is_reported() {
    for (broken, expected) in [
        (None, "disappeared while reading session history"),
        (Some("{}"), "missing field"),
        (
            Some(r#"{"id":"m","parent_id":null,"status":"Complete"}"#),
            "missing field `content`",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let (persistence, history) = stored(directory.path()).await;
        let root = history.last().unwrap().id.to_string();
        let connection =
            rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
        match broken {
            Some(data) => connection.execute(
                "UPDATE records SET data = ?2 WHERE kind = 'message' AND id = ?1",
                [&root, data],
            ),
            None => connection.execute(
                "DELETE FROM records WHERE kind = 'message' AND id = ?1",
                [&root],
            ),
        }
        .unwrap();
        let messages = persistence.messages();
        let session = kraai_types::SessionId::new("session");
        for limit in [2, history.len()] {
            let checked = messages
                .check_history(&session, &history[0].id, limit)
                .await
                .unwrap_err();
            assert!(checked.to_string().contains(expected), "{checked}");
        }
        let read = messages.read_conversation(&session, 2).await.err().unwrap();
        assert!(read.to_string().contains(expected), "{read}");
    }

    let directory = tempfile::tempdir().unwrap();
    let (persistence, history) = stored(directory.path()).await;
    let mut root = history.last().unwrap().clone();
    root.parent_id = Some(history[1].id.clone());
    persistence.messages().save(&root).await.unwrap();
    let error = persistence
        .messages()
        .read_conversation(&kraai_types::SessionId::new("session"), 3)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("cycle repeats message"));
}
