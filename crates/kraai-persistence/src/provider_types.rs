use std::collections::HashMap;

use color_eyre::eyre::Result;
use rusqlite::{Connection, params};
use serde_json::{Map, Value};

/// Infers each item's provider type from its payload shape. OpenAI Responses and Codex payloads
/// look the same, and only Codex usage is billed as a subscription. An item whose writer that
/// evidence cannot settle is tagged `unknown`, so it is never replayed.
pub(crate) fn migrate_to_v7(connection: &Connection) -> Result<()> {
    let subscriptions = Subscriptions::load(connection)?;

    let messages: Vec<(i64, String, String)> = connection
        .prepare(
            "SELECT rowid, id, data FROM records WHERE kind = 'message' AND json_valid(data)
             AND (instr(data, '\"type\":\"reasoning\"') OR instr(data, '\"type\":\"compaction\"'))",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (row, message, data) in messages {
        if let Some(data) = retag(&data, |value| {
            value
                .get_mut("content")
                .map(|item| tag_conversation_item(item, &subscriptions, Some(&message)))
        })? {
            connection.execute(
                "UPDATE records SET data = ?2 WHERE rowid = ?1",
                params![row, data],
            )?;
        }
    }

    let checkpoints: Vec<(i64, String)> = connection
        .prepare(
            "SELECT rowid, data FROM records WHERE kind = 'compaction' AND json_valid(data)
             AND (instr(data, '\"type\":\"reasoning\"') OR instr(data, '\"type\":\"compaction\"'))",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (row, data) in checkpoints {
        if let Some(data) = retag(&data, |value| {
            value
                .get_mut("replacement")
                .and_then(Value::as_array_mut)
                .map(|items| {
                    items
                        .iter_mut()
                        .map(|item| tag_conversation_item(item, &subscriptions, None))
                        .filter(|changed| *changed)
                        .count()
                        > 0
                })
        })? {
            connection.execute(
                "UPDATE records SET data = ?2 WHERE rowid = ?1",
                params![row, data],
            )?;
        }
    }

    let deltas: Vec<(String, i64, String)> = connection
        .prepare(
            "SELECT message_id, sequence, data FROM stream_deltas WHERE json_valid(data)
             AND instr(data, '\"type\":\"reasoning\"')",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (message, sequence, data) in deltas {
        if let Some(data) = retag(&data, |value| {
            value
                .get_mut("item")
                .map(|item| tag_assistant_item(item, &subscriptions, Some(&message)))
        })? {
            connection.execute(
                "UPDATE stream_deltas SET data = ?3 WHERE message_id = ?1 AND sequence = ?2",
                params![message, sequence, data],
            )?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct Billing {
    subscription: bool,
    metered: bool,
}

struct Subscriptions {
    messages: HashMap<String, bool>,
    providers: HashMap<String, Billing>,
}

impl Subscriptions {
    fn load(connection: &Connection) -> Result<Self> {
        let mut subscriptions = Self {
            messages: HashMap::new(),
            providers: HashMap::new(),
        };
        let rows: Vec<(String, Option<String>, bool)> = connection
            .prepare(
                "SELECT id, json_extract(data, '$.provider_id'),
                 coalesce(json_extract(data, '$.subscription'), 0)
                 FROM records WHERE kind = 'usage' AND json_valid(data)",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (message, provider, subscription) in rows {
            if let Some(provider) = provider {
                let billing = subscriptions.providers.entry(provider).or_default();
                billing.subscription |= subscription;
                billing.metered |= !subscription;
            }
            subscriptions.messages.insert(message, subscription);
        }
        Ok(subscriptions)
    }

    fn codex(&self, message: Option<&str>, provider: Option<&str>) -> Option<bool> {
        if let Some(codex) = message.and_then(|message| self.messages.get(message)) {
            return Some(*codex);
        }
        match provider.and_then(|provider| self.providers.get(provider)) {
            Some(Billing {
                subscription: true,
                metered: false,
            }) => Some(true),
            Some(Billing {
                subscription: false,
                metered: true,
            }) => Some(false),
            Some(Billing { .. }) | None => None,
        }
    }
}

fn retag(data: &str, tag: impl FnOnce(&mut Value) -> Option<bool>) -> Result<Option<String>> {
    let mut value: Value = serde_json::from_str(data)?;
    Ok(match tag(&mut value) {
        Some(true) => Some(serde_json::to_string(&value)?),
        Some(false) | None => None,
    })
}

fn tag_conversation_item(
    item: &mut Value,
    subscriptions: &Subscriptions,
    message: Option<&str>,
) -> bool {
    match item.get("type").and_then(Value::as_str) {
        Some("compaction") => item
            .as_object_mut()
            .is_some_and(|item| tag(item, subscriptions, message)),
        Some("assistant") => item
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .is_some_and(|items| {
                items
                    .iter_mut()
                    .map(|item| tag_assistant_item(item, subscriptions, message))
                    .filter(|changed| *changed)
                    .count()
                    > 0
            }),
        _ => false,
    }
}

fn tag_assistant_item(
    item: &mut Value,
    subscriptions: &Subscriptions,
    message: Option<&str>,
) -> bool {
    item.as_object_mut().is_some_and(|item| {
        item.get("type").and_then(Value::as_str) == Some("reasoning")
            && tag(item, subscriptions, message)
    })
}

fn tag(
    item: &mut Map<String, Value>,
    subscriptions: &Subscriptions,
    message: Option<&str>,
) -> bool {
    if item.contains_key("provider_type") {
        return false;
    }
    let provider = item.get("provider_id").and_then(Value::as_str);
    let codex = || subscriptions.codex(message, provider);
    let payload = item.get("payload");
    let encrypted = payload.is_some_and(|payload| payload.get("encrypted_content").is_some());
    let provider_type = match payload
        .and_then(|payload| payload.get("type"))
        .map(Value::as_str)
    {
        Some(Some("reasoning")) => openai(codex()),
        Some(Some("compaction")) if encrypted => openai(codex()),
        Some(Some("thinking" | "redacted_thinking" | "compaction")) => "anthropic-messages",
        None => "openai-chat-completions",
        Some(_) => "unknown",
    };
    item.insert("provider_type".into(), provider_type.into());
    true
}

fn openai(codex: Option<bool>) -> &'static str {
    match codex {
        Some(true) => "openai-codex",
        Some(false) => "openai-responses",
        None => "unknown",
    }
}

#[cfg(test)]
mod tests;
