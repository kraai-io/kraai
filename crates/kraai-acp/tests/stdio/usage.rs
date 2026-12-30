use serde_json::{Value, json};

use crate::support::{Harness, Reply, text_prompt, updates};

fn measured(text: &str, prompt: u64, cached: u64, completion: u64, reasoning: u64) -> Reply {
    Reply::Measured(
        text.into(),
        json!({
            "prompt_tokens": prompt,
            "prompt_tokens_details": {"cached_tokens": cached},
            "completion_tokens": completion,
            "completion_tokens_details": {"reasoning_tokens": reasoning},
            "total_tokens": prompt + completion,
        }),
    )
}

fn context(response: &[Value]) -> Vec<Value> {
    updates(response, "usage_update").cloned().collect()
}

#[tokio::test]
async fn context_cost_and_turn_tokens_follow_replies_reloads_and_undo() {
    let mut harness = Harness::new(vec![
        measured("First", 1000, 400, 50, 20),
        measured("Second", 2000, 0, 100, 0),
    ])
    .await;
    harness
        .configure_model(
            "max_context = 1000000\nprice_input = \"1\"\nprice_output = \"2\"\nprice_cache_read = \"0.5\"",
        )
        .await;
    harness.restart().await;
    harness.initialize().await;
    let session = harness.session().await;

    let first = harness
        .request(2, "session/prompt", text_prompt(&session, "One"))
        .await;
    assert_eq!(
        context(&first),
        [
            json!({"sessionUpdate":"usage_update","used":1050,"size":1000000,"cost":{"amount":0.0009,"currency":"USD"}})
        ]
    );
    assert_eq!(
        first.last().and_then(|value| value.pointer("/result")),
        Some(&json!({
            "stopReason":"end_turn",
            "usage":{"totalTokens":1050,"inputTokens":1000,"outputTokens":50,"thoughtTokens":20,"cachedReadTokens":400,"cachedWriteTokens":0}
        }))
    );

    let second = harness
        .request(3, "session/prompt", text_prompt(&session, "Two"))
        .await;
    let latest = json!({"sessionUpdate":"usage_update","used":2100,"size":1000000,"cost":{"amount":0.0031,"currency":"USD"}});
    assert_eq!(context(&second), std::slice::from_ref(&latest));
    assert_eq!(
        second
            .last()
            .and_then(|value| value.pointer("/result/usage/inputTokens")),
        Some(&json!(2000))
    );

    harness.restart().await;
    harness.initialize().await;
    let loaded = harness.load_session(&session, 4).await;
    assert_eq!(context(&loaded), [latest]);

    harness
        .send(json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":text_prompt(&session,"/undo")}))
        .await;
    let undone = harness
        .until(|value| {
            value.pointer("/params/update/sessionUpdate") == Some(&json!("usage_update"))
        })
        .await;
    assert_eq!(
        context(&undone)
            .first()
            .and_then(|update| update.get("used")),
        Some(&json!(1050))
    );
    harness.stop().await
}

#[tokio::test]
async fn an_unknown_context_window_and_price_are_not_made_up() {
    let mut harness = Harness::new(vec![measured("Reply", 1000, 0, 50, 0)]).await;
    harness.initialize().await;
    let session = harness.session().await;
    let response = harness
        .request(2, "session/prompt", text_prompt(&session, "One"))
        .await;
    assert_eq!(
        context(&response),
        [json!({"sessionUpdate":"usage_update","used":1050,"size":0})]
    );
    harness.stop().await
}
