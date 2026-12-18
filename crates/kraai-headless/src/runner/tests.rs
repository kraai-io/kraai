use super::*;

#[test]
fn transcript_separates_items_but_not_their_deltas() {
    let mut transcript = Transcript::default();
    let mut output = Vec::new();
    let text = |text: &str| AssistantItem::Text {
        phase: kraai_types::AssistantPhase::FinalAnswer,
        text: text.into(),
    };
    transcript
        .item(&mut output, "m", 0, &text("Looking"))
        .unwrap();
    transcript.text(&mut output, "m", 0, " closer.").unwrap();
    transcript
        .item(
            &mut output,
            "m",
            1,
            &AssistantItem::ScriptCall(ScriptCall {
                call_id: kraai_types::ToolCallId::new("call"),
                name: "kraai_nushell".into(),
                input: "ls".into(),
                arguments_error: None,
                rewrite: None,
            }),
        )
        .unwrap();
    transcript
        .item(&mut output, "n", 0, &text("Done."))
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output),
        "Looking closer.\n\n```nu\nls\n```\nDone."
    );
}

#[test]
fn the_transcript_follows_parent_links_rather_than_id_order() {
    let message = |id: &str, parent: Option<&str>| {
        let id = MessageId::new(id);
        let message = Message {
            id: id.clone(),
            parent_id: parent.map(MessageId::new),
            content: ConversationItem::System {
                text: id.to_string(),
            },
            status: kraai_types::MessageStatus::Complete,
            agent_profile_id: None,
            generation: None,
        };
        (id, message)
    };
    let history = BTreeMap::from([
        message("a", Some("c")),
        message("b", None),
        message("c", Some("b")),
    ]);
    let order: Vec<_> = conversation_order(history)
        .into_iter()
        .map(|message| message.id.to_string())
        .collect();
    assert_eq!(order, ["b", "c", "a"]);
}
