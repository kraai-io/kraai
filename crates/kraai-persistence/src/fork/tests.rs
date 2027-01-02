use std::collections::HashSet;
use std::path::PathBuf;

use kraai_types::{
    AssistantItem, AssistantPhase, ContextStateMutation, ConversationItem, Message,
    MessageGeneration, MessageId, MessageStatus, ModelId, OpenFileScope, ProviderId, RequestUsage,
    SessionId, TokenUsage,
};

use super::ForkRequest;
use crate::{
    CompactionCheckpoint, ContextEntry, ContextEntryState, ContextRefresh, ContextSource,
    DroppedRead, ModelLayout, NewMessage, Persistence, RequestLayout, SessionMeta, SessionStore,
    next_id,
};

fn id(session: &str) -> SessionId {
    SessionId::new(session)
}

fn checkpoint(boundary: &MessageId, summary: &str) -> CompactionCheckpoint {
    CompactionCheckpoint {
        covered_through: boundary.clone(),
        superseded_usage: Vec::new(),
        context_tokens: None,
        max_context: None,
        previous_boundary: None,
        replacement: vec![ConversationItem::User {
            content: summary.into(),
        }],
        model_id: ModelId::new("model"),
        provider_id: ProviderId::new("provider"),
        prompt_version: 1,
        usage: None,
    }
}

async fn append(persistence: &Persistence, session: &str) -> color_eyre::Result<Vec<Message>> {
    let reply = NewMessage {
        id: MessageId::new(next_id()),
        content: ConversationItem::Assistant {
            items: vec![AssistantItem::Text {
                phase: AssistantPhase::FinalAnswer,
                text: "reply".into(),
            }],
        },
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation: Some(MessageGeneration {
            provider_id: ProviderId::new("provider"),
            model_id: ModelId::new("model"),
            options: Default::default(),
            max_context: Some(100),
            usage: Some(TokenUsage::default()),
            dropped_reasoning: Vec::new(),
            request_digest: None,
        }),
    };
    let user = NewMessage {
        id: MessageId::new(next_id()),
        content: ConversationItem::User {
            content: "prompt".into(),
        },
        generation: None,
        ..reply.clone()
    };
    let session = id(session);
    let tip = persistence
        .sessions()
        .get(&session)
        .await?
        .and_then(|session| session.tip_id);
    let messages = persistence
        .conversations()
        .append_messages(&session, tip.as_ref(), vec![user, reply], None, None)
        .await?
        .messages;
    let request = RequestUsage {
        message_id: messages[1].id.clone(),
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new("model"),
        started_at: 1,
        subscription: true,
        unpriced_attempts: 0,
        usage: Some(TokenUsage::default()),
    };
    persistence.usage().save(&session, &request).await?;
    Ok(messages)
}

async fn fork(
    persistence: &Persistence,
    source: &str,
    fork: &str,
) -> color_eyre::Result<SessionMeta> {
    persistence
        .sessions()
        .fork(ForkRequest {
            source: id(source),
            id: id(fork),
            workspace_dir: PathBuf::from("/fork"),
            created_at: 7,
        })
        .await
}

async fn history(persistence: &Persistence, session: &str) -> HashSet<MessageId> {
    let snapshot = persistence
        .messages()
        .read_conversation(&id(session), usize::MAX)
        .await
        .unwrap()
        .unwrap();
    snapshot.history.into_keys().collect()
}

async fn requests(persistence: &Persistence, session: &str) -> HashSet<MessageId> {
    let requests = persistence.usage().load(&id(session)).await.unwrap();
    assert!(requests.values().all(|request| request.subscription));
    requests.into_keys().collect()
}

async fn chat(directory: &tempfile::TempDir) -> (Persistence, Vec<Message>) {
    let persistence = Persistence::open(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&crate::tests::session("chat"))
        .await
        .unwrap();
    let mut messages = append(&persistence, "chat").await.unwrap();
    messages.extend(append(&persistence, "chat").await.unwrap());
    (persistence, messages)
}

fn ids(messages: &[Message]) -> HashSet<MessageId> {
    messages.iter().map(|message| message.id.clone()).collect()
}

