use super::*;
use futures::{StreamExt, stream};
use kraai_types::ScriptCall;
use serde_json::json;

async fn collect(
    events: Vec<Value>,
    tools: bool,
    compact: bool,
) -> Vec<Result<ProviderStreamEvent>> {
    let source = stream::iter(
        events
            .into_iter()
            .map(|event| Ok(SseEvent::Data(event.to_string()))),
    )
    .boxed();
    adapt_messages_stream(
        source,
        tools.then(|| "kraai_nushell".into()),
        compact,
        crate::request::ThinkingDrops::default(),
    )
    .collect()
    .await
}

fn start() -> Value {
    json!({"type":"message_start","message":{"id":"msg-1","usage":{"input_tokens":50,"cache_read_input_tokens":400,"cache_creation_input_tokens":30,"output_tokens":1}}})
}

fn block(index: usize, content_block: Value) -> Value {
    json!({"type":"content_block_start","index":index,"content_block":content_block})
}

fn delta(index: usize, delta: Value) -> Value {
    json!({"type":"content_block_delta","index":index,"delta":delta})
}

fn stop(index: usize) -> Value {
    json!({"type":"content_block_stop","index":index})
}

fn finish(reason: &str, output_tokens: u64) -> [Value; 2] {
    [
        json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":output_tokens}}),
        json!({"type":"message_stop"}),
    ]
}

fn ok(events: Vec<Result<ProviderStreamEvent>>) -> Vec<ProviderStreamEvent> {
    events.into_iter().collect::<Result<_>>().unwrap()
}

fn provider_error(events: &[Result<ProviderStreamEvent>]) -> &ProviderError {
    events
        .last()
        .and_then(|event| event.as_ref().err())
        .and_then(|error| error.downcast_ref::<ProviderError>())
        .unwrap()
}

#[tokio::test]
async fn text_and_a_split_tool_call_finish_with_merged_usage() {
    let mut events = vec![
        start(),
        json!({"type":"ping"}),
        block(0, json!({"type":"text","text":""})),
        delta(0, json!({"type":"text_delta","text":"Listing files."})),
        stop(0),
        block(
            1,
            json!({"type":"tool_use","id":"toolu_1","name":"kraai_nushell","input":{}}),
        ),
        delta(
            1,
            json!({"type":"input_json_delta","partial_json":"{\"input\": \"l"}),
        ),
        delta(1, json!({"type":"input_json_delta","partial_json":"s\"}"})),
        stop(1),
    ];
    events.extend(finish("tool_use", 20));
    let events = ok(collect(events, true, false).await);
    assert_eq!(
        events,
        vec![
            ProviderStreamEvent::TextDelta {
                item_id: "msg-1:0".into(),
                phase: AssistantPhase::FinalAnswer,
                delta: "Listing files.".into(),
            },
            ProviderStreamEvent::ScriptCall(ScriptCall {
                call_id: kraai_types::ToolCallId::new("toolu_1"),
                name: "kraai_nushell".into(),
                input: "ls".into(),
                arguments_error: None,
                rewrite: None,
            }),
            ProviderStreamEvent::Usage(TokenUsage {
                total_tokens: 500,
                input_tokens: 50,
                output_tokens: 20,
                cache_read_tokens: 400,
                cache_write_tokens: 30,
                ..TokenUsage::default()
            }),
            ProviderStreamEvent::Finished {
                stop_reason: StopReason::ToolCall
            },
        ]
    );
}

