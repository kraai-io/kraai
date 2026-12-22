use kraai_types::Usd;

use crate::metrics::UsageMetrics;

pub(crate) struct ResponseUsage {
    pub tokens: UsageMetrics,
    pub reported_cost: Option<Usd>,
}

pub(super) fn usage_from_response_body(body: &[u8]) -> Option<ResponseUsage> {
    let text = std::str::from_utf8(body).ok()?;
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
        return usage_from_json(&value);
    }
    let mut usage = None;
    for line in text.lines() {
        let payload = line.strip_prefix("data:").map(str::trim).unwrap_or(line);
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
            continue;
        };
        if let Some(candidate) = usage_from_json(&value) {
            usage = Some(candidate);
        }
    }
    usage
}

pub(super) fn anthropic_usage_from_response_body(body: &[u8]) -> Option<ResponseUsage> {
    let text = std::str::from_utf8(body).ok()?;
    let mut usage = serde_json::Map::new();
    let mut merge = |value: Option<&serde_json::Value>| {
        if let Some(serde_json::Value::Object(fields)) = value {
            usage.extend(
                fields
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(name, value)| (name.clone(), value.clone())),
            );
        }
    };
    if let Ok(message) = serde_json::from_str::<serde_json::Value>(text) {
        merge(message.get("usage"));
    } else {
        for line in text.lines() {
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let Ok(event) = serde_json::from_str::<serde_json::Value>(payload.trim()) else {
                continue;
            };
            merge(
                event
                    .pointer("/message/usage")
                    .or_else(|| event.get("usage")),
            );
        }
    }
    let count = |name: &str| usage.get(name).map_or(Some(0), serde_json::Value::as_u64);
    let input_tokens = count("input_tokens")?;
    let cache_read_tokens = count("cache_read_input_tokens")?;
    let cache_write_tokens = count("cache_creation_input_tokens")?;
    let output_tokens = count("output_tokens")?;
    let total_tokens = [cache_read_tokens, cache_write_tokens, output_tokens]
        .into_iter()
        .fold(input_tokens, u64::saturating_add);
    (total_tokens > 0).then_some(ResponseUsage {
        tokens: UsageMetrics {
            total_tokens,
            input_tokens,
            output_tokens,
            reasoning_tokens: 0,
            cache_read_tokens,
            cache_write_tokens,
        },
        reported_cost: None,
    })
}

pub(super) fn stream_failed(body: &[u8]) -> bool {
    std::str::from_utf8(body).is_ok_and(|text| {
        text.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|payload| serde_json::from_str::<serde_json::Value>(payload.trim()).ok())
            .any(|event| {
                matches!(
                    event.get("type").and_then(serde_json::Value::as_str),
                    Some("error" | "response.failed")
                )
            })
    })
}

fn usage_from_json(value: &serde_json::Value) -> Option<ResponseUsage> {
    let usage = value
        .get("response")
        .and_then(|response| response.get("usage"))
        .or_else(|| value.get("usage"))?;
    let usage = if usage.get("prompt_tokens").is_some() {
        kraai_provider_openai_chat_completions::usage_from_json(usage, true)
    } else {
        kraai_provider_openai_responses::usage_from_json(usage)
    }?;
    let count = |tokens: usize| u64::try_from(tokens).unwrap_or(u64::MAX);
    Some(ResponseUsage {
        tokens: UsageMetrics {
            total_tokens: count(usage.total_tokens),
            input_tokens: count(usage.input_tokens),
            output_tokens: count(usage.output_tokens),
            reasoning_tokens: count(usage.reasoning_tokens),
            cache_read_tokens: count(usage.cache_read_tokens),
            cache_write_tokens: count(usage.cache_write_tokens),
        },
        reported_cost: usage.cost.map(|cost| cost.amount),
    })
}
