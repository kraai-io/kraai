use super::super::*;
use super::common::{cleanup_dir, open_persistence, test_manager};
use super::file_context::{
    Build, assert_extends, build_with, file_contexts, open, say, send_with, texts,
};
use crate::context_state::InstructionSection;

fn section(key: &'static str, text: &str) -> InstructionSection {
    InstructionSection {
        key,
        label: format!("The {key} section"),
        text: text.into(),
    }
}

/// Sections in their fixed precedence order.
fn sections(context: &str, commands: &str, rules: &str) -> Vec<InstructionSection> {
    vec![
        section("execution-context", context),
        section("commands", commands),
        section("workspace-agents-md", rules),
    ]
}

/// Leaves the current sections in the order commands, rules, context, with superseded
/// versions, withdrawals and file updates between them.
async fn scrambled_history(manager: &AgentManager, session: &SessionId, root: &Path) {
    let (busy, stable, closed) = (
        root.join("busy.txt"),
        root.join("stable.txt"),
        root.join("closed.txt"),
    );
    for (path, text) in [
        (&busy, "busy v0\n"),
        (&stable, "stable\n"),
        (&closed, "closed\n"),
    ] {
        tokio::fs::write(path, text).await.unwrap();
    }
    let send = |instructions| async move {
        send_with(
            manager,
            session,
            Build {
                instructions,
                ..Build::default()
            },
        )
        .await;
    };
    say(manager, session, ChatRole::User, "first").await;
    open(manager, session, &busy).await;
    open(manager, session, &closed).await;
    send(vec![section("workspace-agents-md", "rules v1")]).await;
    for (version, instructions) in [
        (1, sections("context v1", "commands v1", "rules v2")),
        (2, sections("context v2", "commands v1", "rules v2")),
    ] {
        say(manager, session, ChatRole::Assistant, "work").await;
        say(manager, session, ChatRole::User, "next").await;
        tokio::fs::write(&busy, format!("busy v{version}\n"))
            .await
            .unwrap();
        if version == 1 {
            open(manager, session, &stable).await;
        } else {
            tokio::fs::remove_file(&closed).await.unwrap();
        }
        send(instructions).await;
    }
    say(manager, session, ChatRole::Assistant, "work").await;
    say(manager, session, ChatRole::User, "last").await;
}

fn final_build() -> Build<'static> {
    Build {
        instructions: sections("context v2", "commands v1", "rules v2"),
        ..Build::default()
    }
}

