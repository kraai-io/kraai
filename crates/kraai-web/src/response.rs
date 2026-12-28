use std::borrow::Cow;

use kraai_execution_types::WebSearchResponse;
use serde_json::Value;

pub(super) fn decode(body: &str, max_chars: usize) -> Result<WebSearchResponse, String> {
    let body = body.trim_prefix('\u{feff}');
    if body.trim_start().starts_with('{') {
        return decode_message(body, max_chars)?.ok_or_else(missing_result);
    }
    let mut lines = body.lines().flat_map(|line| line.split('\r'));
    while let Some(first) = lines.find_map(sse_data) {
        let mut data = Cow::Borrowed(first);
        for part in lines
            .by_ref()
            .take_while(|line| !line.is_empty())
            .filter_map(sse_data)
        {
            let payload = data.to_mut();
            payload.push('\n');
            payload.push_str(part);
        }
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Some(response) = decode_message(&data, max_chars)? {
            return Ok(response);
        }
    }
    Err(missing_result())
}

fn sse_data(line: &str) -> Option<&str> {
    line.strip_prefix("data:").map(|data| data.trim_prefix(' '))
}

fn missing_result() -> String {
    String::from("malformed web search response: missing result")
}

fn decode_message(body: &str, max_chars: usize) -> Result<Option<WebSearchResponse>, String> {
    let message: Value = serde_json::from_str(body)
        .map_err(|error| format!("malformed web search response: {error}"))?;
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(String::from(
            "malformed web search response: invalid JSON-RPC version",
        ));
    }
    if message.get("id").is_none() && message.get("method").and_then(Value::as_str).is_some() {
        return Ok(None);
    }
    if message.get("id").and_then(Value::as_u64) != Some(1) {
        return Err(String::from(
            "malformed web search response: unexpected request id",
        ));
    }
    if let Some(error) = message.get("error") {
        return Err(format!(
            "web search RPC error: {}",
            error.to_string().chars().take(512).collect::<String>()
        ));
    }
    let result = message.get("result").ok_or_else(missing_result)?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(String::from("web search provider returned a tool error"));
    }
    let blocks = result
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(missing_result)?;
    let mut texts = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            texts.push(
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(missing_result)?,
            );
        }
    }
    if !blocks.is_empty() && texts.is_empty() {
        return Err(String::from("web search response contains no text blocks"));
    }
    let mut chars = texts.into_iter().enumerate().flat_map(|(index, text)| {
        let separator = if index == 0 { "" } else { "\n\n" };
        separator.chars().chain(text.chars())
    });
    let content = chars.by_ref().take(max_chars).collect();
    let truncated = chars.next().is_some();
    Ok(Some(WebSearchResponse {
        provider: String::from("exa"),
        content,
        truncated,
    }))
}

#[cfg(test)]
mod tests;
