use super::super::*;
use super::common::{FEW_IMAGES, cleanup_dir, test_manager};
use super::file_context::{Build, assert_extends, open, say, send_with, texts};
use super::model_switches::{read_result, replace};
use kraai_types::{ContentPart, MessageContent};

const LEFT_OUT: &str = "left out because the file was open";

async fn show_image(manager: &AgentManager, session: &SessionId, index: usize) {
    let id = say(manager, session, ChatRole::User, "image").await;
    let image = kraai_execution_types::ImageAttachment {
        id: format!("{index:064x}"),
        mime_type: "image/png".into(),
        width: 1,
        height: 1,
        byte_length: 1,
    };
    let content = MessageContent(vec![ContentPart::Image { image }]);
    replace(manager, &id, ConversationItem::User { content }, None).await;
}

async fn send(manager: &AgentManager, session: &SessionId) -> ProviderRequest {
    let build = Build {
        model: FEW_IMAGES,
        ..Build::default()
    };
    send_with(manager, session, build).await
}

fn images(request: &ProviderRequest) -> usize {
    request
        .messages
        .iter()
        .map(|item| {
            if let ConversationItem::User { content } = &**item {
                content.images().count()
            } else {
                0
            }
        })
        .sum()
}

async fn think(manager: &AgentManager, session: &SessionId) {
    let reply = say(manager, session, ChatRole::Assistant, "work").await;
    let reasoning = ConversationItem::Assistant {
        items: vec![AssistantItem::Reasoning {
            provider_id: ProviderId::new("mock"),
            provider_type: "mock".into(),
            payload: serde_json::json!({"encrypted_content": "e"}),
        }],
    };
    replace(manager, &reply, reasoning, Some(FEW_IMAGES)).await;
}

#[tokio::test]
async fn leaving_out_images_also_drops_reads_after_them_that_reasoning_kept() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("lib.rs");
    let source: String = (0..40)
        .map(|line| format!("fn compute_{line}() -> usize {{ {line} * 1000 }}\n"))
        .collect();
    tokio::fs::write(&path, &source).await.unwrap();
    for index in 0..4 {
        show_image(&manager, &session, index).await;
    }
    let read = say(&manager, &session, ChatRole::User, "read").await;
    replace(&manager, &read, read_result(&source), None).await;
    open(&manager, &session, &path).await;
    think(&manager, &session).await;
    say(&manager, &session, ChatRole::User, "next").await;

    let full = send(&manager, &session).await;
    assert_eq!(images(&full), 4);
    assert!(!texts(&full).join("\n").contains(LEFT_OUT));

    show_image(&manager, &session, 4).await;
    let trimmed = send(&manager, &session).await;
    assert_eq!(images(&trimmed), 3);
    assert!(texts(&trimmed).join("\n").contains(LEFT_OUT));

    think(&manager, &session).await;
    show_image(&manager, &session, 5).await;
    let next = send(&manager, &session).await;
    assert_eq!(images(&next), 4);
    assert_extends(&next, &trimmed);
    cleanup_dir(root).await;
}
