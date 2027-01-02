use crate::{NewMessage, Persistence, SessionStore, StreamDelta, next_id};
use kraai_types::{
    AssistantItem, AssistantPhase, ChatRole, ConversationItem, Message, MessageGeneration,
    MessageId, MessageStatus, ModelId, ProviderId, RequestUsage, SessionId, StreamId, TokenUsage,
};

mod retention;

const LIMIT: usize = 3;

#[derive(Clone, Copy)]
enum Kind {
    User,
    Recorded,
    Unrecorded,
    WithoutUsage,
    Compaction,
    Streaming,
}

fn generation(usage: bool) -> MessageGeneration {
    MessageGeneration {
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new("model"),
        options: Default::default(),
        max_context: Some(100),
        usage: usage.then(TokenUsage::default),
        dropped_reasoning: Vec::new(),
        request_digest: None,
    }
}

fn message(kind: Kind) -> NewMessage {
    let content = match kind {
        Kind::User => ConversationItem::User {
            content: "prompt".into(),
        },
        Kind::Compaction => ConversationItem::Compaction {
            provider_id: ProviderId::new("provider"),
            provider_type: "type".into(),
            payload: serde_json::json!({}),
        },
        Kind::Recorded | Kind::Unrecorded | Kind::WithoutUsage | Kind::Streaming => {
            ConversationItem::Assistant {
                items: vec![AssistantItem::Text {
                    phase: AssistantPhase::FinalAnswer,
                    text: "reply".into(),
                }],
            }
        }
    };
    NewMessage {
        id: MessageId::new(next_id()),
        content,
        status: match kind {
            Kind::Streaming => MessageStatus::Streaming {
                stream_id: StreamId::new("stream"),
            },
            Kind::User
            | Kind::Recorded
            | Kind::Unrecorded
            | Kind::WithoutUsage
            | Kind::Compaction => MessageStatus::Complete,
        },
        agent_profile_id: None,
        generation: match kind {
            Kind::User => None,
            Kind::WithoutUsage | Kind::Streaming => Some(generation(false)),
            Kind::Recorded | Kind::Unrecorded | Kind::Compaction => Some(generation(true)),
        },
    }
}

/// Another process that writes the chats which `reader` keeps reading.
struct Chats {
    writer: Persistence,
    reader: Persistence,
    directory: tempfile::TempDir,
}

impl Chats {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let writer = Persistence::open(directory.path()).await.unwrap();
        writer
            .sessions()
            .save(&crate::tests::session("chat"))
            .await
            .unwrap();
        Self {
            writer,
            reader: Persistence::open(directory.path()).await.unwrap(),
            directory,
        }
    }

    async fn append(&self, session: &str, kinds: &[Kind]) -> Vec<Message> {
        let session = SessionId::new(session);
        let tip = self.tip(&session).await;
        let messages = kinds.iter().copied().map(message).collect();
        let appended = self
            .writer
            .conversations()
            .append_messages(&session, tip.as_ref(), messages, None, None)
            .await
            .unwrap()
            .messages;
        for (message, _) in appended
            .iter()
            .zip(kinds)
            .filter(|(_, kind)| matches!(kind, Kind::Recorded))
        {
            self.record(&session, &message.id).await;
        }
        self.check().await;
        appended
    }

    async fn record(&self, session: &SessionId, message: &MessageId) {
        self.record_attempts(session, message, 0).await;
    }

    async fn record_attempts(
        &self,
        session: &SessionId,
        message: &MessageId,
        unpriced_attempts: u32,
    ) {
        self.writer
            .usage()
            .save(
                session,
                &RequestUsage {
                    message_id: message.clone(),
                    provider_id: ProviderId::new("provider"),
                    model_id: ModelId::new("model"),
                    started_at: 1,
                    subscription: false,
                    unpriced_attempts,
                    usage: Some(TokenUsage::default()),
                },
            )
            .await
            .unwrap();
    }

    async fn tip(&self, session: &SessionId) -> Option<MessageId> {
        let session = self.writer.sessions().get(session).await.unwrap();
        session.unwrap().tip_id
    }

    async fn move_tip(&self, session: &str, tip: Option<&MessageId>) {
        let sessions = self.writer.sessions();
        let mut session = match sessions.get(&SessionId::new(session)).await.unwrap() {
            Some(session) => session,
            None => crate::tests::session(session),
        };
        session.tip_id = tip.cloned();
        sessions.save(&session).await.unwrap();
        self.check().await;
    }

    /// Compares what the reader keeps with an answer worked out from every whole message.
    async fn check(&self) {
        for session in self.writer.sessions().list().await.unwrap() {
            let history = match &session.tip_id {
                Some(tip) => self
                    .writer
                    .messages()
                    .read_history(tip, usize::MAX)
                    .await
                    .unwrap(),
                None => Vec::new(),
            };
            let older = history.get(LIMIT..).unwrap_or_default();
            let recorded = self.writer.usage().load(&session.id).await.unwrap();
            let latest_report = older.iter().position(|message| {
                message.role() == ChatRole::Assistant
                    && !matches!(message.status, MessageStatus::Streaming { .. })
                    && message
                        .generation
                        .as_ref()
                        .is_some_and(|generation| generation.usage.is_some())
            });
            let expected: Vec<_> = older
                .iter()
                .enumerate()
                .filter(|(index, message)| {
                    Some(*index) == latest_report
                        || matches!(message.status, MessageStatus::Streaming { .. })
                        || (message.generation.is_some() && !recorded.contains_key(&message.id))
                })
                .map(|(_, message)| (&message.id, &message.status, &message.generation))
                .collect();
            for _ in 0..2 {
                if let Some(tip) = &session.tip_id {
                    self.reader
                        .messages()
                        .check_history(&session.id, tip, LIMIT)
                        .await
                        .unwrap();
                }
                let snapshot = self
                    .reader
                    .messages()
                    .read_conversation(&session.id, LIMIT)
                    .await
                    .unwrap()
                    .unwrap();
                let actual: Vec<_> = snapshot
                    .older
                    .iter()
                    .map(|message| (&message.id, &message.status, &message.generation))
                    .collect();
                assert_eq!(actual, expected);
                assert_eq!(snapshot.requests, recorded);
                assert_eq!(snapshot.history.len(), history.len().min(LIMIT));
            }
        }
    }
}