#[tokio::test]
async fn thinking_blocks_keep_their_signature_for_replay() {
    for (signature, expected) in [
        (
            Some("sig"),
            json!({"type":"thinking","thinking":"Plan it.","signature":"sig"}),
        ),
        (None, json!({"type":"thinking","thinking":"Plan it."})),
    ] {
        let mut events = vec![
            start(),
            block(0, json!({"type":"thinking","thinking":""})),
            delta(0, json!({"type":"thinking_delta","thinking":"Plan "})),
            delta(0, json!({"type":"thinking_delta","thinking":"it."})),
        ];
        if let Some(signature) = signature {
            events.push(delta(
                0,
                json!({"type":"signature_delta","signature":signature}),
            ));
        }
        events.push(stop(0));
        events.push(block(
            1,
            json!({"type":"redacted_thinking","data":"opaque"}),
        ));
        events.push(stop(1));
        events.extend(finish("end_turn", 5));
        let events = ok(collect(events, true, false).await);
        let reasoning: Vec<_> = events
            .iter()
            .filter_map(|event| {
                if let ProviderStreamEvent::Reasoning { payload } = event {
                    Some(payload.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            reasoning,
            vec![
                expected,
                json!({"type":"redacted_thinking","data":"opaque"})
            ]
        );
        let deltas: String = events
            .iter()
            .filter_map(|event| {
                if let ProviderStreamEvent::ReasoningDelta { delta, .. } = event {
                    Some(delta.as_str())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(deltas, "Plan it.");
        assert_eq!(
            events.last(),
            Some(&ProviderStreamEvent::Finished {
                stop_reason: StopReason::EndTurn
            })
        );
    }
}

#[tokio::test]
async fn a_call_cut_off_by_the_output_limit_does_not_run() {
    let mut events = vec![
        start(),
        block(
            0,
            json!({"type":"tool_use","id":"toolu_1","name":"kraai_nushell","input":{}}),
        ),
        delta(
            0,
            json!({"type":"input_json_delta","partial_json":"{\"input\": \"ls"}),
        ),
        stop(0),
    ];
    events.extend(finish("max_tokens", 64));
    let events = ok(collect(events, true, false).await);
    assert!(matches!(
        events.first(),
        Some(ProviderStreamEvent::ScriptCall(ScriptCall { arguments_error: Some(error), .. }))
            if error.contains("output token limit")
    ));
    assert_eq!(
        events.last(),
        Some(&ProviderStreamEvent::Finished {
            stop_reason: StopReason::MaxOutputTokens
        })
    );
}

#[tokio::test]
async fn refusals_fail_with_their_category() {
    let events = collect(
        vec![
            start(),
            json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber","explanation":"Not allowed."}},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ],
        true,
        false,
    )
    .await;
    let error = events.last().unwrap().as_ref().unwrap_err().to_string();
    assert_eq!(
        error,
        "Anthropic refused the request (category: cyber): Not allowed."
    );
}

#[tokio::test]
async fn compaction_requests_return_the_block_or_report_that_compaction_is_unsupported() {
    let compaction = json!({"type":"compaction","content":"Summary.","signature":"sig"});
    let mut events = vec![start(), block(0, compaction.clone()), stop(0)];
    events.extend(finish("compaction", 0));
    let events = ok(collect(events, true, true).await);
    assert_eq!(
        events.first(),
        Some(&ProviderStreamEvent::Compaction {
            payload: compaction
        })
    );
    assert_eq!(
        events.last(),
        Some(&ProviderStreamEvent::Finished {
            stop_reason: StopReason::EndTurn
        })
    );

    let mut events = vec![start(), block(0, json!({"type":"text","text":""}))];
    events.extend(finish("end_turn", 5));
    let events = collect(events, true, true).await;
    assert!(matches!(
        provider_error(&events),
        ProviderError::NativeCompactionUnsupported(_)
    ));
    assert_eq!(events.len(), 1);
}

#[tokio::test]
async fn stream_errors_map_to_retryable_and_context_errors() {
    for (error, check) in [
        (
            json!({"type":"overloaded_error","message":"Overloaded"}),
            (|error: &ProviderError| matches!(error, ProviderError::Overloaded { .. }))
                as fn(&ProviderError) -> bool,
        ),
        (
            json!({"type":"rate_limit_error","message":"Slow down"}),
            |error| matches!(error, ProviderError::RateLimited { .. }),
        ),
        (
            json!({"type":"invalid_request_error","message":"prompt is too long: 1000001 tokens > 1000000 maximum"}),
            |error| matches!(error, ProviderError::ContextWindowExceeded(_)),
        ),
    ] {
        let events = collect(
            vec![start(), json!({"type":"error","error":error})],
            true,
            false,
        )
        .await;
        assert!(check(provider_error(&events)), "{events:?}");
    }
}

#[tokio::test]
async fn a_stream_that_ends_before_message_stop_is_interrupted() {
    let events = collect(
        vec![start(), block(0, json!({"type":"text","text":"partial"}))],
        true,
        false,
    )
    .await;
    assert!(matches!(
        provider_error(&events),
        ProviderError::StreamInterrupted(_)
    ));
}

#[test]
fn usage_json_counts_every_input_kind_in_the_total() {
    let usage = usage_from_json(&json!({
        "input_tokens": 10, "cache_read_input_tokens": 20,
        "cache_creation_input_tokens": 30, "output_tokens": 40
    }))
    .unwrap();
    assert_eq!(usage.total_tokens, 100);
    assert!(usage_from_json(&json!({"input_tokens": 0})).is_none());
}

#[test]
fn usage_json_reports_how_long_written_cache_entries_live() {
    let lifetime = |five_minutes: u64, hour: u64| {
        usage_from_json(&json!({
            "input_tokens": 10,
            "cache_creation": {
                "ephemeral_5m_input_tokens": five_minutes,
                "ephemeral_1h_input_tokens": hour,
            },
        }))
        .unwrap()
        .cache_lifetime_secs
    };
    assert_eq!(lifetime(30, 0), Some(300));
    assert_eq!(lifetime(0, 30), Some(3600));
    assert_eq!(lifetime(30, 30), Some(3600));
    assert_eq!(lifetime(0, 0), None);
}

#[tokio::test]
async fn compaction_usage_comes_from_its_iterations() {
    let compaction = json!({"type":"compaction","content":"Summary.","signature":"sig"});
    let events = ok(collect(
        vec![
            json!({"type":"message_start","message":{"id":"msg-1","usage":{"input_tokens":0,"output_tokens":0}}}),
            block(0, compaction),
            stop(0),
            json!({"type":"message_delta","delta":{"stop_reason":"compaction"},"usage":{"input_tokens":0,"output_tokens":0,
                "iterations":[{"type":"compaction","input_tokens":144,"cache_read_input_tokens":6,"output_tokens":276}]}}),
            json!({"type":"message_stop"}),
        ],
        true,
        true,
    )
    .await);
    let usage = events.iter().find_map(|event| {
        if let ProviderStreamEvent::Usage(usage) = event {
            Some(usage)
        } else {
            None
        }
    });
    assert_eq!(
        usage.map(|usage| (
            usage.total_tokens,
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.output_tokens
        )),
        Some((426, 144, 6, 276))
    );
}
