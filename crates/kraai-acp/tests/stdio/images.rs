use crate::support::{Harness, Reply};
use base64::Engine;
use serde_json::{Value, json};

fn sample_image() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 3)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

#[tokio::test]
async fn failed_replay_keeps_the_loaded_session_usable() {
    use crate::mcp::fixture::{HttpFixture, execute, session};
    let attached = HttpFixture::new("Still attached").await;
    let mut harness = Harness::new(vec![
        "Viewed".into(),
        Reply::Script(
            "# timeout=10min permissions=no-sandbox\nkraai-mcp call attached echo {value: check}"
                .into(),
        ),
        "Still here".into(),
    ])
    .await;
    harness.initialize().await;
    let session = session(&mut harness, json!([attached.config()])).await;
    let bytes = sample_image();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let first = harness.request(2, "session/prompt", json!({
        "sessionId":session,
        "prompt":[{"type":"text","text":"View the image"},{"type":"image","data":encoded,"mimeType":"image/png"}]
    })).await;
    assert!(first.last().unwrap().get("result").is_some(), "{first:?}");
    let images = harness.root.path().join("state/data/images");
    let hidden = images.with_file_name("unavailable");
    tokio::fs::rename(&images, &hidden).await.unwrap();
    let failed = harness.load_session(&session, 3).await;
    assert!(failed.last().unwrap().get("error").is_some(), "{failed:?}");
    tokio::fs::rename(&hidden, &images).await.unwrap();
    let next = execute(&mut harness, &session).await;
    assert_eq!(attached.calls.lock().await.len(), 1);
    assert!(next.iter().any(|message| {
        message.pointer("/params/update/content/text") == Some(&json!("Still here"))
    }));
    harness.stop().await;
}

#[tokio::test]
async fn prompt_and_tool_images_survive_reload_without_source_file() {
    let mut harness = Harness::new(vec![
        Reply::Script(String::from(
            "# timeout=10min permissions=no-sandbox\nkraai-view-image image.png",
        )),
        "Viewed image.".into(),
    ])
    .await;
    let bytes = sample_image();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    tokio::fs::write(harness.root.path().join("image.png"), &bytes)
        .await
        .unwrap();
    harness.initialize().await;
    let session = harness.session().await;
    harness.send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{
        "sessionId":session,
        "prompt":[{"type":"text","text":"View the image"},{"type":"image","data":encoded,"mimeType":"image/png"}]
    }})).await;
    let pending = harness
        .until(|value| value.get("method") == Some(&json!("session/request_permission")))
        .await;
    let approval = pending.last().expect("missing approval");
    harness.send(json!({"jsonrpc":"2.0","id":approval.get("id"),"result":{"outcome":{"outcome":"selected","optionId":"allow"}}})).await;
    let live = harness
        .until(|value| value.get("id") == Some(&json!(2)))
        .await;
    assert!(has_tool_image(&live, &encoded));
    tokio::fs::remove_file(harness.root.path().join("image.png"))
        .await
        .unwrap();
    harness.restart().await;
    harness.initialize().await;
    let replay = harness
        .request(
            3,
            "session/load",
            json!({"sessionId":session,"cwd":harness.root.path(),"mcpServers":[]}),
        )
        .await;
    assert!(
        replay
            .last()
            .is_some_and(|value| value.get("result").is_some())
    );
    assert!(replay.iter().any(|value| {
        value.pointer("/params/update/sessionUpdate") == Some(&json!("user_message_chunk"))
            && value.pointer("/params/update/content")
                == Some(&json!({"type":"image","data":encoded,"mimeType":"image/png"}))
    }));
    assert!(has_tool_image(&replay, &encoded));
    harness.stop().await
}

fn has_tool_image(messages: &[Value], encoded: &str) -> bool {
    messages.iter().any(|message| {
        message.pointer("/params/update/sessionUpdate") == Some(&json!("tool_call_update"))
            && message
                .pointer("/params/update/content")
                .and_then(Value::as_array)
                .is_some_and(|content| {
                    content.iter().any(|block| {
                        block.get("content")
                            == Some(&json!({"type":"image","data":encoded,"mimeType":"image/png"}))
                    })
                })
    })
}