#[tokio::test]
async fn a_fork_starts_with_the_history_context_and_usage_of_its_source() {
    let directory = tempfile::tempdir().unwrap();
    let (persistence, messages) = chat(&directory).await;
    let undone = append(&persistence, "chat").await.unwrap();
    let mut chat = persistence
        .sessions()
        .get(&id("chat"))
        .await
        .unwrap()
        .unwrap();
    chat.tip_id = Some(messages[3].id.clone());
    chat.title = Some("title".into());
    persistence.sessions().save(&chat).await.unwrap();
    let context = persistence.context();
    context
        .append_runtime(
            &id("chat"),
            "test",
            vec![ContextStateMutation::OpenFile {
                path: PathBuf::from("/file"),
                scope: OpenFileScope::Host,
            }],
        )
        .await
        .unwrap();
    let generation = context.load(&id("chat")).await.unwrap().generation;
    let saved = context
        .save_refresh(
            &id("chat"),
            generation,
            ContextRefresh {
                entries: vec![ContextEntry {
                    id: None,
                    anchor: Some(messages[3].id.clone()),
                    source: ContextSource::Usage,
                    state: ContextEntryState::Current,
                    text: "entry text".into(),
                    changes: 0,
                    changed_at: 0,
                    added: false,
                }],
                sequence: 3,
                dropped: vec![DroppedRead {
                    message: messages[1].id.clone(),
                    stdout_digest: "digest".into(),
                    lines: Vec::new(),
                }],
                ..Default::default()
            },
            &HashSet::new(),
        )
        .await
        .unwrap()
        .unwrap();
    let layout = ModelLayout {
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new("model"),
        layout: RequestLayout {
            latest: messages[3].id.clone(),
            items: vec![1, 2],
            estimated_tokens: 10,
            observed: false,
            sent_at: None,
        },
    };
    assert!(
        context
            .record_sent(&id("chat"), saved.generation, layout)
            .await
            .unwrap()
    );
    let summary = checkpoint(&messages[1].id, "summary");
    persistence
        .compactions()
        .save(&id("chat"), &summary)
        .await
        .unwrap();

    let forked = fork(&persistence, "chat", "fork").await.unwrap();

    assert_eq!(forked.tip_id, chat.tip_id);
    assert_eq!(forked.title, chat.title);
    assert_eq!(forked.workspace_dir, PathBuf::from("/fork"));
    assert_eq!((forked.created_at, forked.updated_at), (7, 7));
    assert_eq!(history(&persistence, "fork").await, ids(&messages));
    let (source, copy) = (
        context.load(&id("chat")).await.unwrap(),
        context.load(&id("fork")).await.unwrap(),
    );
    assert_eq!(copy.entries.len(), 1);
    assert_eq!(copy.dropped.len(), 1);
    assert_eq!(copy.open_files().len(), 1);
    assert_eq!(format!("{copy:?}"), format!("{source:?}"));
    assert_eq!(
        persistence
            .compactions()
            .get(&id("fork"), &messages[1].id)
            .await
            .unwrap(),
        Some(summary)
    );
    assert_eq!(
        requests(&persistence, "fork").await,
        HashSet::from([messages[1].id.clone(), messages[3].id.clone()])
    );
    assert!(requests(&persistence, "chat").await.contains(&undone[1].id));
}

#[tokio::test]
async fn forks_of_forks_share_the_prompt_cache_of_the_first_session() {
    let directory = tempfile::tempdir().unwrap();
    let (persistence, messages) = chat(&directory).await;
    let first = fork(&persistence, "chat", "first").await.unwrap();
    let own = append(&persistence, "first").await.unwrap();
    let second = fork(&persistence, "first", "second").await.unwrap();

    assert_eq!(first.prompt_cache_key(), "chat");
    assert_eq!(second.prompt_cache_key(), "chat");
    assert_eq!(second.forked_from, [id("chat"), id("first")]);
    assert_eq!(
        requests(&persistence, "second").await,
        HashSet::from([
            messages[1].id.clone(),
            messages[3].id.clone(),
            own[1].id.clone()
        ])
    );
}

