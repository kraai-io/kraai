use super::super::*;
use super::common::{cleanup_dir, test_manager};
use super::file_context::{Build, build_with, open, say, submit};

const REPORTED: usize = 50_000;

/// Adds a reply that reports `REPORTED` input tokens for `answered`.
pub(super) async fn reply(manager: &AgentManager, session: &SessionId, answered: &ProviderRequest) {
    reply_with(manager, session, answered, REPORTED).await;
}

async fn reply_with(
    manager: &AgentManager,
    session: &SessionId,
    answered: &ProviderRequest,
    input_tokens: usize,
) {
    let id = say(manager, session, ChatRole::Assistant, "work").await;
    let mut message = manager.message_store.get(&id).await.unwrap().unwrap();
    message.generation = Some(MessageGeneration {
        options: Default::default(),
        provider_id: ProviderId::new("mock"),
        model_id: ModelId::new("mock-model"),
        max_context: None,
        usage: Some(TokenUsage {
            input_tokens,
            ..TokenUsage::default()
        }),
        dropped_reasoning: Vec::new(),
        request_digest: Some(crate::context_plan::request_digest(
            &crate::context_plan::request_hashes(answered),
        )),
    });
    manager.message_store.save(&message).await.unwrap();
}

fn shown(request: &ProviderRequest, text: &str) -> usize {
    request
        .messages
        .iter()
        .find(|item| item.display_text().contains(text))
        .map(kraai_provider_core::RequestItem::estimated_tokens)
        .unwrap_or_else(|| panic!("{text} is not in the request"))
}

fn pressured(compaction_point: usize) -> Build<'static> {
    Build {
        max_context: Some(compaction_point),
        ..Build::default()
    }
}

/// The measured size of a request whose earlier snapshots cleanup removes or moves past the
/// measured reply counts them once, at their estimate after the reply, and later builds keep
/// that correction.
async fn cleanup_before_the_measured_reply_corrects_the_reported_size(relocated: bool) {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let (changed, stable) = (root.join("changed.txt"), root.join("stable.txt"));
    tokio::fs::write(&changed, "changed v1 ".repeat(4_000))
        .await
        .unwrap();
    tokio::fs::write(&stable, "stable\n".repeat(400))
        .await
        .unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    let first = build_with(&manager, &session, Build::default()).await;
    submit(&manager, &session, "mock-model", &first).await;
    open(&manager, &session, &changed).await;
    if relocated {
        open(&manager, &session, &stable).await;
    }
    let measured = build_with(&manager, &session, Build::default()).await;
    submit(&manager, &session, "mock-model", &measured).await;
    let removed = shown(&measured.request, "changed v1");
    reply(&manager, &session, &measured.request).await;
    say(&manager, &session, ChatRole::User, "next").await;
    tokio::fs::write(&changed, "changed v2").await.unwrap();

    let appended = build_with(&manager, &session, Build::default()).await;
    assert_eq!(
        appended.request.measured.map(|measured| measured.tokens),
        Some(REPORTED)
    );
    let projected = appended.request.input_tokens();
    assert!(
        appended
            .request
            .messages
            .starts_with(&measured.request.messages)
    );

    let cleaned = build_with(&manager, &session, pressured(projected)).await;
    assert!(!cleaned.compact_first);
    assert!(
        !cleaned
            .request
            .messages
            .iter()
            .any(|item| item.display_text().contains("changed v1"))
    );
    let reply_item = cleaned
        .request
        .messages
        .iter()
        .position(|item| matches!(&**item, ConversationItem::Assistant { .. }))
        .unwrap();
    if relocated {
        assert!(
            cleaned
                .request
                .messages
                .iter()
                .skip(reply_item)
                .any(|item| item.display_text().contains("1|stable"))
        );
    }
    let moved = if relocated {
        shown(&measured.request, "1|stable")
    } else {
        0
    };
    let after_reply: usize = cleaned
        .request
        .messages
        .iter()
        .skip(reply_item + 1)
        .map(kraai_provider_core::RequestItem::estimated_tokens)
        .sum();
    let corrected = REPORTED - removed - moved + after_reply;
    assert_eq!(cleaned.request.input_tokens(), corrected);
    assert!(corrected < projected);
    let compaction = cleaned.compaction.as_ref().unwrap();
    assert_eq!(
        compaction.measured_through,
        [Some(REPORTED - removed - moved), None, None]
    );

    submit(&manager, &session, "mock-model", &cleaned).await;
    let later = build_with(&manager, &session, Build::default()).await;
    assert_eq!(later.request.messages, cleaned.request.messages);
    assert_eq!(later.request.input_tokens(), corrected);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn removing_a_measured_snapshot_takes_it_out_of_the_reported_size() {
    cleanup_before_the_measured_reply_corrects_the_reported_size(false).await;
}

#[tokio::test]
async fn moving_a_measured_snapshot_past_the_reply_counts_it_once() {
    cleanup_before_the_measured_reply_corrects_the_reported_size(true).await;
}

fn measured_through(built: &model_context::ModelContext) -> Vec<Option<usize>> {
    built
        .compaction
        .as_ref()
        .expect("a compactable history")
        .measured_through
        .clone()
}

/// With no layout recorded, as when recording one failed, the earlier replies still measured
/// exactly what the request repeats before them.
#[tokio::test]
async fn measurements_of_a_repeated_prefix_survive_without_a_recorded_layout() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    let first = build_with(&manager, &session, Build::default()).await;
    reply_with(&manager, &session, &first.request, 1_000).await;
    say(&manager, &session, ChatRole::User, "second").await;
    let second = build_with(&manager, &session, Build::default()).await;
    reply_with(&manager, &session, &second.request, 2_000).await;
    say(&manager, &session, ChatRole::User, "third").await;

    let third = build_with(&manager, &session, Build::default()).await;
    let document = manager.context_state_store.load(&session).await.unwrap();
    assert!(document.layouts.0.is_empty());
    assert_eq!(
        measured_through(&third),
        [Some(1_000), None, Some(2_000), None, None]
    );
    assert_eq!(
        third.request.measured.map(|measured| measured.tokens),
        Some(2_000)
    );
    cleanup_dir(root).await;
}