#[tokio::test]
async fn a_growing_chat_keeps_reporting_its_older_messages() {
    let chats = Chats::new().await;
    chats.check().await;
    for kind in [
        Kind::User,
        Kind::Unrecorded,
        Kind::User,
        Kind::Recorded,
        Kind::WithoutUsage,
        Kind::User,
        Kind::Compaction,
        Kind::User,
        Kind::User,
        Kind::User,
        Kind::User,
        Kind::Recorded,
    ] {
        chats.append("chat", &[kind]).await;
    }
    chats
        .append(
            "chat",
            &[
                Kind::User,
                Kind::Recorded,
                Kind::Unrecorded,
                Kind::User,
                Kind::User,
                Kind::User,
                Kind::User,
            ],
        )
        .await;
}

#[tokio::test]
async fn undone_messages_leave_the_older_ones() {
    let chats = Chats::new().await;
    let messages = chats
        .append(
            "chat",
            &[Kind::User, Kind::Unrecorded, Kind::User, Kind::Recorded].repeat(4),
        )
        .await;
    for kept in [13, 9, 5, 2] {
        chats.move_tip("chat", Some(&messages[kept].id)).await;
        chats
            .append("chat", &[Kind::User, Kind::WithoutUsage])
            .await;
    }
    chats.move_tip("chat", None).await;
    chats
        .append("chat", &[Kind::User, Kind::Unrecorded].repeat(3))
        .await;
}

#[tokio::test]
async fn chats_with_shared_parents_report_their_own_requests() {
    let chats = Chats::new().await;
    let messages = chats
        .append(
            "chat",
            &[Kind::User, Kind::Recorded, Kind::Unrecorded].repeat(4),
        )
        .await;
    chats.move_tip("fork", Some(&messages[7].id)).await;
    for _ in 0..3 {
        chats.append("fork", &[Kind::User, Kind::Recorded]).await;
        chats.append("chat", &[Kind::User, Kind::Unrecorded]).await;
    }
    let fork = chats.tip(&SessionId::new("fork")).await;
    chats.move_tip("chat", fork.as_ref()).await;
    chats.append("chat", &[Kind::Recorded]).await;
}

#[tokio::test]
async fn a_message_left_streaming_is_read_until_it_settles() {
    let chats = Chats::new().await;
    chats
        .append("chat", &[Kind::User, Kind::Unrecorded].repeat(3))
        .await;
    let mut streaming = chats.append("chat", &[Kind::Streaming]).await.remove(0);
    chats
        .append("chat", &[Kind::User, Kind::Recorded].repeat(3))
        .await;
    chats
        .writer
        .messages()
        .append_stream_deltas(
            &streaming.id,
            0,
            &[StreamDelta::Usage {
                usage: TokenUsage::default(),
                request_digest: None,
                dropped_reasoning: Vec::new(),
            }],
        )
        .await
        .unwrap();
    chats.check().await;
    streaming.status = MessageStatus::Complete;
    streaming.generation = Some(generation(true));
    chats.writer.messages().save(&streaming).await.unwrap();
    chats.check().await;
    chats.record(&SessionId::new("chat"), &streaming.id).await;
    chats.append("chat", &[Kind::User]).await;
}