#[tokio::test]
async fn compaction_and_a_cold_rebuild_order_managed_context_the_same_way() {
    let (manager, root) = test_manager().await;
    let compacted_session = manager.create_session().await.unwrap();
    let rebuilt_session = manager.create_session().await.unwrap();
    scrambled_history(&manager, &compacted_session, &root).await;
    scrambled_history(&manager, &rebuilt_session, &root).await;
    let stored = manager
        .context_state_store
        .load(&compacted_session)
        .await
        .unwrap();
    let current: Vec<_> = stored
        .entries
        .iter()
        .filter(|entry| {
            entry.state == kraai_persistence::ContextEntryState::Current
                && matches!(
                    entry.source,
                    kraai_persistence::ContextSource::Instruction { .. }
                )
        })
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(current, ["commands v1", "rules v2", "context v2"]);

    let prepared = build_with(&manager, &compacted_session, final_build()).await;
    let providers = manager.cloned_provider_manager();
    let outcome = prepared
        .compaction
        .expect("a conversation can be compacted")
        .run(
            &prepared.request,
            &providers,
            &ProviderId::new("mock"),
            &ModelId::new("mock-model"),
        )
        .await
        .unwrap();
    let saved = outcome
        .saved
        .as_ref()
        .expect("compaction saved its entries");
    manager
        .record_request_sent(
            &compacted_session,
            &ProviderId::new("mock"),
            &ModelId::new("mock-model"),
            Some(saved),
            &outcome.request,
        )
        .await;
    let rebuilt = send_with(
        &manager,
        &rebuilt_session,
        Build {
            prefix: "new instructions",
            ..final_build()
        },
    )
    .await;

    for request in [&outcome.request, &rebuilt] {
        let shown = file_contexts(request);
        assert_eq!(
            shown.get(..3),
            Some(
                ["context v2", "commands v1", "rules v2"]
                    .map(String::from)
                    .as_slice()
            )
        );
        let files: Vec<_> = shown.iter().skip(3).collect();
        assert_eq!(files.len(), 2, "{shown:#?}");
        assert!(files[0].starts_with("Opened file: ") && files[0].contains("1|stable"));
        assert!(files[1].starts_with("Opened file: ") && files[1].contains("1|busy v2"));
        assert!(shown.iter().all(|text| {
            !text.contains("replaces")
                && !text.contains("outdated")
                && !text.contains("no longer")
                && !text.contains("closed")
        }));
    }
    assert_eq!(file_contexts(&outcome.request), file_contexts(&rebuilt));
    let saved: Vec<_> = manager
        .context_state_store
        .load(&compacted_session)
        .await
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| entry.text)
        .collect();
    assert_eq!(saved, file_contexts(&outcome.request));

    say(&manager, &compacted_session, ChatRole::User, "continue").await;
    let providers = manager.cloned_provider_manager();
    drop(manager);
    let manager = AgentManager::new(
        providers,
        root.clone(),
        open_persistence(&root).await,
        root.clone(),
    );
    let replayed = send_with(&manager, &compacted_session, final_build()).await;
    assert_extends(&replayed, &outcome.request);
    assert_eq!(
        texts(&replayed).last().map(String::as_str),
        Some("continue")
    );
    say(&manager, &compacted_session, ChatRole::Assistant, "work").await;
    say(&manager, &compacted_session, ChatRole::User, "again").await;
    let next = send_with(&manager, &compacted_session, final_build()).await;
    assert_extends(&next, &replayed);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn compaction_keeps_unseen_close_notices_and_drops_withdrawals_of_what_it_removed() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let (shown, never_shown) = (root.join("shown.txt"), root.join("never-shown.txt"));
    tokio::fs::write(&shown, "shown contents\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &shown).await;
    let sent = send_with(&manager, &session, Build::default()).await;
    super::measured_input::reply(&manager, &session, &sent).await;
    say(&manager, &session, ChatRole::User, "next").await;
    tokio::fs::remove_file(&shown).await.unwrap();
    open(&manager, &session, &never_shown).await;
    let prepared = build_with(
        &manager,
        &session,
        Build {
            max_context: Some(1),
            ..Build::default()
        },
    )
    .await;
    assert!(prepared.compact_first);
    let notice = file_contexts(&prepared.request)
        .into_iter()
        .find(|text| {
            text.ends_with("never-shown.txt was automatically closed because it no longer exists.")
        })
        .expect("the request tells the model the file was closed");
    let notice = notice.as_str();
    let providers = manager.cloned_provider_manager();
    let outcome = prepared
        .compaction
        .expect("a conversation can be compacted")
        .run(
            &prepared.request,
            &providers,
            &ProviderId::new("mock"),
            &ModelId::new("mock-model"),
        )
        .await
        .unwrap();
    assert_eq!(file_contexts(&outcome.request), [notice]);
    assert!(matches!(
        outcome.request.messages.last(),
        Some(ConversationItem::FileContext { text }) if text == notice
    ));
    manager
        .record_request_sent(
            &session,
            &ProviderId::new("mock"),
            &ModelId::new("mock-model"),
            Some(
                outcome
                    .saved
                    .as_ref()
                    .expect("compaction saved its entries"),
            ),
            &outcome.request,
        )
        .await;
    let replayed = send_with(&manager, &session, Build::default()).await;
    assert_eq!(replayed.messages, outcome.request.messages);
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "again").await;
    let next = send_with(&manager, &session, Build::default()).await;
    assert_extends(&next, &replayed);
    assert_eq!(file_contexts(&next), [notice]);
    cleanup_dir(root).await;
}