/// Replies measured before a cleanup rewrote what came before them never count again, even
/// once a later request repeats the cleaned up layout.
#[tokio::test]
async fn measurements_of_what_an_earlier_cleanup_rewrote_stay_dropped() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let changed = root.join("changed.txt");
    tokio::fs::write(&changed, "changed v1 ".repeat(4_000))
        .await
        .unwrap();
    open(&manager, &session, &changed).await;
    say(&manager, &session, ChatRole::User, "first").await;
    let first = build_with(&manager, &session, Build::default()).await;
    submit(&manager, &session, "mock-model", &first).await;
    reply_with(&manager, &session, &first.request, 1_000).await;
    say(&manager, &session, ChatRole::User, "second").await;
    let second = build_with(&manager, &session, Build::default()).await;
    submit(&manager, &session, "mock-model", &second).await;
    reply_with(&manager, &session, &second.request, 2_000).await;
    tokio::fs::write(&changed, "changed v2").await.unwrap();
    say(&manager, &session, ChatRole::User, "third").await;
    let appended = build_with(&manager, &session, Build::default()).await;
    let cleaned = build_with(
        &manager,
        &session,
        pressured(appended.request.input_tokens()),
    )
    .await;
    assert!(
        !cleaned
            .request
            .messages
            .iter()
            .any(|item| item.display_text().contains("changed v1"))
    );
    assert_eq!(measured_through(&cleaned)[0], None);
    submit(&manager, &session, "mock-model", &cleaned).await;
    reply_with(&manager, &session, &cleaned.request, 3_000).await;
    say(&manager, &session, ChatRole::User, "fourth").await;

    let later = build_with(&manager, &session, Build::default()).await;
    assert!(
        later
            .request
            .messages
            .starts_with(&cleaned.request.messages)
    );
    assert_eq!(
        measured_through(&later),
        [None, None, None, None, Some(3_000), None, None]
    );
    cleanup_dir(root).await;
}
