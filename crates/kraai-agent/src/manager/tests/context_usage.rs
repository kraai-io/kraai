use super::super::*;
use super::common::{cleanup_dir, test_manager};
use super::file_context::{Build, assert_extends, build_with, file_contexts, say, send_with};

const LIMIT: usize = 10_000;

fn limited(prefix: &str) -> Build<'_> {
    Build {
        prefix,
        max_context: Some(LIMIT),
        ..Build::default()
    }
}

fn notice(request: &ProviderRequest) -> String {
    let last = request.messages.len() - 1;
    let used: usize = request
        .messages
        .iter()
        .take(last)
        .map(kraai_provider_core::RequestItem::estimated_tokens)
        .sum();
    format!(
        "Context: {used} tokens used, {} left before earlier messages are summarized.",
        LIMIT - used
    )
}

#[tokio::test]
async fn each_request_ends_with_its_own_usage_and_keeps_the_sent_prefix() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    let first = send_with(&manager, &session, limited("instructions")).await;
    assert_eq!(file_contexts(&first), [notice(&first)]);

    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "next").await;
    let second = send_with(&manager, &session, limited("instructions")).await;
    assert_extends(&second, &first);
    assert_eq!(file_contexts(&second), [notice(&first), notice(&second)]);
    assert_ne!(notice(&first), notice(&second));
    cleanup_dir(root).await;
}

#[tokio::test]
async fn usage_the_provider_never_received_is_replaced() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    build_with(&manager, &session, limited("instructions")).await;
    say(&manager, &session, ChatRole::User, "again").await;
    let sent = send_with(&manager, &session, limited("instructions")).await;
    assert_eq!(file_contexts(&sent), [notice(&sent)]);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn a_rebuild_drops_earlier_usage() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    for text in ["first", "second"] {
        say(&manager, &session, ChatRole::User, text).await;
        send_with(&manager, &session, limited("instructions")).await;
        say(&manager, &session, ChatRole::Assistant, "work").await;
    }
    say(&manager, &session, ChatRole::User, "last").await;
    let rebuilt = send_with(&manager, &session, limited("new instructions")).await;
    assert_eq!(file_contexts(&rebuilt), [notice(&rebuilt)]);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn usage_is_left_out_without_a_limit_and_once_compaction_is_due() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    for max_context in [None, Some(1)] {
        let built = build_with(
            &manager,
            &session,
            Build {
                max_context,
                ..Build::default()
            },
        )
        .await;
        assert_eq!(built.compact_first, max_context.is_some());
        assert!(file_contexts(&built.request).is_empty());
    }
    cleanup_dir(root).await;
}