#[tokio::test]
async fn a_fork_and_its_source_run_and_compact_separately_in_two_processes() {
    let directory = tempfile::tempdir().unwrap();
    let (a, messages) = chat(&directory).await;
    let b = Persistence::open(directory.path()).await.unwrap();
    fork(&b, "chat", "fork").await.unwrap();
    a.sessions().claim_turn(&id("chat")).await.unwrap();
    b.sessions().claim_turn(&id("fork")).await.unwrap();

    append(&a, "chat").await.unwrap();
    append(&b, "fork").await.unwrap();
    let boundary = &messages[3].id;
    let summary = checkpoint(boundary, "fork summary");
    b.compactions().save(&id("fork"), &summary).await.unwrap();

    assert_eq!(
        a.compactions().get(&id("chat"), boundary).await.unwrap(),
        None
    );
    let other = checkpoint(boundary, "chat summary");
    a.compactions().save(&id("chat"), &other).await.unwrap();
    assert_eq!(
        b.compactions().get(&id("fork"), boundary).await.unwrap(),
        Some(summary)
    );
}

#[tokio::test]
async fn deleting_either_session_keeps_what_the_other_needs() {
    for (deleted, kept) in [("chat", "fork"), ("fork", "chat")] {
        let directory = tempfile::tempdir().unwrap();
        let (persistence, messages) = chat(&directory).await;
        let summary = checkpoint(&messages[1].id, "summary");
        persistence
            .compactions()
            .save(&id("chat"), &summary)
            .await
            .unwrap();
        fork(&persistence, "chat", "fork").await.unwrap();
        append(&persistence, deleted).await.unwrap();

        persistence.sessions().delete(&id(deleted)).await.unwrap();

        assert_eq!(history(&persistence, kept).await, ids(&messages));
        assert_eq!(
            persistence.messages().list_ids().await.unwrap(),
            ids(&messages)
        );
        assert_eq!(requests(&persistence, kept).await.len(), 2);
        assert!(requests(&persistence, deleted).await.is_empty());
        let compactions = persistence.compactions();
        assert_eq!(
            compactions.get(&id(kept), &messages[1].id).await.unwrap(),
            Some(summary)
        );
        assert_eq!(
            compactions
                .get(&id(deleted), &messages[1].id)
                .await
                .unwrap(),
            None
        );
    }
}

#[tokio::test]
async fn a_running_session_cannot_be_forked() {
    let directory = tempfile::tempdir().unwrap();
    let (owner, _) = chat(&directory).await;
    let other = Persistence::open(directory.path()).await.unwrap();
    owner.sessions().claim_turn(&id("chat")).await.unwrap();

    for persistence in [&owner, &other] {
        let error = fork(persistence, "chat", "fork").await.unwrap_err();
        assert!(error.to_string().contains("while a turn is running"));
    }
    assert!(other.sessions().get(&id("fork")).await.unwrap().is_none());

    owner.sessions().release_turn(&id("chat")).await.unwrap();
    fork(&other, "chat", "fork").await.unwrap();
}

#[tokio::test]
async fn a_session_is_abandoned_once_it_and_its_forks_are_deleted() {
    let directory = tempfile::tempdir().unwrap();
    let (persistence, _) = chat(&directory).await;
    fork(&persistence, "chat", "first").await.unwrap();
    fork(&persistence, "first", "second").await.unwrap();
    let sessions = persistence.sessions();
    let all = || vec![id("chat"), id("first"), id("second")];
    for (deleted, abandoned) in [
        ("first", vec![]),
        ("chat", vec![]),
        ("second", vec!["chat", "first", "second"]),
    ] {
        sessions.delete(&id(deleted)).await.unwrap();
        let abandoned: Vec<_> = abandoned.into_iter().map(id).collect();
        assert_eq!(sessions.abandoned(all()).await.unwrap(), abandoned);
    }
}

#[tokio::test]
async fn a_fork_keeps_reporting_its_usage_after_its_source_is_deleted() {
    let directory = tempfile::tempdir().unwrap();
    let (persistence, messages) = chat(&directory).await;
    fork(&persistence, "chat", "fork").await.unwrap();
    persistence.sessions().delete(&id("chat")).await.unwrap();

    for _ in 0..2 {
        let snapshot = persistence
            .messages()
            .read_conversation(&id("fork"), 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            snapshot.requests.keys().collect::<Vec<_>>(),
            [&messages[1].id, &messages[3].id]
        );
        assert!(
            snapshot
                .requests
                .values()
                .all(|request| request.subscription)
        );
    }
}