#[tokio::test]
async fn requests_without_a_message_keep_changing() {
    let chats = Chats::new().await;
    let session = SessionId::new("chat");
    let compaction = MessageId::new("compaction-1");
    chats
        .append("chat", &[Kind::User, Kind::Recorded].repeat(4))
        .await;
    chats.record(&session, &compaction).await;
    let cancelled = chats.append("chat", &[Kind::Recorded]).await.remove(0);
    chats.move_tip("chat", cancelled.parent_id.as_ref()).await;
    chats
        .append("chat", &[Kind::User, Kind::Recorded].repeat(2))
        .await;
    for attempts in 1..3 {
        for id in [&compaction, &cancelled.id] {
            chats.record_attempts(&session, id, attempts).await;
            chats.check().await;
        }
    }
    chats
        .record(&session, &MessageId::new("compaction-0"))
        .await;
    chats.check().await;
}

#[tokio::test]
async fn renumbered_usage_records_are_read_again() {
    let chats = Chats::new().await;
    let session = SessionId::new("chat");
    chats
        .append("chat", &[Kind::User, Kind::Recorded].repeat(4))
        .await;
    let connection =
        rusqlite::Connection::open(chats.directory.path().join("kraai.sqlite3")).unwrap();
    connection
        .execute_batch(
            "UPDATE records SET rowid = -rowid WHERE kind = 'usage';
             UPDATE records SET rowid = rowid + 1000 WHERE kind != 'usage';
             UPDATE records SET rowid = -rowid - 1 WHERE kind = 'usage';",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO records(rowid, kind, id, session_id, data)
             SELECT 1, kind, 'compaction-1', session_id,
                 json_set(data, '$.message_id', 'compaction-1')
             FROM records WHERE kind = 'usage' LIMIT 1",
            [],
        )
        .unwrap();
    chats.check().await;
    chats
        .record(&session, &MessageId::new("compaction-2"))
        .await;
    chats.check().await;
}

#[tokio::test]
async fn a_reader_behind_another_keeps_the_messages_it_has_no_usage_for() {
    let chats = Chats::new().await;
    let session = SessionId::new("chat");
    let messages = chats
        .append(
            "chat",
            &[
                Kind::Recorded,
                Kind::WithoutUsage,
                Kind::User,
                Kind::User,
                Kind::User,
            ],
        )
        .await;
    let open = || rusqlite::Connection::open(chats.directory.path().join("kraai.sqlite3")).unwrap();
    let histories = super::SettledHistories::default();
    let read = |connection: &rusqlite::Connection| {
        let tip = messages.last().map(|message| message.id.clone());
        let mut chain = crate::history::HistoryChain::new(connection, tip);
        chain.skip(LIMIT).unwrap();
        let (older, requests) = histories.read(connection, &session, chain).unwrap();
        let older: Vec<_> = older.into_iter().map(|message| message.id).collect();
        (older, requests.into_keys().collect::<Vec<_>>())
    };
    let mut behind = open();
    let behind = behind.transaction().unwrap();
    behind
        .query_row("SELECT count(*) FROM records", [], |_| Ok(()))
        .unwrap();
    chats.record(&session, &messages[1].id).await;
    let (first, second) = (messages[0].id.clone(), messages[1].id.clone());
    let (older, requests) = read(&open());
    assert_eq!(older, std::slice::from_ref(&first));
    assert_eq!(requests.len(), 2);
    assert_eq!(read(&behind), (vec![second, first.clone()], vec![first]));
}

#[test]
fn later_usage_is_found_without_reading_the_earlier_records() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(include_str!("../schema.sql"))
        .unwrap();
    let plan: String = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {}", super::USAGE_AFTER))
        .unwrap()
        .query_row(rusqlite::params!["chat", 0], |row| row.get(3))
        .unwrap();
    assert!(
        plan.contains("records_session (session_id=? AND kind=? AND rowid>?)"),
        "{plan}"
    );
}

#[tokio::test]
async fn settled_older_messages_are_read_once() {
    let chats = Chats::new().await;
    let messages = chats.append("chat", &[Kind::User; 9]).await;
    rusqlite::Connection::open(chats.directory.path().join("kraai.sqlite3"))
        .unwrap()
        .execute(
            "UPDATE records SET data = '{}' WHERE kind = 'message' AND id = ?1",
            [messages[0].id.as_str()],
        )
        .unwrap();
    let session = SessionId::new("chat");
    let read = |persistence: Persistence| {
        let session = session.clone();
        async move {
            persistence
                .messages()
                .read_conversation(&session, LIMIT)
                .await
        }
    };
    assert!(read(chats.reader.clone()).await.is_ok());
    assert!(read(chats.writer.clone()).await.is_err());
}
