use super::*;

fn entry(
    anchor: Option<&str>,
    source: ContextSource,
    state: ContextEntryState,
    text: &str,
) -> ContextEntry {
    ContextEntry {
        id: None,
        anchor: anchor.map(MessageId::new),
        source,
        state,
        text: text.into(),
        changes: 0,
        changed_at: 0,
        added: false,
    }
}

fn path(path: &str) -> ContextSource {
    ContextSource::File {
        path: path.into(),
        opened_event: "opened".into(),
    }
}

fn section(key: &str) -> ContextSource {
    ContextSource::Instruction {
        key: key.into(),
        label: format!("{key} label"),
    }
}

#[test]
fn assembly_places_entries_after_their_anchors_with_notices_for_what_they_replace() {
    let user = ConversationItem::User {
        content: "request".into(),
    };
    let pinned_user = ConversationItem::User {
        content: "pinned".into(),
    };
    let reply = ConversationItem::Assistant {
        items: vec![AssistantItem::Text {
            phase: AssistantPhase::FinalAnswer,
            text: "reply".into(),
        }],
    };
    let replacement = ConversationItem::Assistant {
        items: vec![AssistantItem::Text {
            phase: AssistantPhase::FinalAnswer,
            text: "earlier summary".into(),
        }],
    };
    let previous = CompactionCheckpoint {
        covered_through: MessageId::new("old"),
        superseded_usage: Vec::new(),
        context_tokens: None,
        max_context: None,
        previous_boundary: None,
        replacement: vec![replacement.clone()],
        provider_id: ProviderId::new("test"),
        model_id: ModelId::new("model"),
        prompt_version: 1,
        usage: None,
    };
    use ContextEntryState::{Current, Notice, Superseded, Withdrawal};
    let entries = [
        entry(None, section("agents"), Superseded, "top rules"),
        entry(None, path("a.rs"), Superseded, "a v1"),
        entry(Some("user"), path("a.rs"), Current, "a v2"),
        entry(Some("user"), section("agents"), Current, "new rules"),
        ContextEntry {
            added: true,
            ..entry(Some("user"), section("skills"), Current, "skills")
        },
        entry(Some("user"), path("b.rs"), Withdrawal, "b.rs was closed"),
        entry(
            Some("reply"),
            path("c.rs"),
            Notice,
            "c.rs was automatically closed",
        ),
        entry(Some("reply"), path("a.rs"), Withdrawal, "a.rs was closed"),
    ];
    let file = |text: &str| ConversationItem::FileContext { text: text.into() };
    let assembled = assemble(
        &AssemblyBase {
            prefix: "instructions",
            previous: Some(&previous),
            pinned_user: Some(&pinned_user),
            tool: None,
            options: &Default::default(),
            image_limits: ImageLimits::OPENAI,
        },
        &entries,
        &[
            message("user", user.clone()),
            message("reply", reply.clone()),
        ],
        &[],
    );
    assert_eq!(
        assembled.request.messages,
        vec![
            ConversationItem::System {
                text: "instructions".into(),
            },
            pinned_user,
            replacement,
            file("top rules"),
            file("a v1"),
            user,
            file(&format!(
                "a v2\n{}",
                crate::context_state::render::FILE_REPLACED
            )),
            file("agents label changed; this version replaces the earlier one.\n\nnew rules"),
            file("skills label was added.\n\nskills"),
            reply,
            file("c.rs was automatically closed"),
            file("a.rs was closed"),
        ],
    );
    assert_eq!(assembled.leading, 3);
    assert_eq!(assembled.indices, [5, 9]);
    assert_eq!(
        assembled.slots,
        [
            None,
            None,
            None,
            Some(0),
            Some(1),
            None,
            Some(2),
            Some(3),
            Some(4),
            None,
            Some(6),
            Some(7)
        ]
    );
}

#[tokio::test]
async fn missing_boundary_fails_before_requesting_compaction() {
    let (mut context, providers, requests, root) = fixture(false, Vec::new(), false);
    context.tail_start = 0;
    let error = context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .err()
        .expect("missing boundary should fail");
    assert!(error.to_string() == "Missing compaction boundary");
    assert!(requests.lock().unwrap().is_empty());
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn compaction_preserves_current_and_previous_boundaries() {
    let (mut context, providers, _, root) = fixture(
        false,
        vec![ProviderStreamEvent::TextDelta {
            item_id: "summary".into(),
            phase: AssistantPhase::FinalAnswer,
            delta: "Continue the task".into(),
        }],
        false,
    );
    let previous = MessageId::new("previous");
    context.previous_boundary = Some(previous.clone());
    context
        .run(&providers, &ProviderId::new("test"), &ModelId::new("model"))
        .await
        .unwrap();
    let saved = context
        .store
        .get(&SessionId::new("session"), &MessageId::new("result"))
        .await
        .unwrap()
        .expect("missing compaction checkpoint");
    assert!(saved.covered_through == MessageId::new("result"));
    assert!(saved.previous_boundary.as_ref() == Some(&previous));
    tokio::fs::remove_dir_all(root).await.unwrap();
}
